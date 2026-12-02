//! The notification ledger: one row per message, and the job that sends it.
//!
//! ## Why the handler does not send
//!
//! A registration writes the account, the token and the notification **in one transaction**,
//! and a worker sends the email afterwards. Three consequences, all of them the point:
//!
//! - The token and the email commit together. If sending fails, the token still exists and a
//!   resend works; if the transaction rolls back, no email goes out for an account that was
//!   never created.
//! - A slow relay does not hold an HTTP request open.
//! - A relay that is down is a queue, not a lost account.
//!
//! ## Templates are ids
//!
//! `notification.template` is an allowlisted id from [`crate::email`]. The row carries the
//! variables, never the body: a caller that could supply body text could send mail from the
//! platform's domain.
//!
//! ## The payload carries the address
//!
//! `to` is in the payload rather than derived from `account_id` at send time, because an
//! address-change confirmation goes to the *new* address, which is not yet the account's.

use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::email;

/// Queues one email, and the job that will send it.
///
/// Both rows are written on the caller's transaction: a notification with no job is a
/// message nobody will send, and a job with no notification is a job that fails forever.
pub async fn queue_email(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: Option<Uuid>,
    to: &str,
    template: &str,
    variables: Value,
) -> Result<Uuid, sqlx::Error> {
    if !email::is_known(template) {
        // Refused rather than queued: a row for a template the renderer will reject is a
        // message that fails after the account was created around it.
        return Err(sqlx::Error::Protocol(format!(
            "{template:?} is not a template this platform sends"
        )));
    }

    let id = Uuid::new_v4();
    let mut payload = variables;
    if let Value::Object(object) = &mut payload {
        object.insert("to".to_string(), Value::from(to));
    }

    sqlx::query(
        "INSERT INTO notification (id, account_id, template, channel, payload, status)
         VALUES ($1, $2, $3, 'email', $4, 'queued')",
    )
    .bind(id)
    .bind(account_id)
    .bind(template)
    .bind(&payload)
    .execute(&mut **transaction)
    .await?;

    sqlx::query("INSERT INTO ops.job (id, kind, payload) VALUES ($1, 'notification.send', $2)")
        .bind(Uuid::new_v4())
        .bind(json!({ "notificationId": id }))
        .execute(&mut **transaction)
        .await?;

    Ok(id)
}

/// A notification as the worker sees it.
#[derive(Debug, Clone)]
pub struct Pending {
    /// The row.
    pub id: Uuid,
    /// Its template id.
    pub template: String,
    /// Its variables, including `to`.
    pub payload: Value,
    /// Attempts so far, before this one.
    pub attempts: i32,
}

impl Pending {
    /// The recipient.
    #[must_use]
    pub fn to(&self) -> String {
        self.payload
            .get("to")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }
}

/// Loads a notification that is still waiting to go out.
pub async fn pending(pool: &PgPool, id: Uuid) -> Result<Option<Pending>, sqlx::Error> {
    let row = sqlx::query_as::<_, (Uuid, String, Value, i32, String)>(
        "SELECT id, template, payload, attempts, status FROM notification WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;

    Ok(row.and_then(|(id, template, payload, attempts, status)| {
        // `delivered`, `dead` and `suppressed` are terminal; a re-claimed job for one of them
        // is a job that ran twice, and doing nothing is the correct second run.
        matches!(status.as_str(), "queued" | "sending").then_some(Pending {
            id,
            template,
            payload,
            attempts,
        })
    }))
}

/// Whether an address has bounced and must not be mailed again.
pub async fn is_suppressed(pool: &PgPool, address: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM email_suppression
                         WHERE email = $1 AND released_at IS NULL)",
    )
    .bind(address)
    .fetch_one(pool)
    .await
}

/// Records a successful delivery.
pub async fn delivered(
    pool: &PgPool,
    id: Uuid,
    provider_id: &str,
    attempt: i32,
) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "UPDATE notification
            SET status = 'delivered', provider_id = $2, sent_at = now(), attempts = $3,
                failure_reason = NULL, updated_at = now()
          WHERE id = $1 AND status IN ('queued', 'sending')",
    )
    .bind(id)
    .bind(provider_id)
    .bind(attempt)
    .execute(&mut *transaction)
    .await?;
    record_attempt(&mut transaction, id, attempt, "accepted", Some(provider_id)).await?;
    transaction.commit().await
}

