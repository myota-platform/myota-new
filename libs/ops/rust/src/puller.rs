//! Pulling a peer's event feed into this service's job queue.
//!
//! ## Why the mechanism is here and the HTTP is not
//!
//! `libs/ops` has no HTTP client, and adding one would put a dependency the relay and the outbox
//! do not need into the library both services link. So the split is by *responsibility*:
//!
//! - **Here**: the cursor, the lease that stops two replicas delivering the same events, and the
//!   idempotent conversion of an event into a job. These are the parts whose failure modes are
//!   duplicates and lost events — the parts worth having once.
//! - **In each service**: fetching the feed with its own client, its own token and its own
//!   backoff, and acknowledging the position upstream.
//!
//! ## Why a job and not "handle it now"
//!
//! A consumer's reaction is work — send a mail, notify an administrator, evaluate an award — and
//! work belongs in `ops.job`, where it is retried, dead-lettered and visible in the Operations
//! screen. Handling it inside the pull would make the pull the unit of retry: a failure would
//! either replay every later event or be dropped.
//!
//! ## Why the job id is the event id
//!
//! A consumer can be restarted between "the job was written" and "the position was acked", so
//! it will see the same event twice. `ON CONFLICT (id) DO NOTHING` on a job whose primary key is
//! the **event's** id makes the second delivery a no-op *by construction* rather than by
//! remembering — the same rule the outbox uses for the events themselves.

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// One consumer's subscription: which event types become which job kinds.
///
/// `kinds` maps an event `type` to the job kind this service's worker handles. An event whose
/// type is not in the map is skipped and counted, not queued as something nobody handles: a job
/// whose kind has no handler returns `Ok` in every worker here, so it would be silently
/// completed and look like success.
#[derive(Debug, Clone)]
pub struct Subscription {
    /// This consumer's name in `ops.consumer_checkpoint`. Stable across deploys: changing it
    /// replays the feed from the beginning.
    pub consumer: String,
    /// The producer's name — `core`, `geodata`, `activity` — matching the event's `source`.
    pub source: String,
    /// Event type to job kind.
    pub kinds: Vec<(String, String)>,
}

impl Subscription {
    /// The job kind for an event type, if this consumer handles it.
    #[must_use]
    pub fn kind_for(&self, event_type: &str) -> Option<&str> {
        self.kinds
            .iter()
            .find(|(handled, _)| handled == event_type)
            .map(|(_, kind)| kind.as_str())
    }

    /// The event types to ask the producer for, as the feed's `types` parameter wants them.
    #[must_use]
    pub fn types(&self) -> String {
        self.kinds
            .iter()
            .map(|(event_type, _)| event_type.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// One event as the feed returned it.
#[derive(Debug, Clone)]
pub struct Delivered {
    /// The producer's sequence number, which is the cursor.
    pub seq: i64,
    /// The event's id, which becomes the job's id.
    pub id: Uuid,
    /// Its type, which decides the job kind.
    pub event_type: String,
    /// Its subject, kept so a job can name what it is about without unpacking the body.
    pub subject: String,
    /// The event's `data`.
    pub data: Value,
}

impl Delivered {
    /// Reads one event out of a feed response body.
    ///
    /// A body missing a field is a **protocol** error rather than a skipped event: the producer
    /// is this platform, so a malformed envelope is a bug to fix, and skipping it would hide the
    /// bug behind a cursor that moved past it.
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let seq = value
            .get("seq")
            .and_then(Value::as_i64)
            .ok_or_else(|| "an event has no seq".to_string())?;
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or_else(|| format!("event {seq} has no id"))?;
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("event {seq} has no type"))?
            .to_string();
        let subject = value
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(Self {
            seq,
            id,
            event_type,
            subject,
            data: value.get("data").cloned().unwrap_or(Value::Null),
        })
    }
}

/// What one batch did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// Events the producer delivered.
    pub received: usize,
    /// Jobs written. Fewer than `received` when an event was a re-delivery or its type is not
    /// in the subscription — both are normal.
    pub enqueued: usize,
    /// The cursor after the batch: the highest seq delivered, or the batch's starting point
    /// when it was empty.
    pub position: i64,
}

