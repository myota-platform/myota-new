//! The administrator's own open sessions, and the one revocation that is not an
//! administrative act.
//!
//! Participants could list and revoke their own sessions since P5; administrators could not,
//! which is the asymmetry the wrong way round: the accounts worth stealing are the ones that
//! can grant roles.
//!
//! ## Why these two routes exist beside `/v1/admin/identity/admins/{id}/sessions`
//!
//! They answer different questions. `…/admins/{id}/sessions` is an administrator looking at
//! **somebody else's** sessions, behind `identity.admins.manage`. These are the caller's own,
//! which need no administrative scope at all — requiring one would mean an auditor could not
//! end a session they no longer recognise on their own account.
//!
//! ## The audience check is not the gateway's alone
//!
//! `/v1/admin/**` is admin-audience at the gateway, and the gateway is a different process.
//! This handler loads the session row and refuses a participant session itself, so the rule
//! holds when the route is reached directly — a test, a port-forward, a future gateway that
//! routes a prefix differently.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::audit::{self, event};
use crate::http::{principal_from, AppState};
use crate::problem::{Problem, ProblemType};
use crate::session;

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/admin/auth/sessions", get(list_sessions))
        .route(
            "/v1/admin/auth/sessions/{session_id}",
            delete(revoke_session),
        )
}

/// One open session, as the console lists it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminSession {
    /// The session.
    pub id: Uuid,
    /// Always `admin` here.
    pub audience: String,
    /// The browser's own string, when it sent one.
    pub user_agent: Option<String>,
    /// The peer address the session was opened from.
    pub remote_addr: Option<String>,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// When it was last used.
    pub last_seen_at: DateTime<Utc>,
    /// Its idle deadline.
    pub expires_at: DateTime<Utc>,
    /// Whether this is the session making the request — the console does not offer to
    /// revoke this one without a warning, because doing so signs the operator out.
    pub current: bool,
}

/// Paging.
#[derive(Debug, Deserialize)]
struct PageQuery {
    cursor: Option<String>,
    limit: Option<i64>,
}

/// `GET /v1/admin/auth/sessions`
async fn list_sessions(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_admin_session(&state.pool, principal.session_id).await?;

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let after = query
        .cursor
        .as_deref()
        .and_then(|cursor| DateTime::parse_from_rfc3339(cursor).ok())
        .map(|time| time.with_timezone(&Utc));

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            Option<String>,
            Option<String>,
            DateTime<Utc>,
            DateTime<Utc>,
            DateTime<Utc>,
        ),
    >(
        "SELECT id, audience, user_agent, host(remote_addr), created_at, last_seen_at, expires_at
           FROM auth_session
          WHERE account_id = $1
            AND audience = 'admin'
            AND revoked_at IS NULL
            AND expires_at > now()
            AND absolute_expires_at > now()
            AND ($2::timestamptz IS NULL OR last_seen_at < $2)
          ORDER BY last_seen_at DESC
          LIMIT $3",
    )
    .bind(principal.account_id)
    .bind(after)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<AdminSession> = rows
        .into_iter()
        .map(
            |(id, audience, user_agent, remote_addr, created_at, last_seen_at, expires_at)| {
                AdminSession {
                    id,
                    audience,
                    user_agent,
                    remote_addr,
                    created_at,
                    last_seen_at,
                    expires_at,
                    current: id == principal.session_id,
                }
            },
        )
        .collect();

    let next_cursor = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        items.last().map(|row| row.last_seen_at.to_rfc3339())
    } else {
        None
    };

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `DELETE /v1/admin/auth/sessions/{sessionId}`
///
/// The session's owner ending their own session. Revoking somebody else's is
/// `DELETE /v1/admin/identity/admins/{accountId}/sessions/{sessionId}`, behind
/// `identity.admins.manage` — one endpoint for each act, because they have different
/// audiences and different audit trails.
async fn revoke_session(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_admin_session(&state.pool, principal.session_id).await?;

    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth_session
                         WHERE id = $1 AND account_id = $2 AND audience = 'admin'
                           AND revoked_at IS NULL)",
    )
    .bind(session_id)
    .bind(principal.account_id)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;
    if !owned {
        // 404, not 403: another account's session is not something this caller may learn
        // exists.
        return Err(Problem::new(ProblemType::NotFound, "No such session."));
    }

    session::revoke(&state.pool, session_id)
        .await
        .map_err(internal)?;
    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::SESSION_REVOKED,
        serde_json::json!({
            "actorId": principal.account_id,
            "sessionId": session_id,
            "self": session_id == principal.session_id,
        }),
    )
    .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Refuses a request whose session is not an administrator's.
///
/// A token names its session, and the session row names its audience, so this is one indexed
/// read rather than a claim to be trusted from the token.
async fn require_admin_session(pool: &PgPool, session_id: Uuid) -> Result<(), Problem> {
    let audience: Option<String> =
        sqlx::query_scalar("SELECT audience FROM auth_session WHERE id = $1")
            .bind(session_id)
            .fetch_optional(pool)
            .await
            .map_err(internal)?;

    match audience.as_deref() {
        Some("admin") => Ok(()),
        Some(_) => Err(Problem::new(
            ProblemType::WrongAudience,
            "That is a participant session. Sign in to the console to manage administrator \
             sessions.",
        )),
        None => Err(Problem::new(
            ProblemType::Unauthorized,
            "The session this credential belongs to no longer exists.",
        )),
    }
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "the administrator session read failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}
