//! Entry point for the MyOTA geodata catalogue service.
//!
//! ```text
//! geodata            serve HTTP
//! geodata worker     claim and run import jobs
//! geodata --version
//! ```
//!
//! The two modes share one binary, one migration set and one domain library. They differ in
//! what they read from the environment and in whether they listen: a worker that listened
//! would need a Service, a probe and a route, and would still not be reachable by anything.

use std::error::Error;
use std::process::ExitCode;
use std::sync::Arc;

use myota_geodata::config::Config;
use myota_geodata::http::{router, AppState};
use myota_geodata::worker::Worker;
use myota_geodata::{db, SERVICE_NAME};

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
        Some("serve") | None => serve().await,
        Some(other) => Err(format!(
            "{other:?} is not a command; use `geodata`, `geodata worker` or `geodata --version`"
        )
        .into()),
    }
}

/// Serves until a signal, then drains.
async fn serve() -> Result<(), Box<dyn Error>> {
    initialise_tracing();

    let config = Arc::new(Config::from_env()?);
    tracing::info!(
        listen_addr = %config.listen_addr,
        core = %config.core_url,
        storage = config.storage.is_some(),
        "starting"
    );
    if let Some(problem) = &config.storage_problem {
        tracing::warn!("{problem}");
    }

    // Failing to reach the database is fatal at startup. A replica that starts without one
    // passes its liveness probe and fails every request; refusing here makes the
    // deployment's first event the true one.
    let pool = db::connect(&config.database_url).await?;

    let state = AppState::new(pool, Arc::clone(&config));
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(&config.listen_addr).await?;

    tracing::info!(%config.listen_addr, "listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

/// Runs the job loop until a signal.
async fn worker() -> Result<(), Box<dyn Error>> {
    initialise_tracing();

    let config = Arc::new(Config::from_env()?);
    tracing::info!(core = %config.core_url, "worker: starting");
    if let Some(problem) = &config.storage_problem {
        tracing::warn!("{problem}");
    }

    let pool = db::connect(&config.database_url).await?;
    let worker = Worker::new(pool, config);

    tokio::select! {
        () = worker.run() => {}
        () = shutdown_signal() => {
            tracing::info!("worker: stopping on a signal");
        }
    }
    Ok(())
}

/// Resolves on `SIGTERM` or `SIGINT`. Kubernetes sends `SIGTERM` and waits; a process that
/// ignores it is killed after the grace period, mid-batch.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

/// JSON logs, because a log line is read by a machine first.
fn initialise_tracing() {
    let level = std::env::var("GEODATA_LOG_LEVEL").unwrap_or_else(|_| "info".to_string());
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(format!("{SERVICE_NAME}={level}")));
    let _ = tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_current_span(false)
        .try_init();
}
