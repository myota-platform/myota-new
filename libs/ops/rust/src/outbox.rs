//! The transactional outbox: write the event inside the domain transaction.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{partition_default, OpsError, Result};

/// One fact, ready to be written to the outbox.
#[derive(Debug, Clone)]
pub struct Event {
    /// The event's identity. On the consuming side it becomes the job id, which is what
    /// makes a duplicate delivery a no-op rather than a double count.
    pub id: Uuid,
    /// `<service>.<aggregate>.<past-tense fact>.v<major>`.
    pub event_type: String,
    /// `<aggregate>:<id>`. The partition is derived from this.
    pub subject: String,
    /// The event body, stored as jsonb.
    pub payload: Value,
    /// When the fact became true. Defaults to now when absent.
    pub time: Option<DateTime<Utc>>,
}

impl Event {
    /// Builds an event with a fresh id and the current time.
    #[must_use]
    pub fn new(event_type: impl Into<String>, subject: impl Into<String>, payload: Value) -> Self {
        Self {
            id: Uuid::new_v4(),
            event_type: event_type.into(),
            subject: subject.into(),
            payload,
            time: Some(Utc::now()),
        }
    }

    /// The CloudEvent this event stores, as `contracts/events/*.json` describe it.
    ///
    /// **One shape for every producer.** The library used to store the bare `payload`, while
    /// `core` wrapped its own envelope before calling `enqueue` — two shapes in one table, and a
    /// consumer reading `payload["data"]` got `null` for every `geodata` event. Found when X31's
    /// consumer ran for the first time; the fix is here, where both producers meet.
    ///
    /// `source` is derived from the type's first segment (`core.programme.updated.v1` → `/core`),
    /// which is the convention the contract already uses: a type names the service that owns it.
    #[must_use]
    pub fn envelope(&self) -> Value {
        let source = format!(
            "/{}",
            self.event_type.split('.').next().unwrap_or("unknown")
        );
        serde_json::json!({
            "specversion": "1.0",
            "id": self.id,
            "source": source,
            "type": self.event_type,
            "subject": self.subject,
            "time": self
                .time
                .unwrap_or_else(Utc::now)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "datacontenttype": "application/json",
            "data": self.payload,
        })
    }

    /// Rejects an event that cannot be stored meaningfully.
    fn validate(&self) -> Result<()> {
        if self.id == Uuid::nil() {
            return Err(OpsError::Invalid("an event needs an id".into()));
        }
        if self.event_type.is_empty() {
            return Err(OpsError::Invalid("an event needs a type".into()));
        }
        if self.subject.is_empty() {
            return Err(OpsError::Invalid("an event needs a subject".into()));
        }
        Ok(())
    }
}

/// An event as stored: the caller's event plus the sequence number the database
/// assigned.
#[derive(Debug, Clone)]
pub struct Enqueued {
    pub event: Event,
    /// Monotonic per database and **not contiguous**. A cursor, never a count.
    pub seq: i64,
    pub partition: i16,
}

impl Enqueued {
    #[must_use]
    pub fn id(&self) -> Uuid {
        self.event.id
    }

    /// This event as the contract's `EventEnvelope`: the CloudEvents attributes flattened
    /// beside `data`, which is the body a consumer acts on.
    ///
    /// One function rather than one `serde_json::json!` per service, because the feed's shape
    /// is the contract and two services spelling it are two chances to differ. `data` comes out
    /// of the stored envelope rather than beside it: a row holds the whole CloudEvent, and a
    /// consumer wants the fact, not the envelope it arrived in.
    #[must_use]
    pub fn to_envelope(&self) -> Value {
        // A row written before `Event::envelope` existed holds the bare data; one written
        // since holds a CloudEvent. Both are readable — a replay from zero in an environment
        // that predates the change must not deliver `data: null`.
        let data = self
            .event
            .payload
            .get("data")
            .cloned()
            .unwrap_or_else(|| self.event.payload.clone());
        serde_json::json!({
            "seq": self.seq,
            "id": self.event.id,
            "type": self.event.event_type,
            "subject": self.event.subject,
            "partition": self.partition,
            "time": self
                .event
                .payload
                .get("time")
                .cloned()
                .unwrap_or(Value::Null),
            "data": data,
        })
    }
}

/// Writes an event inside the caller's transaction.
///
/// It takes a connection that is already in a transaction on purpose: the promise of the
/// transactional outbox is that the event and the domain change commit together, so the
/// signature makes the wrong thing impossible.
///
/// The partition is computed here from the subject, so no caller can choose one and
/// silently break ordering for its aggregate.
pub async fn enqueue(conn: &mut PgConnection, event: &Event) -> Result<Enqueued> {
    event.validate()?;
    let partition = partition_default(&event.subject);
    let time = event.time.unwrap_or_else(Utc::now);

    let row: (i64,) = sqlx::query_as(
        "INSERT INTO ops.outbox_event (id, type, subject, partition, payload, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING seq",
    )
    .bind(event.id)
    .bind(&event.event_type)
    .bind(&event.subject)
    .bind(i32::from(partition))
    .bind(event.envelope())
    .bind(time)
    .fetch_one(&mut *conn)
    .await?;

    Ok(Enqueued {
        event: Event {
            time: Some(time),
            ..event.clone()
        },
        seq: row.0,
        partition: partition as i16,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One shape for every producer: the CloudEvent the contracts describe, with the data
    /// inside. The defect this closes was two shapes — the library storing the bare payload while
    /// `core` wrapped its own — and a consumer reading `payload.data` got `null` for half the
    /// table.
    #[test]
    fn an_event_stores_the_contracts_envelope() {
        let event = Event::new(
            "geodata.import.completed.v1",
            "import:7a3e",
            json!({ "runId": "7a3e" }),
        );
        let envelope = event.envelope();
        assert_eq!(envelope["specversion"], "1.0");
        assert_eq!(envelope["type"], "geodata.import.completed.v1");
        assert_eq!(
            envelope["source"], "/geodata",
            "the type names the producer"
        );
        assert_eq!(envelope["subject"], "import:7a3e");
        assert_eq!(envelope["data"]["runId"], "7a3e");
        assert_eq!(envelope["id"], event.id.to_string());
    }

    /// A row written before the envelope existed holds the bare data, and the feed still reads
    /// it: a replay from zero must not deliver `data: null`.
    #[test]
    fn a_row_written_before_the_envelope_is_still_readable() {
        let bare = Enqueued {
            event: Event::new("core.test.v1", "subject", json!({ "runId": "7a3e" })),
            seq: 4,
            partition: 0,
        };
        assert_eq!(bare.to_envelope()["data"]["runId"], "7a3e");
    }
}
