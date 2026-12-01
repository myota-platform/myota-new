//! Consuming a peer's event feed: `core puller`.
//!
//! ## What this service consumes, and why
//!
//! `geodata.import.completed.v1`. An import that finishes is something the people who run the
//! catalogue want to know about — a run that staged 4 000 candidates, or one that failed on a
//! malformed file. Until now that event was published into the outbox and read by nobody
//! (X21 closed the publish half; this is the first reader).
//!
//! The reaction is a **job**, not inline work: `import.notify` goes into `ops.job`, the existing
//! worker claims it, and each administrator with a catalogue scope gets one email. That means a
//! failed send is retried and dead-lettered like every other job rather than replaying the feed.
//!
//! ## Why the cursor lives in this database
//!
//! `ops.consumer_checkpoint` is in `myota_core`, so `core` is the only service that can move it —
//! and the only one that can deliver these jobs. There is no shared queue to disagree about. The
//! lease (`ops::puller::claim`) is what stops two `core-puller` replicas delivering one event
//! twice, and the idempotency that matters is the job's primary key being the **event's** id.
//!
//! ## Why the token is minted here
//!
//! `core` is the issuer, so it does not need a credential to call a peer: it signs a service
//! token for itself, exactly as `/internal/token` does for everyone else. That is a deliberate
//! asymmetry — every other service has to hold a secret; the issuer holds the signing key, and a
//! secret beside it would be a second way to be `core`.

use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::token::TokenService;

/// How long one pull may take before the pass is abandoned and retried.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// How many events one pull asks for.
const BATCH: i64 = 200;
/// How long the cursor's lease is held. Longer than a pass, so a slow fetch does not hand the
/// lease to a second replica mid-batch; short enough that a crashed puller is replaced quickly.
const LEASE_SECONDS: i64 = 60;

/// The subscription this consumer runs.
#[must_use]
pub fn subscription() -> myota_ops::puller::Subscription {
    myota_ops::puller::Subscription {
        consumer: "core".to_string(),
        source: "geodata".to_string(),
        kinds: vec![(
            "geodata.import.completed.v1".to_string(),
            "import.notify".to_string(),
        )],
    }
}

/// Why one pull could not run.
#[derive(Debug, thiserror::Error)]
pub enum PullError {
    /// The feed could not be reached or answered something other than a batch.
    #[error("the feed at {url} answered: {detail}")]
    Feed {
        /// The URL asked.
        url: String,
        /// What went wrong.
        detail: String,
    },
    /// The batch was delivered but not applied.
    #[error("applying the batch failed: {0}")]
    Apply(#[from] sqlx::Error),
    /// The producer could not be told the position.
    ///
    /// Not fatal: the position is in this database, and the acknowledgement only controls what
    /// the producer may trim. A missing ack delays a trim; it never re-delivers.
    #[error("the acknowledgement failed: {0}")]
    Ack(String),
}

/// One pull: claim the cursor, read what is new, write the jobs, acknowledge, release.
///
/// `subscription` is a parameter rather than a constant read inside, because it *is*
/// configuration: the consumer name keys the checkpoint, and a test that ran two subscriptions
/// against one database would need two names to be isolated from itself.
///
/// Returns `Ok(0)` when another replica holds the lease or nothing new was published — the
/// steady state — and otherwise the number of jobs written.
pub async fn pull_once(
    pool: &PgPool,
    tokens: &TokenService,
    geodata_url: &str,
    owner: &str,
    subscription: &myota_ops::puller::Subscription,
) -> Result<usize, PullError> {
    let Some(position) = myota_ops::puller::claim(
        pool,
        owner,
        &subscription.consumer,
        &subscription.source,
        LEASE_SECONDS,
    )
    .await?
    else {
        return Ok(0);
    };

    let outcome = fetch_and_apply(pool, tokens, geodata_url, subscription, position).await;
    let released =
        myota_ops::puller::release(pool, owner, &subscription.consumer, &subscription.source).await;

    let enqueued = outcome?;
    released?;
    Ok(enqueued)
}

async fn fetch_and_apply(
    pool: &PgPool,
    tokens: &TokenService,
    geodata_url: &str,
    subscription: &myota_ops::puller::Subscription,
    position: i64,
) -> Result<usize, PullError> {
    let (token, _expires_at) = tokens.issue_service("core");
    let url = format!(
        "{}/internal/events?after={position}&limit={BATCH}&types={}",
        geodata_url.trim_end_matches('/'),
        subscription.types()
    );

    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|error| PullError::Feed {
            url: url.clone(),
            detail: error.to_string(),
        })?;
    let response = client
        .get(&url)
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|error| PullError::Feed {
            url: url.clone(),
            detail: error.to_string(),
        })?;
    if !response.status().is_success() {
        return Err(PullError::Feed {
            url,
            detail: format!("status {}", response.status()),
        });
    }
    let body: Value = response.json().await.map_err(|error| PullError::Feed {
        url: url.clone(),
        detail: error.to_string(),
    })?;

    let delivered = body
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(myota_ops::puller::Delivered::from_json)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|detail| PullError::Feed {
            url: url.clone(),
            detail,
        })?;

    if delivered.is_empty() {
        return Ok(0);
    }

    let applied = myota_ops::puller::apply(pool, subscription, &delivered).await?;

    // The acknowledgement is advisory: it lets the producer trim below what this consumer has
    // applied. It runs after the commit so a failed ack can never let an event be trimmed
    // before its job exists.
    let ack = serde_json::json!({
        "consumer": subscription.consumer,
        "source": subscription.source,
        "seq": applied.position,
    });
    let _ = client
        .post(format!(
            "{}/internal/events/ack",
            geodata_url.trim_end_matches('/')
        ))
        .header("authorization", format!("Bearer {token}"))
        .json(&ack)
        .send()
        .await
        .and_then(|response| response.error_for_status().map(|_| ()))
        .map_err(|error| tracing::warn!(%error, "consumer: the acknowledgement failed"));

    tracing::info!(
        received = applied.received,
        enqueued = applied.enqueued,
        position = applied.position,
        "consumer: pulled a batch"
    );
    Ok(applied.enqueued)
}

/// The accounts an import should be reported to.
///
/// Every open grant whose role carries a catalogue scope, because those are the people who work
/// with the catalogue: `geodata.review` and `geodata.import` are the two scopes an import's
/// outcome is about. Deduplicated by account, since an account can hold both through one role.
pub async fn catalogue_administrators(pool: &PgPool) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT DISTINCT a.id, a.email::text
           FROM account a
           JOIN account_role r ON r.account_id = a.id AND r.valid_to IS NULL
           JOIN role_definition d ON d.role_code = r.role_code
          WHERE a.status = 'active'
            AND (d.scopes && ARRAY['geodata.review', 'geodata.import']::text[])",
    )
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The production mapping, asserted where it lives: a change to the subscription that
    /// forgot the consumer's job kind would be an event nobody acts on.
    #[test]
    fn an_import_outcome_becomes_the_job_the_worker_handles() {
        let subscription = subscription();
        assert_eq!(subscription.consumer, "core");
        assert_eq!(subscription.source, "geodata");
        assert_eq!(
            subscription.kind_for("geodata.import.completed.v1"),
            Some("import.notify"),
            "the worker handles this kind; a different one would be completed silently"
        );
        assert_eq!(subscription.kind_for("geodata.entity.published.v1"), None);
        assert_eq!(subscription.types(), "geodata.import.completed.v1");
    }
}
