//! The notification ledger and the suppression list, as an operator reads them.
//!
//! `notification`, `notification_delivery_attempt`, `notification_bounce` and
//! `email_suppression` were written by the delivery path and read by nothing but SQL. An
//! operator told "the email never arrived" could see the account and not the message — which
//! is the shape X13 and X11 closed in their own areas, and the same shape here.
//!
//! ## Two scopes, and why the split is where it is
//!
//! Reading the ledger is `audit.read`: it is someone else's mail, and the roles that hold
//! `audit.read` (`platform_admin`, `auditor`) are the ones asked to diagnose. Changing the
//! suppression list is `identity.admins.manage`: suppressing an address stops all mail to a
//! person, which is an act on an account rather than a read of the platform's history.
//!
//! ## Redrive does not reset the attempt count
//!
//! `notification.attempts` is what bounds the retry loop at eight and then declares the row
//! `dead`. Resetting it on a redrive would make "redrive" a way to retry forever, and the
//! failure it produces is an infinite loop against a relay that already refused the message.
//! So a redrive writes a fresh `ops.job` and leaves the count alone; the worker's own
//! ceiling then still applies to the new attempt.
//!
//! A redrive of a `delivered` notification is refused: the message went, and a second copy is
//! what the idempotency key on this endpoint exists to prevent.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::audit::{self, event};
use crate::authority::SCOPE_ADMINS_MANAGE;
use crate::http::{body_problem, principal_from, require_scope, AppState};
use crate::idempotency;
use crate::problem::{Problem, ProblemType};

/// Reading the ledger is audit-grade access (`platform_admin`, `auditor`).
const SCOPE_AUDIT: &str = "audit.read";

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/admin/notifications", get(list_notifications))
        .route(
            "/v1/admin/notifications/{notification_id}",
            get(read_notification),
        )
        .route(
            "/v1/admin/notifications/{notification_id}/redrive",
            post(redrive),
        )
        .route(
            "/v1/admin/email-suppressions",
            get(list_suppressions).post(suppress_address),
        )
        .route(
            "/v1/admin/email-suppressions/{email}",
            axum::routing::delete(release_suppression),
        )
}

// ── shapes ────────────────────────────────────────────────────────────────────

/// One row of the ledger, as the list shows it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRow {
    /// The notification.
    pub id: Uuid,
    /// The account it concerns, when it concerns one.
    pub account_id: Option<Uuid>,
    /// The allowlisted template id.
    pub template: String,
    /// `email` or `in_app`.
    pub channel: String,
    /// `queued`, `sending`, `delivered`, `failed`, `dead` or `suppressed`.
    pub status: String,
    /// Attempts made so far. Bounded at eight, then `dead`.
    pub attempts: i32,
    /// When it was queued.
    pub created_at: DateTime<Utc>,
    /// When it was delivered.
    pub sent_at: Option<DateTime<Utc>>,
}

/// A delivery attempt, as the detail view shows it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryAttempt {
    /// 1-based.
    pub attempt: i32,
    /// `accepted`, `transient_failure` or `permanent_failure`.
    pub outcome: String,
    /// What the relay said.
    pub provider_response: Option<String>,
    /// When.
    pub attempted_at: DateTime<Utc>,
}

/// One notification with everything recorded about its delivery.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDetail {
    /// The row.
    #[serde(flatten)]
    pub row: NotificationRow,
    /// The SMTP message id, used to correlate bounces.
    pub provider_id: Option<String>,
    /// Why the last attempt failed.
    pub failure_reason: Option<String>,
    /// The recipient, from the payload. Present because "which address did this go to" is
    /// the first question a delivery complaint asks, and an address-change confirmation
    /// goes to an address the account no longer holds.
    pub to: Option<String>,
    /// Every attempt, oldest first.
    pub delivery_attempts: Vec<DeliveryAttempt>,
}

/// One suppressed address.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuppressionRow {
    /// The address.
    pub email: String,
    /// `hard_bounce`, `complaint` or `manual`.
    pub reason: String,
    /// When it was suppressed.
    pub created_at: DateTime<Utc>,
    /// When it was released, if it was.
    pub released_at: Option<DateTime<Utc>>,
}

/// What the console sends to suppress an address.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SuppressionCreate {
    email: String,
    reason: String,
}

/// The filters the list accepts.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    status: Option<String>,
    template: Option<String>,
    account_id: Option<Uuid>,
    cursor: Option<String>,
    limit: Option<i64>,
}

// ── the ledger ────────────────────────────────────────────────────────────────

