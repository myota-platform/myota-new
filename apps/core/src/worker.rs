//! The core worker: outbound mail, and nothing else.
//!
//! ## Why the API replica does not send
//!
//! A handler commits the account, the token and the notification in one transaction and
//! returns. Sending inside the request would make a slow relay a slow registration, and a
//! relay that is down a registration that fails after the account exists. The worker takes
//! the queued rows afterwards, which is also what lets the API scale to N replicas without N
//! copies of every message.
//!
//! ## Retry accounting, in one place
//!
//! A transient failure (4xx, timeout, refused connection) puts the notification back in
//! `queued` and fails the job, so the job's own backoff decides when the next attempt
//! happens. A permanent failure (5xx, malformed address) marks the notification `dead` and
//! completes the job: retrying eight times to learn what the relay said on the first attempt
//! only delays the operator. When a notification is terminal either way, its job is
//! completed, because the job's work — delivering *or* giving up — is done.

use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;
use crate::mail::Mailer;
use crate::{email, notifications};

/// Jobs claimed per pass. Sending is network-bound, so several can be in flight without
/// competing for a core.
const CONCURRENCY: i64 = 8;

/// The idle wait. Short enough that a registration's mail leaves promptly, long enough that
/// an idle worker is not a busy loop against the pooler.
const IDLE_WAIT_SECONDS: u64 = 2;

/// Why a job could not be run.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// The database refused or was unreachable.
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    /// The job is malformed or describes work this worker cannot do.
    #[error("{0}")]
    Job(String),
    /// The message could not be rendered from its template.
    #[error("render: {0}")]
    Render(#[from] email::RenderError),
}

/// The worker loop.
pub struct Worker {
    pool: PgPool,
    config: Arc<Config>,
    mailer: Option<Arc<Mailer>>,
    store: myota_ops::Store,
}

impl Worker {
    /// Builds a worker.
    ///
    /// Refuses when no transport is configured: a worker that claims mail jobs and cannot
    /// send them would fail every notification it touched.
    pub fn from_config(pool: PgPool, config: Arc<Config>) -> Result<Self, String> {
        let mailer = Mailer::from_config(&config)?;
        if mailer.is_none() {
            return Err(
                "no mail transport is configured; set CORE_MAIL_TRANSPORT to `smtp` or `maildrop`"
                    .to_string(),
            );
        }
        // The config parser already refuses this combination; the check is repeated here
        // because the worker is the one process whose silence would hide it.
        if matches!(
            config.mail_transport,
            Some(crate::mail::Transport::Maildrop(_))
        ) && config.environment == "production"
        {
            return Err(
                "the maildrop transport writes messages to a directory and is refused in production"
                    .to_string(),
            );
        }
        let store = myota_ops::Store::new(pool.clone());
        Ok(Self {
            pool,
            config,
            mailer: mailer.map(Arc::new),
            store,
        })
    }

    /// Claims and runs at most one pass of jobs. Returns whether any job was claimed.
    ///
    /// Tests call this directly, so an integration test exercises the same claim, dispatch
    /// and completion path the deployment does.
    pub async fn run_once(&self) -> bool {
        match self.store.claim(CONCURRENCY).await {
            Ok(jobs) if jobs.is_empty() => false,
            Ok(jobs) => {
                for job in jobs {
                    self.execute(job).await;
                }
                true
            }
            Err(error) => {
                tracing::error!(%error, "worker: claiming failed");
                false
            }
        }
    }