/// Leases the consumer's cursor and returns where it stands, or `None` when another replica
/// holds the lease.
///
/// The lease is what makes two replicas safe without a partition scheme: only one pulls at a
/// time, and the other idles for a second rather than delivering the same events. `partition` is
/// `0` because the feed is one globally ordered stream — the column exists for a future
/// partitioned pull, and naming that honestly is better than pretending this one is partitioned.
pub async fn claim(
    pool: &PgPool,
    owner: &str,
    consumer: &str,
    source: &str,
    lease_seconds: i64,
) -> Result<Option<i64>, sqlx::Error> {
    let row: Option<(i64,)> = sqlx::query_as(
        "INSERT INTO ops.consumer_checkpoint
             (consumer, source, partition, last_seq, lease_owner, lease_until)
         VALUES ($1, $2, 0, 0, $3, now() + make_interval(secs => $4::int))
         ON CONFLICT (consumer, source, partition) DO UPDATE
             SET lease_owner = EXCLUDED.lease_owner,
                 lease_until = EXCLUDED.lease_until
             WHERE ops.consumer_checkpoint.lease_until IS NULL
                OR ops.consumer_checkpoint.lease_until < now()
                OR ops.consumer_checkpoint.lease_owner = EXCLUDED.lease_owner
         RETURNING last_seq",
    )
    .bind(consumer)
    .bind(source)
    .bind(owner)
    .bind(lease_seconds)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(seq,)| seq))
}

/// Gives the lease back, so another replica can pull immediately rather than waiting for it to
/// expire.
pub async fn release(
    pool: &PgPool,
    owner: &str,
    consumer: &str,
    source: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE ops.consumer_checkpoint
            SET lease_owner = NULL, lease_until = NULL
          WHERE consumer = $1 AND source = $2 AND partition = 0 AND lease_owner = $3",
    )
    .bind(consumer)
    .bind(source)
    .bind(owner)
    .execute(pool)
    .await?;
    Ok(())
}

/// Writes a job per event and advances the cursor, in one transaction.
///
/// One transaction because the two must not disagree: a cursor that moved past an unwritten job
/// loses the work, and a job written without the cursor moving duplicates it on the next pass.
/// The duplication is the safe half — the job insert is idempotent — but the cursor is what makes
/// it rare.
pub async fn apply(
    pool: &PgPool,
    subscription: &Subscription,
    events: &[Delivered],
) -> Result<Applied, sqlx::Error> {
    let mut applied = Applied {
        received: events.len(),
        enqueued: 0,
        position: 0,
    };
    if events.is_empty() {
        return Ok(applied);
    }

    let mut transaction = pool.begin().await?;
    for event in events {
        applied.position = applied.position.max(event.seq);
        let Some(kind) = subscription.kind_for(&event.event_type) else {
            // Delivered but not subscribed for: skip, and let the cursor move past it. The feed
            // was asked for specific types, so this is the producer answering with something
            // else — a type that was added to the map on one side only.
            // Not logged: the library has no `tracing` dependency, and a skip is counted in
            // `received` rather than `enqueued` — the caller's log line reports both. A skip
            // that needs explaining is a bug in one of the two type lists, which the caller can
            // see by comparing them.
            let _ = &event.event_type;
            continue;
        };

        let payload = serde_json::json!({
            "source": subscription.source,
            "seq": event.seq,
            "subject": event.subject,
            "eventId": event.id,
            "data": event.data,
        });
        let inserted = sqlx::query(
            "INSERT INTO ops.job (id, kind, payload) VALUES ($1, $2, $3)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(event.id)
        .bind(kind)
        .bind(&payload)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        applied.enqueued += inserted as usize;
    }

    sqlx::query(
        "UPDATE ops.consumer_checkpoint
            SET last_seq = GREATEST(last_seq, $3)
          WHERE consumer = $1 AND source = $2 AND partition = 0",
    )
    .bind(&subscription.consumer)
    .bind(&subscription.source)
    .bind(applied.position)
    .execute(&mut *transaction)
    .await?;

    transaction.commit().await?;
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subscription() -> Subscription {
        Subscription {
            consumer: "core".to_string(),
            source: "geodata".to_string(),
            kinds: vec![(
                "geodata.import.completed.v1".to_string(),
                "import.notify".to_string(),
            )],
        }
    }

    #[test]
    fn a_subscription_asks_only_for_what_it_handles() {
        assert_eq!(
            subscription().types(),
            "geodata.import.completed.v1",
            "the feed is asked for the types this consumer maps, not every type"
        );
        assert_eq!(
            subscription().kind_for("geodata.import.completed.v1"),
            Some("import.notify")
        );
        assert_eq!(subscription().kind_for("core.role.changed.v1"), None);
    }

    #[test]
    fn an_event_without_an_id_is_a_protocol_error() {
        let error = Delivered::from_json(&serde_json::json!({ "seq": 4, "type": "x.v1" }))
            .expect_err("refused");
        assert!(error.contains("no id"), "{error}");
    }

    #[test]
    fn an_event_reads_the_body_out_of_data() {
        let delivered = Delivered::from_json(&serde_json::json!({
            "seq": 9,
            "id": "018f3c1e-0000-4000-8000-000000000001",
            "type": "geodata.import.completed.v1",
            "subject": "import:7a3e",
            "data": { "runId": "7a3e" },
        }))
        .expect("an event");
        assert_eq!(delivered.seq, 9);
        assert_eq!(delivered.data["runId"], "7a3e");
    }
}
