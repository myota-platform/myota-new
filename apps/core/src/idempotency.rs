//! Request-level idempotency, which is what `ops.idempotency_record` was built for.
//!
//! A mutating call that a caller can submit twice — a double-clicked redrive, a retried
//! request over a flaky connection — carries an `Idempotency-Key`. The first submission
//! performs the work and stores the response; a replay with the same key and the same body
//! returns that stored response and performs nothing.
//!
//! ## The three answers a replay can get
//!
//! | Situation | Answer |
//! | --- | --- |
//! | first submission | the work runs, and its response is stored |
//! | replay, same key, same body | the stored response, status and body |
//! | replay, same key, **different** body | `422 about:blank#idempotency-key-reused` |
//! | replay while the first is still running | `409`, because there is no stored response yet |
//!
//! The last row is the one worth being explicit about. A placeholder row is written *before*
//! the work, so two concurrent submissions cannot both run; the second sees the placeholder
//! and answers `409` rather than waiting. That is honest — the operation is in flight, and a
//! caller that retries with the same key a moment later gets the real response.
//!
//! ## Why the body hash is of the caller, not literally the body
//!
//! These endpoints take no body: the operation is named by its path. So the hash covers the
//! scope (which includes the path and the resource id) and the actor. Two different
//! administrators sending the same key for the same notification therefore collide, which is
//! what the key is for: a key is a caller's promise that "this is the same request".

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::problem::{Problem, ProblemType};

/// How long a stored response answers replays. The contract says twenty-four hours.
const RETENTION_HOURS: i64 = 24;

/// The header the contract names.
const HEADER: &str = "idempotency-key";

/// Reads the key, or refuses with the validation error the contract implies for a missing
/// required header.
pub fn key_from(headers: &HeaderMap) -> Result<String, Problem> {
    let key = headers
        .get(HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or_default();

    if key.len() < 8 || key.len() > 128 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "An `Idempotency-Key` header of 8 to 128 characters is required: this call can be \
             submitted twice, and without a key the second submission would perform it again.",
        ));
    }
    Ok(key.to_string())
}

/// The hash stored beside the key, so "same key, different request" is detectable.
#[must_use]
pub fn hash(identity: &str) -> String {
    let digest = Sha256::digest(identity.as_bytes());
    // Lowercase hex, built with `write!` rather than `format!` per byte: the clippy lint is
    // right that a `format!` in a `map` allocates once per byte for a string that is then
    // thrown away, and this runs on every mutating request that carries a key.
    use std::fmt::Write as _;
    digest
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Claims the key, or returns the answer a replay is owed.
///
/// `Ok(None)` means the caller owns the operation and must call [`record`] when it finishes.
/// `Ok(Some(response))` is a completed replay. An error is the `422` or the `409`.
pub async fn begin(
    pool: &PgPool,
    scope: &str,
    key: &str,
    request_hash: &str,
) -> Result<Option<Response>, Problem> {
    // The insert is the claim: `ON CONFLICT DO NOTHING` means exactly one submission creates
    // the row, and every other one falls through to the read below.
    let claimed = sqlx::query(
        "INSERT INTO ops.idempotency_record
             (scope, key, request_hash, response, status, expires_at)
         VALUES ($1, $2, $3, 'null'::jsonb, 0, now() + ($4 || ' hours')::interval)
         ON CONFLICT (scope, key) DO NOTHING",
    )
    .bind(scope)
    .bind(key)
    .bind(request_hash)
    .bind(RETENTION_HOURS.to_string())
    .execute(pool)
    .await
    .map_err(internal)?;

    if claimed.rows_affected() == 1 {
        return Ok(None);
    }

    let existing = sqlx::query_as::<_, (String, i32, Value)>(
        "SELECT request_hash, status, response
           FROM ops.idempotency_record
          WHERE scope = $1 AND key = $2 AND expires_at > now()",
    )
    .bind(scope)
    .bind(key)
    .fetch_optional(pool)
    .await
    .map_err(internal)?;

    let Some((stored_hash, status, body)) = existing else {
        // The row expired between the insert and this read — a window of microseconds at the
        // boundary. Treating it as a fresh operation is right: nothing was stored to replay.
        return Ok(None);
    };

    if stored_hash != request_hash {
        return Err(Problem::new(
            ProblemType::IdempotencyKeyReused,
            "That `Idempotency-Key` was used for a different request. Use a new key, or repeat \
             the original request exactly.",
        ));
    }

    if status == 0 {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That request is still being processed. Retry with the same key to read its result.",
        ));
    }

    Ok(Some(
        (
            StatusCode::from_u16(u16::try_from(status).unwrap_or(200)).unwrap_or(StatusCode::OK),
            axum::Json(body),
        )
            .into_response(),
    ))
}

/// Stores the response a replay will receive. Best-effort after the work has committed: a
/// failure here means the replay answer is `409` rather than the stored body, which is a
/// worse answer to a duplicate than a second execution.
pub async fn record(
    pool: &PgPool,
    scope: &str,
    key: &str,
    request_hash: &str,
    status: u16,
    body: &Value,
) -> Result<(), Problem> {
    sqlx::query(
        "UPDATE ops.idempotency_record
            SET status = $4, response = $5
          WHERE scope = $1 AND key = $2 AND request_hash = $3",
    )
    .bind(scope)
    .bind(key)
    .bind(request_hash)
    .bind(i32::from(status))
    .bind(body)
    .execute(pool)
    .await
    .map_err(internal)?;
    Ok(())
}

/// A key for a scope that has no natural id, so two callers cannot collide by accident.
#[must_use]
pub fn scoped(scope: &str, id: Uuid) -> String {
    format!("{scope}:{id}")
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "the idempotency record failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_key_is_refused_by_name() {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER, "short".parse().unwrap());
        let problem = key_from(&headers).expect_err("five characters is under the minimum");
        assert!(problem.detail.contains("8 to 128"));
    }

    #[test]
    fn the_hash_separates_two_requests_that_differ_only_by_actor() {
        assert_ne!(
            hash("redrive:a\n11111111-1111-4111-8111-111111111111"),
            hash("redrive:a\n22222222-2222-4222-8222-222222222222")
        );
        assert_eq!(hash("same"), hash("same"));
    }
}