    /// Runs until the process is stopped.
    pub async fn run(self) {
        tracing::info!("worker: claiming notification jobs");
        loop {
            match self.store.claim(CONCURRENCY).await {
                Ok(jobs) if jobs.is_empty() => {
                    tokio::time::sleep(std::time::Duration::from_secs(IDLE_WAIT_SECONDS)).await;
                }
                Ok(jobs) => {
                    for job in jobs {
                        self.execute(job).await;
                    }
                }
                Err(error) => {
                    // A database that cannot be reached is not a reason to exit: the replica
                    // would flap and the lease would expire into a reclaim anyway.
                    tracing::error!(%error, "worker: claiming failed");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }
        }
    }

    /// Runs one job and records its outcome.
    async fn execute(&self, job: myota_ops::Job) {
        let outcome = match job.kind.as_str() {
            "notification.send" => self.send(&job).await,
            // A peer's event, turned into a job by `crate::consume::pull_once`. The payload
            // carries the event body; the work is one email per catalogue administrator.
            "import.notify" => match crate::consume::catalogue_administrators(&self.pool).await {
                Ok(recipients) => self.announce_import(&job.payload, &recipients).await,
                Err(error) => Err(WorkerError::Database(error)),
            },
            other => {
                tracing::warn!(kind = %other, "worker: no handler for this job kind");
                Ok(())
            }
        };

        match outcome {
            Ok(()) => {
                if let Err(error) = self.store.complete(job.id).await {
                    tracing::error!(%error, job = %job.id, "worker: completing failed");
                }
            }
            Err(error) => {
                tracing::error!(%error, job = %job.id, kind = %job.kind, "worker: job failed");
                if let Err(failure) = self.store.fail(job.id, &error.to_string()).await {
                    tracing::error!(%failure, job = %job.id, "worker: recording the failure failed");
                }
            }
        }
    }

    /// Tells the catalogue administrators that an import finished.
    ///
    /// The event is the payload's `data`; the counts are what makes the mail worth reading —
    /// "4120 staged, 22 refused" is actionable, "an import completed" is not.
    ///
    /// **No recipient, no failure.** An import with nobody holding a catalogue scope is a
    /// deployment with no catalogue administrator, and the right answer is to complete the job
    /// and log it rather than retry an email to nobody until it dead-letters.
    ///
    /// `recipients` is a parameter rather than a query inside, so the "nobody to tell" branch is
    /// reachable by a test: a database shared with every other suite always has an administrator,
    /// and a branch that no test can enter is a branch nobody has checked.
    pub async fn announce_import(
        &self,
        payload: &serde_json::Value,
        recipients: &[(Uuid, String)],
    ) -> Result<(), WorkerError> {
        let data = &payload["data"];
        let run_id = data
            .get("runId")
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or_else(|| WorkerError::Job("the event has no runId".to_string()))?;
        let status = data
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        let counts = data.get("counts").cloned().unwrap_or_default();
        let number = |key: &str| {
            counts
                .get(key)
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
        };

        if recipients.is_empty() {
            tracing::info!(run = %run_id, "worker: an import finished with no administrator to tell");
            return Ok(());
        }

        let mut transaction = self.pool.begin().await?;
        for (account_id, email) in recipients {
            crate::notifications::queue_email(
                &mut transaction,
                Some(*account_id),
                email,
                "import-completed.v1",
                serde_json::json!({
                    "runId": run_id,
                    "status": status,
                    "total": number("total"),
                    "valid": number("valid"),
                    "invalid": number("invalid"),
                    "merged": number("merged"),
                    "new": number("new"),
                }),
            )
            .await?;
        }
        transaction.commit().await?;

        tracing::info!(
            run = %run_id,
            recipients = recipients.len(),
            status,
            "worker: import announced"
        );
        Ok(())
    }

    /// Delivers one queued notification.
    ///
    /// Returns `Ok` when the job needs no further attempt, including when the notification
    /// was already terminal or its address is suppressed.
    async fn send(&self, job: &myota_ops::Job) -> Result<(), WorkerError> {
        let id = job
            .payload
            .get("notificationId")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| WorkerError::Job("the job has no notificationId".to_string()))?;
        let id = Uuid::parse_str(id)
            .map_err(|_| WorkerError::Job(format!("{id:?} is not a notification id")))?;

        let Some(pending) = notifications::pending(&self.pool, id).await? else {
            // Delivered, dead, suppressed, or the row is gone. A second claim of the same
            // job is a second run that should do nothing.
            return Ok(());
        };

        let to = pending.to();
        if to.is_empty() {
            return self
                .give_up(&pending, "the notification has no recipient", false)
                .await;
        }
        if notifications::is_suppressed(&self.pool, &to).await? {
            notifications::suppressed(&self.pool, pending.id, &to).await?;
            tracing::warn!(notification = %pending.id, "worker: address is suppressed");
            return Ok(());
        }

        let Some(mailer) = &self.mailer else {
            return Err(WorkerError::Job("no mail transport".to_string()));
        };

        // A template that cannot be rendered will not render on the eighth attempt either,
        // so the notification is retired instead of the job retried.
        let message = match email::render(
            &pending.template,
            &pending.payload,
            &self.config.public_base_url,
        ) {
            Ok(message) => message,
            Err(error) => {
                return self.give_up(&pending, &error.to_string(), false).await;
            }
        };
        match mailer.send(&to, &message).await {
            Ok(provider_id) => {
                notifications::delivered(
                    &self.pool,
                    pending.id,
                    &provider_id,
                    pending.attempts + 1,
                )
                .await?;
                Ok(())
            }
            Err(error) => {
                let reason = error.to_string();
                self.give_up(&pending, &reason, error.is_transient()).await
            }
        }
    }

    /// Records a failed send and says whether the job is finished with.
    ///
    /// A rendered-away failure is terminal; a transient one is retried by failing the job.
    async fn give_up(
        &self,
        pending: &notifications::Pending,
        reason: &str,
        transient: bool,
    ) -> Result<(), WorkerError> {
        let terminal = notifications::failed(
            &self.pool,
            pending.id,
            pending.attempts + 1,
            reason,
            transient,
        )
        .await?;
        if terminal {
            tracing::error!(
                notification = %pending.id,
                %reason,
                "worker: notification is dead"
            );
            return Ok(());
        }
        Err(WorkerError::Job(reason.to_string()))
    }
}
