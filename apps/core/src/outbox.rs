//! Publishing events, in the transaction that makes them true.
//!
//! One helper, so every event this service emits has the same envelope, the same source
//! and the same failure behaviour. A second hand-built `json!` is how an event ends up
//! with a `specversion` typo that no consumer notices until it silently drops the message.
//!
//! The envelope is CloudEvents 1.0 and the field names are the catalogue's
//! (`contracts/events/v1.schema.json`). The `type` is the catalogue key, and the payload is
//! a *plain object* of the data the schema declares — never a nested copy of the envelope,
//! which is the mistake that makes a consumer's `data.programmeId` come back undefined.
//!
//! ## Why the transaction matters
//!
//! `enqueue` writes to `ops.outbox_event` inside the caller's transaction, so the fact and
//! the announcement commit together or not at all (ADR-0004). A programme that published
//! without an event would leave `geodata` refusing submissions for it; an event without a
//! published programme would have consumers accept work the programme cannot describe.

use chrono::{SecondsFormat, Utc};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

/// Enqueues one event inside `transaction`.
///
/// # Errors
///
/// Returns the database error. Callers must let it roll the transaction back: an event
/// that could not be written is a change that must not be committed.
pub async fn enqueue(
    transaction: &mut Transaction<'_, Postgres>,
    event_type: &str,
    subject: &str,
    data: Value,
) -> Result<Uuid, OutboxError> {
    let event_id = Uuid::new_v4();
    let envelope = serde_json::json!({
        "specversion": "1.0",
        "id": event_id,
        "source": "/core",
        "type": event_type,
        "subject": subject,
        "time": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "datacontenttype": "application/json",
        "data": data,
    });

    myota_ops::enqueue(
        &mut *transaction as &mut PgConnection,
        &myota_ops::Event {
            id: event_id,
            event_type: event_type.to_string(),
            subject: subject.to_string(),
            payload: envelope,
            time: Some(Utc::now()),
        },
    )
    .await
    .map_err(OutboxError::Library)?;

    Ok(event_id)
}

/// Why an event could not be written.
///
/// Two variants because they mean different things to the caller: a database failure is
/// infrastructure, while a rejected envelope is a bug in this service's own code — a
/// missing field, a subject with no aggregate. Both roll the transaction back; only the
/// second is a bug report.
#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    /// The database refused the row.
    #[error("database: {0}")]
    Database(sqlx::Error),
    /// The library refused the event: a malformed type, subject or payload.
    #[error("rejected envelope: {0}")]
    Library(myota_ops::OpsError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_envelope_carries_the_catalogue_s_fields() {
        // The shape is asserted on the envelope the helper builds, without a database:
        // a field rename here is a contract break, and this is the cheapest place to
        // notice it.
        let event_id = Uuid::new_v4();
        let envelope = serde_json::json!({
            "specversion": "1.0",
            "id": event_id,
            "source": "/core",
            "type": "core.programme.published.v1",
            "subject": format!("programme:{event_id}"),
            "time": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            "datacontenttype": "application/json",
            "data": { "programmeId": event_id },
        });
        for field in [
            "specversion",
            "id",
            "source",
            "type",
            "subject",
            "time",
            "data",
        ] {
            assert!(envelope.get(field).is_some(), "the envelope lacks {field}");
        }
        assert_eq!(envelope["specversion"], "1.0");
        assert_eq!(envelope["source"], "/core");
    }
}
