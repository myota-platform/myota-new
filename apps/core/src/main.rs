//! Entry point for the MyOTA identity and programme service.
//!
//! Two modes:
//!
//! ```text
//! core                                   serve HTTP
//! core worker                            send queued mail, and nothing else
//! core relay                             publish outbox events, then idle
//! core puller                            consume a peer's event feed into jobs
//! core prune                             apply the retention rules once, then exit
//! core provision-admin --email … --name … --password-stdin
//! core --version
//! ```
//!
//! Provisioning lives in the binary rather than in a migration because it needs the
//! password hasher and the MFA encryption key — the two things that make a
//! provisioned account usable. A SQL script would have to embed a hash and a sealed
//! seed, which is a credential in a file.

use std::error::Error;
use std::io::Read as _;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use myota_core::config::Config;
use myota_core::http::{router, AppState};
use myota_core::token::TokenService;
use myota_core::{bootstrap, db, SERVICE_NAME};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // The message is the operator's; the chain is for the log.
            eprintln!("{SERVICE_NAME}: {error}");
            let mut source = error.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();

    match arguments.first().map(String::as_str) {
        Some("--version") => {
            println!("{SERVICE_NAME} {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("worker") => worker().await,
        Some("relay") => relay().await,
        Some("puller") => puller().await,
        Some("prune") => prune().await,
        Some("provision-admin") => provision_admin(&arguments[1..]).await,
        Some("serve") | None => serve().await,
        Some(other) => Err(format!(
            "{other:?} is not a command; use `core`, `core worker`, `core relay`, `core puller`, `core prune`, `core provision-admin` or `core --version`"
        )
        .into()),
    }
}

/// Serves until a signal, then drains.
async fn serve() -> Result<(), Box<dyn Error>> {
    initialise_tracing();

    let config = Config::from_env()?;
    tracing::info!(
        listen_addr = %config.listen_addr,
        otp_issuer = %config.otp_issuer,
        "starting"
    );

    // Failing to reach the database is fatal at startup. A replica that starts
    // without one passes its liveness probe and fails every request; refusing here
    // makes the deployment's first event the true one.
    let pool = db::connect(&config.database_url).await?;

    let tokens = Arc::new(TokenService::new(
        &config.token_seed,
        config.token_key_id.clone(),
        config.access_ttl,
    ));
    let state = AppState::new(pool.clone(), Arc::new(config.clone()), tokens);
    let app = router(state);

    let listener = tokio::net::TcpListener::bind(&config.listen_addr).await?;
    tracing::info!("listening on {}", listener.local_addr()?);

    // `into_make_service_with_connect_info` is what gives the handler the peer
    // address, which the rate limiter uses when `X-Forwarded-For` is not trusted.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    tracing::info!("stopped");
    Ok(())
}

/// Runs the notification worker until a signal.
///
/// A separate mode rather than a thread inside the server: the API scales by replicas and
/// the worker by one, and two processes are two independent things to scale.
async fn worker() -> Result<(), Box<dyn Error>> {
    initialise_tracing();
    let config = Config::from_env()?;
    let pool = db::connect(&config.database_url).await?;
    let worker = myota_core::worker::Worker::from_config(pool, Arc::new(config))
        .map_err(|error| -> Box<dyn Error> { error.into() })?;

    tokio::select! {
        () = worker.run() => {},
        () = shutdown_signal() => {},
    }
    tracing::info!("worker stopped");
    Ok(())
}

/// Consumes `geodata`'s event feed until told to stop.
///
/// One replica does the work and the others idle: the cursor's lease in
/// `ops.consumer_checkpoint` is what makes that safe, and a second replica pulling the same
/// window would write the same jobs (idempotent, but pointless).
///
/// A failure is logged and retried on the next tick. The cursor only moves inside the same
/// transaction as the jobs, so a crash between them replays one batch — which is a duplicate
/// the job's primary key absorbs — rather than losing it.
async fn puller() -> Result<(), Box<dyn Error>> {
    initialise_tracing();
    let config = Config::from_env()?;
    if config.geodata_url.is_empty() {
        return Err(
            "CORE_GEODATA_URL is not set, so there is no feed to consume; unset this mode or \
             point it at geodata"
                .into(),
        );
    }
    let pool = db::connect(&config.database_url).await?;
    let tokens = Arc::new(TokenService::new(
        &config.token_seed,
        config.token_key_id.clone(),
        config.access_ttl,
    ));
    // Names the lease holder in `ops.consumer_checkpoint`, so an operator looking at a held
    // cursor knows which pod holds it.
    let owner = format!(
        "core-puller:{}",
        std::env::var("HOSTNAME").unwrap_or_else(|_| "core-puller".to_string())
    );

    tracing::info!(geodata = %config.geodata_url, "puller started");
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            () = shutdown_signal() => {
                tracing::info!("puller stopped");
                return Ok(());
            }
            _ = interval.tick() => {
                match myota_core::consume::pull_once(
                    &pool,
                    &tokens,
                    &config.geodata_url,
                    &owner,
                    &myota_core::consume::subscription(),
                )
                .await
                {
                    Ok(0) => {}
                    Ok(enqueued) => tracing::info!(enqueued, "puller enqueued"),
                    Err(error) => tracing::error!(%error, "a pull failed"),
                }
            }
        }
    }
}