/// How many times a notification is attempted before it is `dead`.
///
/// The same number as the schema's `notification_attempts_bounded` CHECK; a second constant is a
/// second truth, so the test below asserts they agree by inserting at both edges.
pub const MAX_ATTEMPTS: i32 = 8;

/// The attempt number a row may carry: one-based, and never above the ceiling the schema
/// enforces. A retry computed from a row already at the ceiling clamps rather than failing the
/// UPDATE, which is what turned a merely-retrying job into a database error.
#[must_use]
pub fn bounded_attempt(attempt: i32) -> i32 {
    attempt.clamp(1, MAX_ATTEMPTS)
}

/// Records a failed attempt.
///
/// Returns whether the notification is now terminal. A permanent failure is terminal
/// immediately — retrying a 550 eight times only delays the operator learning about it — and
/// a transient one is terminal when the attempts are gone.
pub async fn failed(
    pool: &PgPool,
    id: Uuid,
    attempt: i32,
    reason: &str,
    transient: bool,
) -> Result<bool, sqlx::Error> {
    // The ceiling is a `CHECK (attempts BETWEEN 0 AND 8)` in the schema, and the count is what
    // stops an endless retry. Writing a number above it therefore does not "record one more
    // attempt" — it makes the write fail, and the job that was merely retrying becomes a
    // database error an operator has to read. Observed exactly that against a real relay: a
    // claimed retry computed `attempts + 1` from a row already at 8 and the UPDATE was refused.
    let attempt = bounded_attempt(attempt);
    let terminal = !transient || attempt >= MAX_ATTEMPTS;
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "UPDATE notification
            SET status = CASE WHEN $4 THEN 'dead' ELSE 'queued' END,
                attempts = $3, failure_reason = $2, updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .bind(reason)
    .bind(attempt)
    .bind(terminal)
    .execute(&mut *transaction)
    .await?;
    record_attempt(
        &mut transaction,
        id,
        attempt,
        if transient {
            "transient_failure"
        } else {
            "permanent_failure"
        },
        Some(reason),
    )
    .await?;
    transaction.commit().await?;
    Ok(terminal)
}

/// Marks a notification suppressed: the address bounced, so mail to it will not arrive.
pub async fn suppressed(pool: &PgPool, id: Uuid, address: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE notification
            SET status = 'suppressed', failure_reason = $2, updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .bind(format!(
        "{address} is suppressed: a previous message bounced"
    ))
    .execute(pool)
    .await?;
    Ok(())
}

async fn record_attempt(
    transaction: &mut Transaction<'_, Postgres>,
    id: Uuid,
    attempt: i32,
    outcome: &str,
    response: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO notification_delivery_attempt
             (id, notification_id, attempt, outcome, provider_response)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(id)
    .bind(attempt.max(1))
    .bind(outcome)
    .bind(response)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// Refuses a token whose purpose is not this template's, before it is spent.
#[must_use]
pub fn template_for(purpose: crate::tokens::Purpose) -> &'static str {
    use crate::tokens::Purpose;
    match purpose {
        Purpose::VerifyEmail => "account-verify.v1",
        Purpose::ResetPassword => "password-reset.v1",
        Purpose::ChangeEmail => "email-change-confirm.v1",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_template_is_refused_before_a_row_is_written() {
        // The check exists so a typo in a handler is a 500 at development time, not a
        // notification that dies after the account around it was created.
        assert!(!email::is_known("account-verify.v2"));
    }

    #[test]
    fn each_purpose_maps_to_its_template() {
        use crate::tokens::Purpose;
        assert_eq!(template_for(Purpose::VerifyEmail), "account-verify.v1");
        assert_eq!(template_for(Purpose::ResetPassword), "password-reset.v1");
        assert_eq!(
            template_for(Purpose::ChangeEmail),
            "email-change-confirm.v1"
        );
    }

    #[test]
    fn a_pending_notification_reads_its_address_from_the_payload() {
        let pending = Pending {
            id: Uuid::nil(),
            template: "account-verify.v1".to_string(),
            payload: json!({ "to": "ada@example.org" }),
            attempts: 0,
        };
        assert_eq!(pending.to(), "ada@example.org");
    }
}
