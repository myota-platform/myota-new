//! A fixed-window counter over the `login_rate_limit` table.
//!
//! One table and one function for every limit in the service: sign-in, resend, recovery.
//! The key includes the operation (`resend:account:…`), so two operations on one address
//! do not share a budget — someone who resends three verification mails has not used up
//! their password resets.
//!
//! A fixed window rather than a sliding one: the table is a counter and a timestamp, the
//! behaviour at the boundary (a burst of twice the limit around the window edge) is
//! acceptable for mail and sign-in, and a sliding window would need a row per request.

use chrono::Duration;

use sqlx::PgPool;

/// Counts one attempt against `key`, returning whether it is within `limit`.
///
/// Returns `Err` when the database is unavailable; callers decide whether that is a 429
/// (fail closed, for mail) or a 500.
pub async fn hit(
    pool: &PgPool,
    key: &str,
    limit: i64,
    window: Duration,
) -> Result<bool, sqlx::Error> {
    let key_hash = crate::hex_lower(&{
        use sha2::{Digest, Sha256};
        Sha256::digest(key.as_bytes())
    });
    let count: i32 = sqlx::query_scalar(
        "INSERT INTO login_rate_limit (key_hash, window_started_at, request_count)
         VALUES ($1, now(), 1)
         ON CONFLICT (key_hash) DO UPDATE
             SET request_count = CASE
                     WHEN login_rate_limit.window_started_at <= now() - make_interval(secs => $2)
                     THEN 1 ELSE login_rate_limit.request_count + 1 END,
                 window_started_at = CASE
                     WHEN login_rate_limit.window_started_at <= now() - make_interval(secs => $2)
                     THEN now() ELSE login_rate_limit.window_started_at END,
                 updated_at = now()
         RETURNING request_count",
    )
    .bind(&key_hash)
    .bind(window.num_seconds() as f64)
    .fetch_one(pool)
    .await?;
    Ok(i64::from(count) <= limit)
}

/// Whether `key` is currently over its limit, without counting this call.
///
/// Used where the attempt must not be counted until it succeeds — a sign-in that fails for
/// the wrong password counts against the account's password limit, not against the
/// resend budget.
pub async fn exceeded(
    pool: &PgPool,
    key: &str,
    limit: i64,
    window: Duration,
) -> Result<bool, sqlx::Error> {
    use sha2::{Digest, Sha256};
    let key_hash = crate::hex_lower(&Sha256::digest(key.as_bytes()));
    let row: Option<(i32,)> = sqlx::query_as(
        "SELECT request_count FROM login_rate_limit
          WHERE key_hash = $1
            AND window_started_at > now() - make_interval(secs => $2)",
    )
    .bind(&key_hash)
    .bind(window.num_seconds() as f64)
    .fetch_optional(pool)
    .await?;
    Ok(row
        .map(|(count,)| i64::from(count) >= limit)
        .unwrap_or(false))
}