/// Publishes outbox events until told to stop.
///
/// ## What "publishing" is, without a broker
///
/// ADR-0004 removed the broker: the outbox row *is* the log, and setting `published_at` is what
/// makes an event visible to a consumer's pull. That sounds like a column, and it fixes a real
/// ordering problem — a `bigserial` is allocated at INSERT time, so two concurrent
/// transactions can commit out of seq order, and a consumer that advanced its cursor past the
/// gap would lose the lower one. The relay publishes in ascending seq order under a partition
/// lease, so a reader that stops at the first gap is correct (X21).
///
/// ## Why one replica per database
///
/// `PARTITIONS` is 16 and one relay claims round-robin, which is right at this size. A second
/// replica would claim a second partition and publish a second stream in parallel — correct, and
/// unnecessary while the volume is thousands a day. Scaling is `replicas`, not a code change.
///
/// ## Shutdown
///
/// `SIGTERM` stops **between** batches, then drains once so a deploy does not leave a batch
/// unpublished for the next replica to pick up. A hard kill is safe: the lease expires and
/// another relay claims the partition.
async fn relay() -> Result<(), Box<dyn Error>> {
    initialise_tracing();
    let config = Config::from_env()?;
    let pool = db::connect(&config.database_url).await?;
    let store = myota_ops::Store::new(pool.clone());

    // Named after the deployment, so a lease in `ops.outbox_partition` names the pod that held
    // it — which is what an operator looks for when a partition looks stuck.
    tracing::info!("relay started");
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            () = shutdown_signal() => {
                tracing::info!("relay stopping; draining once");
                match store.relay_drain(500).await {
                    Ok(published) => tracing::info!(published, "relay drained"),
                    Err(error) => tracing::error!(%error, "the final drain failed"),
                }
                return Ok(());
            }
            _ = interval.tick() => {
                match store.relay_once(500).await {
                    Ok(0) => {}
                    Ok(published) => tracing::debug!(published, "relay published"),
                    Err(error) => {
                        // Logged and retried rather than fatal: the outbox is durable, and a
                        // relay that exits on a transient database error leaves the partition
                        // leased until the lease expires.
                        tracing::error!(%error, "a relay pass failed");
                    }
                }
            }
        }
    }
}

/// Applies the retention rules once and exits.
///
/// A mode of its own, run by a `CronJob`, rather than a timer inside the worker: the worker
/// may have zero replicas, and a schedule belongs in a manifest an operator can read. It
/// exits non-zero when a delete fails, so a CronJob that has stopped pruning is a failed Job
/// rather than a silent one.
async fn prune() -> Result<(), Box<dyn Error>> {
    initialise_tracing();
    let config = Config::from_env()?;
    let pool = db::connect(&config.database_url).await?;

    let retention = myota_core::prune::Retention::default();
    let report = myota_core::prune::run(&pool, retention)
        .await
        .map_err(|error| -> Box<dyn Error> { error.into() })?;

    // One line, always: a prune that deleted nothing and a prune that never ran look the
    // same in a log that only records what it changed.
    tracing::info!(%report, "prune complete");
    println!("prune: {report}");
    Ok(())
}

/// Creates or updates an administrator and enrols a TOTP factor.
async fn provision_admin(arguments: &[String]) -> Result<(), Box<dyn Error>> {
    initialise_tracing();
    let config = Config::from_env()?;

    let flags = bootstrap::parse_provision_args(arguments)?;

    let password = match flags.password {
        // From stdin rather than argv: an argument is visible in `ps` and in a shell
        // history, and this is a credential.
        bootstrap::PasswordSource::Stdin => {
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            buffer.trim_end_matches(['\n', '\r']).to_string()
        }
        bootstrap::PasswordSource::Literal(value) => value,
    };

    let pool = db::connect(&config.database_url).await?;
    let provisioned =
        bootstrap::provision_admin(&pool, &config, &flags.email, &flags.display_name, &password)
            .await?;

    print!("{}", bootstrap::render(&provisioned, &flags.email));
    Ok(())
}

/// JSON logs, level from `RUST_LOG`.
///
/// JSON because the cluster's logging stack reads it and a human greps it rarely;
/// `RUST_LOG=info,myota_core=debug` raises one component without flooding the rest.
fn initialise_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_current_span(false)
        .init();
}

/// Resolves on SIGTERM or Ctrl-C.
///
/// Kubernetes sends SIGTERM and waits; the server stops accepting, finishes in-flight
/// requests, and the process exits. A container that ignores it gets SIGKILLed and
/// drops requests, which is the difference between a rollout nobody notices and a
/// burst of 502s.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "could not install the SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}
