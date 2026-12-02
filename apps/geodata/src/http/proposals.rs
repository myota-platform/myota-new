//! The proposal routes: a participant's own, and the review queue.
//!
//! Two audiences over one table, and the only place a participant can write. The audience is
//! asserted here as well as at the gateway: `/v1/proposals` is a participant route and
//! `/v1/admin/proposals` is an administrator's, and a service must not rely on a proxy for its
//! own authorisation (the same rule `Guard::require_admin` states).
//!
//! ## Why a participant is not asked for a scope
//!
//! Proposing is what being a participant means; there is no scope for it and there should not
//! be. What is restricted is the *decision*: `geodata.review`, asked of `core`, which is the
//! one place authority is decided (ADR-0024). A participant who could decide their own
//! proposal would make the queue theatre.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::{Principal, AUDIENCE_PARTICIPANT};
use crate::http::{
    body_problem, optional_body, page_limit, require, AppState, PageQuery, SCOPE_REVIEW,
};
use crate::problem::{Problem, ProblemType};
use crate::proposals::{self, Decision, ProposalCreate};

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/proposals", get(list_mine).post(submit))
        .route("/v1/proposals/{proposal_id}", get(read_mine))
        .route("/v1/proposals/{proposal_id}/withdraw", post(withdraw))
        .route("/v1/admin/proposals", get(list_queue))
        .route("/v1/admin/proposals/{proposal_id}/approve", post(approve))
        .route("/v1/admin/proposals/{proposal_id}/reject", post(reject))
}

/// The queue's filters.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueQuery {
    cursor: Option<String>,
    limit: Option<i64>,
    status: Option<String>,
    programme_id: Option<Uuid>,
}

fn page(query: &PageQuery) -> i64 {
    page_limit(query)
}

/// `GET /v1/proposals`
async fn list_mine(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    let caller = participant(&state, &headers).await?;
    let limit = page(&query);
    // One row more than asked for is the pagination signal.
    let rows = proposals::list_for_participant(
        &state.pool,
        caller.account_id,
        query.status.as_deref().filter(|status| !status.is_empty()),
        cursor(&query),
        limit + 1,
    )
    .await?;

    Ok(page_response(rows, limit))
}

/// `POST /v1/proposals`
async fn submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<ProposalCreate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let caller = participant(&state, &headers).await?;
    let Json(body) = body.map_err(body_problem)?;
    let detail = proposals::submit(
        &state.pool,
        &state.catalogue,
        &state.programmes,
        caller.account_id,
        body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(for_participant(detail))).into_response())
}

/// `GET /v1/proposals/{proposalId}`
async fn read_mine(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proposal_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let caller = participant(&state, &headers).await?;
    let detail = proposals::read_detail(&state.pool, proposal_id)
        .await?
        .filter(|detail| detail.proposal.submitted_by == Some(caller.account_id))
        // 404 for somebody else's, not 403: whether a proposal exists is a fact about another
        // participant, and this endpoint is not a way to learn it.
        .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such proposal."))?;
    Ok(Json(for_participant(detail)).into_response())
}

/// `POST /v1/proposals/{proposalId}/withdraw`
async fn withdraw(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proposal_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let caller = participant(&state, &headers).await?;
    let proposal = proposals::withdraw(&state.pool, caller.account_id, proposal_id).await?;
    record(
        &state.pool,
        caller.account_id,
        "proposal.withdrawn",
        serde_json::json!({ "proposalId": proposal_id, "kind": proposal.kind }),
    )
    .await;
    Ok(Json(proposal).into_response())
}

/// `GET /v1/admin/proposals`
async fn list_queue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<QueueQuery>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_REVIEW, None).await?;
    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    // The contract's default is `open`: a queue that opened on *every* status would show pages
    // of history and hide the work.
    let status = query.status.as_deref().unwrap_or("open");
    let after = query.cursor.as_deref().and_then(|cursor| {
        let (at, id) = cursor.rsplit_once(':')?;
        Some((
            DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc),
            Uuid::parse_str(id).ok()?,
        ))
    });

    let rows = proposals::list_queue(
        &state.pool,
        (!status.is_empty()).then_some(status),
        query.programme_id,
        after,
        limit + 1,
    )
    .await?;

    Ok(page_response(rows, limit))
}

