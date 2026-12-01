//! The event feed: the read side of the outbox, for a peer service.
//!
//! ## Why this is a pull and not a push
//!
//! ADR-0004 removed the broker. The durable log is `ops.outbox_event`, written in the same
//! transaction as the domain change, and the relay sets `published_at` in seq order under a
//! partition lease. A consumer therefore *pulls*: `GET /internal/events?after=<seq>` returns
//! published rows past the cursor, and `POST /internal/events/ack` records how far it has
//! applied so the producer can trim without trimming past it.
//!
//! ## Why it needs a service token
//!
//! The contract declared `security: []` here, and that was wrong: an event payload is not
//! metadata. `core.notification.requested.v1` carries the **verification link including its
//! token**, so an unauthenticated feed would hand anyone who can reach the port the ability to
//! confirm any account. The route now requires the same sixty-second service token every other
//! `/internal` call uses (ADR-0013), and the contract says so.
//!
//! ## What a consumer gets
//!
//! Only `published_at IS NOT NULL` rows, in seq order: the relay's high-water mark is what
//! stops a consumer reading past an event whose transaction committed late. `nextSeq` advances
//! even when the batch is empty, so a consumer filtering by type does not re-read the same
//! window forever.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use super::authority::service_caller;
use super::{body_problem, AppState};
use crate::problem::{Problem, ProblemType};

/// The most events one pull may return.
///
/// The contract's `EventLimit` allows up to 500; a consumer that wants more pages.
const MAX_LIMIT: i64 = 500;
/// The default when the caller does not say.
const DEFAULT_LIMIT: i64 = 100;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/internal/events", get(events))
        .route("/internal/events/ack", post(ack))
}

#[derive(Debug, Deserialize)]
struct FeedQuery {
    /// The last seq the caller applied. Absent means "from the beginning".
    #[serde(default)]
    after: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    /// `?types=a,b` — comma-separated, as the contract's `EventTypes` declares it. Absent
    /// means every type.
    #[serde(default)]
    types: Option<String>,
}

/// `GET /internal/events`
async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FeedQuery>,
) -> Result<Response, Problem> {
    let _caller = service_caller(&state, &headers)?;

    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let types: Vec<String> = query
        .types
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect();
    let feed = myota_ops::Store::new(state.pool.clone())
        .read_events(query.after.unwrap_or(0), limit, &types)
        .await
        .map_err(|error| {
            tracing::error!(%error, "reading the event feed");
            Problem::new(
                ProblemType::Internal,
                "The service could not read its event log.",
            )
        })?;

    Ok(Json(feed.to_json()).into_response())
}

#[derive(Debug, Deserialize)]
struct AckBody {
    consumer: String,
    source: String,
    seq: i64,
}

/// `POST /internal/events/ack`
///
/// Monotonic: an ack below the recorded position is ignored, so a restarted consumer cannot
/// move the trim floor backwards and un-protect events another consumer still needs.
async fn ack(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<AckBody>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let _caller = service_caller(&state, &headers)?;
    let Json(body) = body.map_err(body_problem)?;

    for (label, value) in [("consumer", &body.consumer), ("source", &body.source)] {
        if value.trim().is_empty() || value.len() > 64 {
            return Err(Problem::new(
                ProblemType::ValidationFailed,
                format!("{label} must be between 1 and 64 characters."),
            ));
        }
    }

    myota_ops::Store::new(state.pool.clone())
        .ack_events(body.consumer.trim(), body.source.trim(), body.seq)
        .await
        .map_err(|error| {
            tracing::error!(%error, "recording a consumer position");
            Problem::new(
                ProblemType::Internal,
                "The service could not record the position.",
            )
        })?;

    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}