/// `GET /v1/admin/notifications`
async fn list_notifications(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_AUDIT).await?;

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    // The cursor is `created_at|id`, so two rows written in the same millisecond page
    // deterministically. A plain offset would repeat or skip rows as the worker updates
    // them, and the ledger is exactly the table that changes under a paging reader.
    let (after_time, after_id) = query
        .cursor
        .as_deref()
        .and_then(|cursor| cursor.split_once('|'))
        .and_then(|(time, id)| {
            let time = DateTime::parse_from_rfc3339(time).ok()?.with_timezone(&Utc);
            Some((time, Uuid::parse_str(id).ok()?))
        })
        .map_or((None, None), |(time, id)| (Some(time), Some(id)));

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            Option<Uuid>,
            String,
            String,
            String,
            i32,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
        ),
    >(
        "SELECT id, account_id, template, channel, status, attempts, created_at, sent_at
           FROM notification
          WHERE ($1::text IS NULL OR status = $1)
            AND ($2::text IS NULL OR template = $2)
            AND ($3::uuid IS NULL OR account_id = $3)
            AND ($4::timestamptz IS NULL OR (created_at, id) < ($4, $5))
          ORDER BY created_at DESC, id DESC
          LIMIT $6",
    )
    .bind(query.status.as_deref().filter(|s| !s.is_empty()))
    .bind(query.template.as_deref().filter(|s| !s.is_empty()))
    .bind(query.account_id)
    .bind(after_time)
    .bind(after_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<NotificationRow> = rows
        .into_iter()
        .map(
            |(id, account_id, template, channel, status, attempts, created_at, sent_at)| {
                NotificationRow {
                    id,
                    account_id,
                    template,
                    channel,
                    status,
                    attempts,
                    created_at,
                    sent_at,
                }
            },
        )
        .collect();

    let next_cursor = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        items
            .last()
            .map(|row| format!("{}|{}", row.created_at.to_rfc3339(), row.id))
    } else {
        None
    };

    Ok(Json(json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `GET /v1/admin/notifications/{notificationId}`
async fn read_notification(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Path(notification_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_AUDIT).await?;

    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            Option<Uuid>,
            String,
            String,
            String,
            i32,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<String>,
            Option<String>,
            serde_json::Value,
        ),
    >(
        "SELECT id, account_id, template, channel, status, attempts, created_at, sent_at,
                provider_id, failure_reason, payload
           FROM notification WHERE id = $1",
    )
    .bind(notification_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No notification with that id."))?;

    let attempts = sqlx::query_as::<_, (i32, String, Option<String>, DateTime<Utc>)>(
        "SELECT attempt, outcome, provider_response, attempted_at
           FROM notification_delivery_attempt
          WHERE notification_id = $1
          ORDER BY attempt",
    )
    .bind(notification_id)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let detail = NotificationDetail {
        row: NotificationRow {
            id: row.0,
            account_id: row.1,
            template: row.2,
            channel: row.3,
            status: row.4,
            attempts: row.5,
            created_at: row.6,
            sent_at: row.7,
        },
        provider_id: row.8,
        failure_reason: row.9,
        to: row
            .10
            .get("to")
            .and_then(|to| to.as_str())
            .map(str::to_string),
        delivery_attempts: attempts
            .into_iter()
            .map(
                |(attempt, outcome, provider_response, attempted_at)| DeliveryAttempt {
                    attempt,
                    outcome,
                    provider_response,
                    attempted_at,
                },
            )
            .collect(),
    };

    Ok(Json(detail).into_response())
}

/// `POST /v1/admin/notifications/{notificationId}/redrive`
///
/// Writes a fresh `notification.send` job for a notification that is failed or dead, and
/// **leaves `attempts` alone** — the count is the ceiling, and resetting it turns redrive
/// into an unbounded retry against a relay that has already refused the message.
async fn redrive(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Path(notification_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_AUDIT).await?;

    // The contract makes the key required here and says why: a double-click that sends a
    // second copy of a delivery email is a support ticket. The scope is the **operation**, not
    // the resource — so the same key aimed at a different notification is a `422` rather than
    // two redrives. That is what a key means: "this is the same request", and a caller that
    // reuses one for a different notification has made a mistake worth surfacing.
    let scope = "notifications.redrive";
    let key = idempotency::key_from(&headers)?;
    let hash = idempotency::hash(&format!(
        "{scope}\n{notification_id}\n{}",
        principal.account_id
    ));
    let stored = idempotency::begin(&state.pool, scope, &key, &hash).await?;
    if let Some(replay) = stored {
        return Ok(replay.into_response());
    }

    let row = sqlx::query_as::<_, (String, i32, Option<Uuid>)>(
        "SELECT status, attempts, account_id FROM notification WHERE id = $1",
    )
    .bind(notification_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No notification with that id."))?;

    match row.0.as_str() {
        "failed" | "dead" | "suppressed" => {}
        "delivered" => {
            return Err(Problem::new(
                ProblemType::Conflict,
                "That notification was delivered. A redrive would send it again, and the \
                 recipient already has it.",
            ))
        }
        other => {
            return Err(Problem::new(
                ProblemType::Conflict,
                format!(
                    "That notification is {other}: it is still in the queue or being sent, so \
                     there is nothing to redrive."
                ),
            ))
        }
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    // The status returns to `queued` (or `suppressed` stays as the record) and the
    // attempts column is untouched — deliberately, see the module comment.
    sqlx::query(
        "UPDATE notification SET status = 'queued', updated_at = now()
          WHERE id = $1 AND status <> 'delivered'",
    )
    .bind(notification_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    sqlx::query("INSERT INTO ops.job (id, kind, payload) VALUES ($1, 'notification.send', $2)")
        .bind(Uuid::new_v4())
        .bind(json!({ "notificationId": notification_id }))
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;

    // Recorded against the account the notification concerns, when it concerns one: "why
    // did this person get a second copy" is a question answered by their audit trail, and an
    // accountless notification keeps only the actor in the payload.
    audit::record(
        &state.pool,
        row.2,
        event::NOTIFICATION_REDRIVEN,
        json!({
            "actorId": principal.account_id,
            "notificationId": notification_id,
            "previousStatus": row.0,
            "attempts": row.1,
            "accountId": row.2,
        }),
    )
    .await;

    let body = json!({ "accepted": true });
    idempotency::record(&state.pool, scope, &key, &hash, 202, &body).await?;
    Ok((StatusCode::ACCEPTED, Json(body)).into_response())
}

// ── suppressions ──────────────────────────────────────────────────────────────

/// `GET /v1/admin/email-suppressions`
async fn list_suppressions(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_AUDIT).await?;

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let after = query
        .cursor
        .as_deref()
        .and_then(|cursor| cursor.parse::<DateTime<Utc>>().ok());

    let rows = sqlx::query_as::<_, (String, String, DateTime<Utc>, Option<DateTime<Utc>>)>(
        "SELECT email::text, reason, created_at, released_at
           FROM email_suppression
          WHERE ($1::timestamptz IS NULL OR created_at < $1)
          ORDER BY created_at DESC, email
          LIMIT $2",
    )
    .bind(after)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<SuppressionRow> = rows
        .into_iter()
        .map(|(email, reason, created_at, released_at)| SuppressionRow {
            email,
            reason,
            created_at,
            released_at,
        })
        .collect();

    let next_cursor = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        items.last().map(|row| row.created_at.to_rfc3339())
    } else {
        None
    };

    Ok(Json(json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `POST /v1/admin/email-suppressions`
///
/// Idempotent on the address, which is the primary key: adding one twice leaves one row. A
/// **released** address that is suppressed again is re-suppressed rather than refused, and
/// the release is cleared — otherwise the second suppression would silently do nothing while
/// the operator believed the address was blocked.
async fn suppress_address(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    body: Result<Json<SuppressionCreate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_ADMINS_MANAGE).await?;
    let Json(body) = body.map_err(body_problem)?;

    let email = body.email.trim().to_lowercase();
    if !email.contains('@') || email.len() < 3 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "That is not an email address.",
        ));
    }
    if body.reason != "manual" && body.reason != "complaint" {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "reason must be `manual` or `complaint`; `hard_bounce` comes from the relay.",
        ));
    }

    let row = sqlx::query_as::<_, (String, String, DateTime<Utc>, Option<DateTime<Utc>>)>(
        "INSERT INTO email_suppression (email, reason, released_at)
         VALUES ($1, $2, NULL)
         ON CONFLICT (email) DO UPDATE
             SET reason = EXCLUDED.reason, released_at = NULL, updated_at = now()
         RETURNING email::text, reason, created_at, released_at",
    )
    .bind(&email)
    .bind(&body.reason)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    audit::record(
        &state.pool,
        None,
        event::EMAIL_SUPPRESSED,
        json!({
            "actorId": principal.account_id,
            "email": row.0,
            "reason": row.1,
        }),
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(SuppressionRow {
            email: row.0,
            reason: row.1,
            created_at: row.2,
            released_at: row.3,
        }),
    )
        .into_response())
}

/// `DELETE /v1/admin/email-suppressions/{email}`
///
/// Marks the suppression released rather than deleting the row: the history of why an
/// account missed mail is exactly what an operator is trying to reconstruct.
async fn release_suppression(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Path(email): Path<String>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_ADMINS_MANAGE).await?;

    let email = email.trim().to_lowercase();
    // Percent-encoded addresses arrive as `a%40b` through some proxies; `Path<String>` is
    // already decoded by axum, so only the `+`-for-space legacy of a form body would remain,
    // and an address never contains a space.
    let updated = sqlx::query(
        "UPDATE email_suppression SET released_at = now(), updated_at = now()
          WHERE email = $1 AND released_at IS NULL",
    )
    .bind(&email)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    if updated.rows_affected() == 0 {
        return Err(Problem::new(
            ProblemType::NotFound,
            "No active suppression for that address.",
        ));
    }

    audit::record(
        &state.pool,
        None,
        event::EMAIL_SUPPRESSION_RELEASED,
        json!({ "actorId": principal.account_id, "email": email }),
    )
    .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// A database failure, logged and rendered as the service's own problem.
fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "the notification administration read failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}