/// `POST /v1/admin/proposals/{proposalId}/approve`
async fn approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proposal_id): Path<Uuid>,
    body: axum::body::Bytes,
) -> Result<Response, Problem> {
    let reviewer = require(
        &state,
        &headers,
        SCOPE_REVIEW,
        programme_of(&state, proposal_id).await,
    )
    .await?;
    let decision: Decision = optional_body(body)?;

    let proposal = proposals::approve(
        &state.pool,
        &state.programmes,
        proposal_id,
        reviewer.account_id,
        decision.note.as_deref(),
    )
    .await?;

    record(
        &state.pool,
        reviewer.account_id,
        "proposal.approved",
        proposals::decision_payload(&proposal, reviewer.account_id),
    )
    .await;

    Ok(Json(proposal).into_response())
}

/// `POST /v1/admin/proposals/{proposalId}/reject`
async fn reject(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(proposal_id): Path<Uuid>,
    body: axum::body::Bytes,
) -> Result<Response, Problem> {
    let reviewer = require(
        &state,
        &headers,
        SCOPE_REVIEW,
        programme_of(&state, proposal_id).await,
    )
    .await?;
    let decision: Decision = optional_body(body)?;
    let proposal = proposals::reject(
        &state.pool,
        proposal_id,
        reviewer.account_id,
        decision.note.as_deref(),
    )
    .await?;

    record(
        &state.pool,
        reviewer.account_id,
        "proposal.rejected",
        proposals::decision_payload(&proposal, reviewer.account_id),
    )
    .await;

    Ok(Json(proposal).into_response())
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// Resolves the caller and requires a **participant** session.
async fn participant(state: &AppState, headers: &HeaderMap) -> Result<Principal, Problem> {
    let principal = state.guard.principal(headers).await?;
    if principal.audience != AUDIENCE_PARTICIPANT {
        return Err(Problem::new(
            ProblemType::Forbidden,
            "This route is the participant's. An administrator reviews at \
             /v1/admin/proposals.",
        ));
    }
    Ok(principal)
}

/// The participant's view of a proposal.
///
/// `submittedBy` is the administrator's field: the contract says so, and on these routes the
/// submitter is always the caller, so echoing it back is noise at best and a reminder of
/// somebody's account id at worst.
fn for_participant(mut detail: proposals::ProposalDetail) -> proposals::ProposalDetail {
    detail.proposal.submitted_by = None;
    detail
}

/// The proposal's programme, so the scope is asked per programme: a reviewer narrowed to one
/// programme must not decide another's.
async fn programme_of(state: &AppState, proposal_id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar::<_, Option<Uuid>>("SELECT programme_id FROM proposal WHERE id = $1")
        .bind(proposal_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .flatten()
}

fn cursor(query: &PageQuery) -> Option<(DateTime<Utc>, Uuid)> {
    let cursor = query.cursor.as_deref()?;
    let (at, id) = cursor.rsplit_once(':')?;
    Some((
        DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc),
        Uuid::parse_str(id).ok()?,
    ))
}

/// Renders one page, truncating the extra row and naming the cursor.
fn page_response(rows: Vec<proposals::Proposal>, limit: i64) -> Response {
    let mut items = rows;
    let next_cursor = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        items
            .last()
            .map(|row| format!("{}:{}", row.created_at.to_rfc3339(), row.id))
    } else {
        None
    };
    Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response()
}

/// Writes one `geodata_audit_event`.
///
/// Not in the decision's transaction, and that is the same trade `core`'s audit makes: the
/// decision has already committed by the time this runs, and failing the request over the
/// audit row would turn a logging problem into a lost decision. The error is logged with the
/// action and the proposal, which is a signal an operator can act on.
async fn record(pool: &sqlx::PgPool, actor: Uuid, action: &str, after: serde_json::Value) {
    let result = sqlx::query(
        "INSERT INTO geodata_audit_event (id, entity_id, actor_id, action, after)
         VALUES ($1, NULL, $2, $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(&after)
    .execute(pool)
    .await;
    if let Err(error) = result {
        tracing::error!(%error, action, %actor, "could not write the geodata audit event");
    }
}
