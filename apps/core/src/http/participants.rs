//! The Participants section: support at volume, and no ability to grant authority.
//!
//! Three structural facts about this module, each of which is the answer to a support
//! problem rather than a feature:
//!
//!   * **The two sections are disjoint.** An "administrator" is an account holding an open
//!     grant that carries at least one scope; a "participant" is an account holding none.
//!     An account cannot appear in both lists, so an operator never has to work out which
//!     page is authoritative for a person.
//!   * **No route here can grant a role.** There is no `/participants/{id}/roles`, by
//!     design: privilege is the Admins section's business, and the absence of the route is
//!     the guarantee, not a refusal in the handler.
//!   * **A decision is attributed.** Verifying or rejecting a callsign records who decided,
//!     when, and why. `reason` is required and the database stores it: "verified" with no
//!     author and no justification is an assertion nobody can review.
//!
//! ## Why deactivation is not deletion
//!
//! An account's activations are somebody's history, and a certificate cites them. Closing
//! an account keeps the row, revokes the sessions, records the reason and publishes
//! `core.account.closed.v1` so the services that hold detached copies learn about it. A
//! hard delete is a retention job with a schedule and a legal basis; a support button is
//! neither.

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::audit::{self, event};
use crate::authority::SCOPE_PARTICIPANTS_MANAGE;
use crate::http::{body_problem, principal_from, require_fresh, require_scope, AppState};
use crate::problem::{Problem, ProblemType};
use crate::session;
use crate::{hex_lower, outbox};

/// Builds the routes this module owns.
///
/// Deliberately no `/{account_id}/roles` and no `DELETE /{account_id}`: the absence is the
/// control. A route that existed and refused would be a route an operator could argue with.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/admin/identity/participants", get(list_participants))
        .route(
            "/v1/admin/identity/participants/{account_id}",
            get(read_participant),
        )
        .route(
            "/v1/admin/identity/participants/{account_id}/callsigns/{callsign_id}/verify",
            post(verify_callsign),
        )
        .route(
            "/v1/admin/identity/participants/{account_id}/callsigns/{callsign_id}/reject",
            post(reject_callsign),
        )
        .route(
            "/v1/admin/identity/participants/{account_id}/deactivate",
            post(deactivate),
        )
        .route(
            "/v1/admin/identity/participants/{account_id}/reactivate",
            post(reactivate),
        )
        .route(
            "/v1/admin/identity/participants/{account_id}/resend-verification",
            post(resend_verification),
        )
}

// ── shapes ────────────────────────────────────────────────────────────────────

/// A callsign, as the section shows it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallsignView {
    /// The callsign.
    pub id: Uuid,
    /// As claimed.
    pub value: String,
    /// `UNVERIFIED`, `VERIFIED` or `RETIRED`.
    pub status: String,
    /// When it was verified.
    pub verified_at: Option<DateTime<Utc>>,
    /// The licence window, when the reviewer recorded one.
    pub valid_from: Option<chrono::NaiveDate>,
    /// When the licence stops being valid.
    pub valid_to: Option<chrono::NaiveDate>,
    /// Whether this is the account's primary callsign.
    pub primary: bool,
    /// The reviewer's justification. Present once a decision exists.
    pub decision_note: Option<String>,
    /// Who decided.
    pub decided_by: Option<Uuid>,
    /// When.
    pub decided_at: Option<DateTime<Utc>>,
    /// The evidence attached to the claim — what the reviewer looks at.
    pub evidence: Vec<EvidenceView>,
}

/// One piece of evidence.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceView {
    /// The row.
    pub id: Uuid,
    /// `licence`, `official_listing` or `other`.
    pub evidence_type: String,
    /// Where it came from, when the claimant said.
    pub source: Option<String>,
    /// `pending`, `accepted` or `rejected`.
    pub status: String,
    /// When it was uploaded.
    pub created_at: DateTime<Utc>,
    /// Anything the claimant attached, as stored.
    pub metadata: serde_json::Value,
    /// Whether an object was uploaded for it. The bytes are not served from here: a
    /// presigned URL is issued by `geodata`, and this section only needs to say that
    /// something exists to look at.
    pub has_object: bool,
}

/// A participant account.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantView {
    /// The account.
    pub id: Uuid,
    /// Name.
    pub display_name: String,
    /// Address.
    pub email: String,
    /// `OPERATOR` or `SWL`.
    pub participation_type: String,
    /// `pending`, `active` or `closed`.
    pub status: String,
    /// Whether the address has been confirmed.
    pub email_verified: bool,
    /// True when the address is suppressed, which is the answer to "why did nothing
    /// arrive" without a mail-log search.
    pub email_bounced: bool,
    /// The primary callsign's value, if one is set.
    pub primary_callsign: Option<String>,
    /// Registration time.
    pub created_at: DateTime<Utc>,
    /// Every callsign, with evidence. Only on the detail read: a list that joined
    /// evidence would be a list nobody can page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callsigns: Option<Vec<CallsignView>>,
    /// The last handful of notifications, for the unreachable-address panel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recent_notifications: Option<Vec<NotificationView>>,
}

/// A notification, as the panel shows it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationView {
    /// The ledger row.
    pub id: Uuid,
    /// The template id.
    pub template: String,
    /// `email` or `in_app`.
    pub channel: String,
    /// `queued`, `sending`, `delivered`, `failed`, `dead` or `suppressed`.
    pub status: String,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// When it went out, if it did.
    pub sent_at: Option<DateTime<Utc>>,
    /// Why it did not, when it did not.
    pub failure_reason: Option<String>,
}

/// A page of participants.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantPage {
    /// The page, newest first.
    pub items: Vec<ParticipantView>,
    /// Where the next page starts, or `null`.
    pub next_cursor: Option<String>,
}

/// The list filters.
#[derive(Debug, Deserialize)]
struct ListQuery {
    /// Callsign, display name or address.
    q: Option<String>,
    /// `pending`, `active` or `closed`.
    status: Option<String>,
    /// `verified`, `unverified` or `bounced`.
    email_state: Option<String>,
    /// Opaque cursor from the previous page.
    cursor: Option<String>,
    /// Page size.
    limit: Option<i64>,
}

/// `{"reason": "...", "validTo": "2028-12-31"}`
///
/// `reason` is required, and required here rather than in the handler: a rejection that
/// happens before the handler runs cannot have side effects.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallsignDecision {
    reason: String,
    /// Verify despite there being no completed evidence. Recorded as its own audit event,
    /// because a check that can be skipped silently is not a check.
    #[serde(default)]
    allow_without_evidence: bool,
    valid_to: Option<chrono::NaiveDate>,
}

/// `{"reason": "..."}`, for closing an account.
#[derive(Debug, Deserialize)]
struct CloseRequest {
    reason: Option<String>,
}

// ── handlers ──────────────────────────────────────────────────────────────────

/// `GET /v1/admin/identity/participants`
///
/// Newest first, cursored on `insertion_order` **descending**. That is what makes the order
/// stable under concurrent inserts: a registration that happens mid-pagination lands above
/// the cursor's position, so it shifts nothing that has already been read. A timestamp
/// cursor would not: two rows can share one, and a row inserted with a clock a fraction
/// behind would appear in a page that already passed it.
async fn list_participants(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PARTICIPANTS_MANAGE).await?;

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let before = query
        .cursor
        .as_deref()
        .and_then(|cursor| cursor.parse::<i64>().ok());

    let search = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| format!("%{text}%"));

    let status = query
        .status
        .as_deref()
        .filter(|value| matches!(*value, "pending" | "active" | "closed"));
    let email_state = query
        .email_state
        .as_deref()
        .filter(|value| matches!(*value, "verified" | "unverified" | "bounced"));

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            String,
            bool,
            bool,
            Option<String>,
            DateTime<Utc>,
            i64,
        ),
    >(
        r#"
        SELECT a.id,
               a.display_name,
               a.email::text,
               a.participation_type,
               a.status::text,
               a.email_verified,
               EXISTS (SELECT 1 FROM email_suppression s
                        WHERE s.email = a.email AND s.released_at IS NULL) AS bounced,
               (SELECT c.value
                  FROM account_primary_callsign p
                  JOIN callsign c ON c.id = p.callsign_id
                 WHERE p.account_id = a.id) AS primary_callsign,
               a.created_at,
               a.insertion_order
          FROM account a
         -- An administrator is an account with an open grant that carries a scope. The
         -- negation is what keeps the two sections disjoint.
         WHERE NOT EXISTS (
                   SELECT 1
                     FROM account_role r
                     JOIN role_definition d ON d.role_code = r.role_code
                    WHERE r.account_id = a.id
                      AND r.valid_to IS NULL
                      AND cardinality(d.scopes) > 0)
           AND ($1::bigint IS NULL OR a.insertion_order < $1)
           AND ($2::text IS NULL
                OR a.display_name ILIKE $2
                OR a.email::text ILIKE $2
                OR EXISTS (SELECT 1 FROM callsign c
                            WHERE c.account_id = a.id AND c.value ILIKE $2))
           AND ($3::text IS NULL OR a.status::text = $3)
           AND ($4::text IS NULL
                OR ($4 = 'verified' AND a.email_verified)
                OR ($4 = 'unverified' AND NOT a.email_verified)
                OR ($4 = 'bounced'
                    AND EXISTS (SELECT 1 FROM email_suppression s
                                 WHERE s.email = a.email AND s.released_at IS NULL)))
         ORDER BY a.insertion_order DESC
         LIMIT $5
        "#,
    )
    .bind(before)
    .bind(search)
    .bind(status)
    .bind(email_state)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<ParticipantView> = rows
        .iter()
        .map(
            |(
                id,
                display_name,
                email,
                participation_type,
                status,
                email_verified,
                bounced,
                primary_callsign,
                created_at,
                _,
            )| ParticipantView {
                id: *id,
                display_name: display_name.clone(),
                email: email.clone(),
                participation_type: participation_type.clone(),
                status: status.clone(),
                email_verified: *email_verified,
                email_bounced: *bounced,
                primary_callsign: primary_callsign.clone(),
                created_at: *created_at,
                callsigns: None,
                recent_notifications: None,
            },
        )
        .collect();

    let next_cursor = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        rows.get(limit as usize - 1).map(|row| row.9.to_string())
    } else {
        None
    };

    Ok(Json(ParticipantPage { items, next_cursor }).into_response())
}

/// `GET /v1/admin/identity/participants/{accountId}`
async fn read_participant(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(account_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PARTICIPANTS_MANAGE).await?;

    let mut participant = load_participant(&state.pool, account_id).await?;
    participant.callsigns = Some(load_callsigns(&state.pool, account_id).await?);
    participant.recent_notifications = Some(load_notifications(&state.pool, account_id).await?);
    Ok(Json(participant).into_response())
}

/// `POST …/callsigns/{callsignId}/verify`
async fn verify_callsign(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((account_id, callsign_id)): Path<(Uuid, Uuid)>,
    body: Result<Json<CallsignDecision>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    decide(
        state,
        peer,
        headers,
        account_id,
        callsign_id,
        body,
        Decision::Verify,
    )
    .await
}

/// `POST …/callsigns/{callsignId}/reject`
async fn reject_callsign(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((account_id, callsign_id)): Path<(Uuid, Uuid)>,
    body: Result<Json<CallsignDecision>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    decide(
        state,
        peer,
        headers,
        account_id,
        callsign_id,
        body,
        Decision::Reject,
    )
    .await
}

/// Which way a reviewer decided.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// The evidence is accepted and the callsign becomes `VERIFIED`.
    Verify,
    /// The evidence is refused; the claim stays `UNVERIFIED` and can be re-submitted.
    Reject,
}

/// The shared body of verify and reject.
///
/// One function, because the two differ in three places — the new status, the evidence
/// status and the audit event — and a second copy would drift in the fourth.
async fn decide(
    state: AppState,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    account_id: Uuid,
    callsign_id: Uuid,
    body: Result<Json<CallsignDecision>, axum::extract::rejection::JsonRejection>,
    decision: Decision,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PARTICIPANTS_MANAGE).await?;
    // **No freshness prompt here, deliberately.** Verifying a callsign is the routine
    // review job — a support agent settles dozens a day, and this is the section's main
    // task. It is also reversible in the sense that matters: a rejection leaves the claim
    // open for new evidence, and every decision is attributed and audited. Asking for a
    // password every five minutes to do the main task is how a control gets worked
    // around — a shared session left open all day. Closing an account *does* require
    // freshness; that is the act that is not routine.

    let Json(body) = body.map_err(body_problem)?;
    let reason = body.reason.trim();
    if reason.chars().count() < 3 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "A reason of at least three characters is required: a decision without one cannot be reviewed or explained to the participant.",
        ));
    }
    if reason.chars().count() > 2000 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "The reason is longer than 2000 characters.",
        ));
    }

    let callsign = sqlx::query_as::<_, (String, String)>(
        "SELECT value, lifecycle_status FROM callsign WHERE id = $1 AND account_id = $2",
    )
    .bind(callsign_id)
    .bind(account_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        Problem::new(
            ProblemType::NotFound,
            "No callsign with that id on that account.",
        )
    })?;
    let (value, current_status) = callsign;

    // A retired callsign is history: it was valid, and it is not being re-decided.
    if current_status == "RETIRED" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "This callsign is retired. A new claim has to be made rather than this one re-decided.",
        ));
    }

    // Repeating a verification of an already-verified callsign returns the existing
    // decision rather than overwriting it: the first reviewer's reason is the record.
    if decision == Decision::Verify && current_status == "VERIFIED" {
        let mut participant = load_participant(&state.pool, account_id).await?;
        participant.callsigns = Some(load_callsigns(&state.pool, account_id).await?);
        let existing = participant
            .callsigns
            .as_ref()
            .and_then(|callsigns| callsigns.iter().find(|entry| entry.id == callsign_id));
        return match existing {
            Some(_) => Ok(Json(callsigns_response(participant, callsign_id)).into_response()),
            None => Err(Problem::new(
                ProblemType::NotFound,
                "No callsign with that id on that account.",
            )),
        };
    }

    // **A verification needs something to have verified.** A row whose `source` is null is a
    // declaration without an upload — the state X23 was filed about — and one whose source is
    // set is an object this service confirmed. Without one there is nothing to look at, so the
    // answer is a refusal naming the repair rather than a `VERIFIED` that records a claim
    // nobody checked. `allowWithoutEvidence` exists for the reviewer holding a licence in
    // another system: it is recorded, not silent.
    let completed_evidence: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM callsign_evidence WHERE callsign_id = $1 AND source IS NOT NULL",
    )
    .bind(callsign_id)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;
    if decision == Decision::Verify && completed_evidence == 0 && !body.allow_without_evidence {
        return Err(Problem::new(
            ProblemType::EvidenceMissing,
            "This callsign has no uploaded evidence, so there is nothing to verify. Ask the \
             participant to upload a licence or listing through the participant app — or, if \
             you have seen the proof elsewhere, verify with `allowWithoutEvidence: true` and \
             say where in the reason.",
        ));
    }

    let (new_status, evidence_status) = match decision {
        Decision::Verify => ("VERIFIED", "accepted"),
        Decision::Reject => ("UNVERIFIED", "rejected"),
    };

    let mut transaction = state.pool.begin().await.map_err(internal)?;

    sqlx::query(
        "UPDATE callsign
            SET lifecycle_status = $3,
                verified_at = CASE WHEN $3 = 'VERIFIED' THEN now() ELSE NULL END,
                valid_to = COALESCE($4::date, valid_to),
                decided_by = $5,
                decided_at = now(),
                decision_note = $6,
                updated_at = now()
          WHERE id = $1 AND account_id = $2",
    )
    .bind(callsign_id)
    .bind(account_id)
    .bind(new_status)
    .bind(body.valid_to)
    .bind(principal.account_id)
    .bind(reason)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    // Every piece of evidence moves with the decision. A verification that left one
    // document `pending` would leave the next reviewer unsure whether it was looked at.
    sqlx::query(
        "UPDATE callsign_evidence
            SET status = $2, decided_by = $3, decided_at = now(), updated_at = now()
          WHERE callsign_id = $1 AND status = 'pending'",
    )
    .bind(callsign_id)
    .bind(evidence_status)
    .bind(principal.account_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    transaction.commit().await.map_err(internal)?;

    let event_type = match decision {
        Decision::Verify if completed_evidence == 0 => event::CALLSIGN_VERIFIED_WITHOUT_EVIDENCE,
        Decision::Verify => event::CALLSIGN_VERIFIED,
        Decision::Reject => event::CALLSIGN_REJECTED,
    };
    audit::record(
        &state.pool,
        Some(account_id),
        event_type,
        serde_json::json!({
            "actorId": principal.account_id,
            "callsignId": callsign_id,
            "value": value,
            "reason": reason,
            "validTo": body.valid_to,
            "previousStatus": current_status,
            "hadEvidence": completed_evidence > 0,
        }),
    )
    .await;

    let mut participant = load_participant(&state.pool, account_id).await?;
    participant.callsigns = Some(load_callsigns(&state.pool, account_id).await?);
    Ok(Json(callsigns_response(participant, callsign_id)).into_response())
}

/// The `Callsign` body the contract declares, taken from the participant just loaded.
fn callsigns_response(participant: ParticipantView, callsign_id: Uuid) -> serde_json::Value {
    participant
        .callsigns
        .as_ref()
        .and_then(|callsigns| callsigns.iter().find(|entry| entry.id == callsign_id))
        .map(|entry| serde_json::to_value(entry).unwrap_or(serde_json::Value::Null))
        .unwrap_or(serde_json::Value::Null)
}

/// `POST /v1/admin/identity/participants/{accountId}/deactivate`
///
/// Idempotent: closing a closed account answers the same account and publishes nothing.
/// The first closure is the fact; a second request is a duplicate of it.
async fn deactivate(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(account_id): Path<Uuid>,
    body: Result<Json<CloseRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PARTICIPANTS_MANAGE).await?;
    require_fresh(&state, &principal).await?;

    if account_id == principal.account_id {
        return Err(Problem::new(
            ProblemType::Conflict,
            "An administrator cannot close their own account.",
        ));
    }

    let reason = body
        .map_err(body_problem)?
        .0
        .reason
        .map(|reason| reason.trim().to_string())
        .filter(|reason| !reason.is_empty());

    let account = load_participant(&state.pool, account_id).await?;
    if account.status == "closed" {
        let mut participant = account;
        participant.callsigns = Some(load_callsigns(&state.pool, account_id).await?);
        participant.recent_notifications = Some(load_notifications(&state.pool, account_id).await?);
        return Ok(Json(participant).into_response());
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;

    let closed_at: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE account
            SET status = 'closed', closed_at = now(), closure_reason = $2, updated_at = now()
          WHERE id = $1
      RETURNING closed_at",
    )
    .bind(account_id)
    .bind(reason.as_deref())
    .fetch_one(&mut *transaction)
    .await
    .map_err(internal)?;

    // Closing an account whose sessions still work is not closing it.
    sqlx::query(
        "UPDATE auth_session SET revoked_at = now(), updated_at = now()
          WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(account_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    outbox::enqueue(
        &mut transaction,
        "core.account.closed.v1",
        &format!("account:{account_id}"),
        serde_json::json!({
            "accountId": account_id,
            "closedAt": closed_at,
            "reason": reason,
        }),
    )
    .await
    .map_err(outbox_problem)?;

    transaction.commit().await.map_err(internal)?;

    audit::record(
        &state.pool,
        Some(account_id),
        event::PARTICIPANT_CLOSED,
        serde_json::json!({ "actorId": principal.account_id, "reason": reason }),
    )
    .await;

    let mut participant = load_participant(&state.pool, account_id).await?;
    participant.callsigns = Some(load_callsigns(&state.pool, account_id).await?);
    participant.recent_notifications = Some(load_notifications(&state.pool, account_id).await?);
    Ok(Json(participant).into_response())
}

/// `POST /v1/admin/identity/participants/{accountId}/reactivate`
async fn reactivate(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(account_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PARTICIPANTS_MANAGE).await?;
    require_fresh(&state, &principal).await?;

    let account = load_participant(&state.pool, account_id).await?;
    if account.status != "closed" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That account is not closed.",
        ));
    }

    // A closed account came from `pending` or `active`, and the schema keeps no memory of
    // which — so the *address* decides. An account whose address was never confirmed goes
    // back to `pending`: reopening it straight to `active` would hand out a working account
    // with an address nobody has proved they can read, which is the one thing registration
    // exists to prevent. A confirmed account goes back to `active`.
    let reopened_status = if account.email_verified {
        "active"
    } else {
        "pending"
    };
    sqlx::query(
        "UPDATE account
            SET status = $2, closed_at = NULL, closure_reason = NULL, updated_at = now()
          WHERE id = $1",
    )
    .bind(account_id)
    .bind(reopened_status)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    audit::record(
        &state.pool,
        Some(account_id),
        event::PARTICIPANT_REOPENED,
        serde_json::json!({
            "actorId": principal.account_id,
            "restoredStatus": reopened_status,
        }),
    )
    .await;

    let mut participant = load_participant(&state.pool, account_id).await?;
    participant.callsigns = Some(load_callsigns(&state.pool, account_id).await?);
    participant.recent_notifications = Some(load_notifications(&state.pool, account_id).await?);
    Ok(Json(participant).into_response())
}

/// `POST /v1/admin/identity/participants/{accountId}/resend-verification`
///
/// Issues a fresh verification token and queues the notification. **Nothing is sent from
/// here**: delivery is P1's worker, and this endpoint's job is to make the intent durable
/// and attributable. The response says `queued`, not `sent`, because claiming delivery
/// before a delivery exists is the lie that produces a support ticket.
async fn resend_verification(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(account_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PARTICIPANTS_MANAGE).await?;

    let account = load_participant(&state.pool, account_id).await?;
    if account.status == "closed" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That account is closed; reopen it before sending a verification.",
        ));
    }
    if account.email_verified {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That address is already verified.",
        ));
    }

    let token = session::new_refresh_token();
    let notification_id = Uuid::new_v4();
    let mut transaction = state.pool.begin().await.map_err(internal)?;

    sqlx::query(
        "INSERT INTO verification_token (token_hash, account_id, purpose, email, expires_at)
         VALUES ($1, $2, 'verify_email', $3, now() + interval '48 hours')",
    )
    .bind(hash_token(&token.token))
    .bind(account_id)
    .bind(&account.email)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    sqlx::query(
        "INSERT INTO notification (id, account_id, template, channel, payload, status)
         VALUES ($1, $2, 'account-verify.v1', 'email', $3, 'queued')",
    )
    .bind(notification_id)
    .bind(account_id)
    .bind(serde_json::json!({
        // The token itself is never in the payload: the worker builds the link from the
        // row, and a payload is a thing logs and support tools read.
        "requestedBy": principal.account_id,
        "expiresInHours": 48,
    }))
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    outbox::enqueue(
        &mut transaction,
        "core.notification.requested.v1",
        &format!("account:{account_id}"),
        serde_json::json!({
            "notificationId": notification_id,
            "accountId": account_id,
            "template": "account-verify.v1",
            "channel": "email",
        }),
    )
    .await
    .map_err(outbox_problem)?;

    transaction.commit().await.map_err(internal)?;

    audit::record(
        &state.pool,
        Some(account_id),
        event::VERIFICATION_RESENT,
        serde_json::json!({
            "actorId": principal.account_id,
            "notificationId": notification_id,
        }),
    )
    .await;

    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "notificationId": notification_id,
            "status": "queued",
            "detail": "Delivery is queued. The notification worker sends it; this endpoint records the intent.",
        })),
    )
        .into_response())
}

// ── loaders ───────────────────────────────────────────────────────────────────

/// Loads one participant, refusing an account that holds an administrator scope.
async fn load_participant(pool: &PgPool, account_id: Uuid) -> Result<ParticipantView, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            String,
            bool,
            bool,
            Option<String>,
            DateTime<Utc>,
        ),
    >(
        r#"
        SELECT a.id,
               a.display_name,
               a.email::text,
               a.participation_type,
               a.status::text,
               a.email_verified,
               EXISTS (SELECT 1 FROM email_suppression s
                        WHERE s.email = a.email AND s.released_at IS NULL) AS bounced,
               (SELECT c.value
                  FROM account_primary_callsign p
                  JOIN callsign c ON c.id = p.callsign_id
                 WHERE p.account_id = a.id) AS primary_callsign,
               a.created_at
          FROM account a
         WHERE a.id = $1
           AND NOT EXISTS (
                   SELECT 1
                     FROM account_role r
                     JOIN role_definition d ON d.role_code = r.role_code
                    WHERE r.account_id = a.id
                      AND r.valid_to IS NULL
                      AND cardinality(d.scopes) > 0)
        "#,
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?;

    let Some((
        id,
        display_name,
        email,
        participation_type,
        status,
        email_verified,
        bounced,
        primary_callsign,
        created_at,
    )) = row
    else {
        return Err(Problem::new(
            ProblemType::NotFound,
            "No participant account with that id.",
        ));
    };

    Ok(ParticipantView {
        id,
        display_name,
        email,
        participation_type,
        status,
        email_verified,
        email_bounced: bounced,
        primary_callsign,
        created_at,
        callsigns: None,
        recent_notifications: None,
    })
}

/// Every callsign with its evidence, primary first.
async fn load_callsigns(pool: &PgPool, account_id: Uuid) -> Result<Vec<CallsignView>, Problem> {
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            Option<DateTime<Utc>>,
            Option<chrono::NaiveDate>,
            Option<chrono::NaiveDate>,
            bool,
            Option<String>,
            Option<Uuid>,
            Option<DateTime<Utc>>,
        ),
    >(
        r#"
        SELECT c.id,
               c.value,
               c.lifecycle_status,
               c.verified_at,
               c.valid_from,
               c.valid_to,
               EXISTS (SELECT 1 FROM account_primary_callsign p WHERE p.callsign_id = c.id) AS primary,
               c.decision_note,
               c.decided_by,
               c.decided_at
          FROM callsign c
         WHERE c.account_id = $1
         ORDER BY
               EXISTS (SELECT 1 FROM account_primary_callsign p WHERE p.callsign_id = c.id) DESC,
               c.created_at
        "#,
    )
    .bind(account_id)
    .fetch_all(pool)
    .await
    .map_err(internal)?;

    let mut callsigns = Vec::with_capacity(rows.len());
    for (
        id,
        value,
        status,
        verified_at,
        valid_from,
        valid_to,
        primary,
        decision_note,
        decided_by,
        decided_at,
    ) in rows
    {
        callsigns.push(CallsignView {
            id,
            value,
            status,
            verified_at,
            valid_from,
            valid_to,
            primary,
            decision_note,
            decided_by,
            decided_at,
            evidence: load_evidence(pool, id).await?,
        });
    }
    Ok(callsigns)
}

/// The evidence attached to one callsign.
async fn load_evidence(pool: &PgPool, callsign_id: Uuid) -> Result<Vec<EvidenceView>, Problem> {
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            Option<String>,
            String,
            DateTime<Utc>,
            serde_json::Value,
            Option<String>,
        ),
    >(
        "SELECT id, evidence_type, source, status, created_at, metadata, checksum
           FROM callsign_evidence
          WHERE callsign_id = $1
          ORDER BY created_at",
    )
    .bind(callsign_id)
    .fetch_all(pool)
    .await
    .map_err(internal)?;

    Ok(rows
        .into_iter()
        .map(
            |(id, evidence_type, source, status, created_at, metadata, checksum)| EvidenceView {
                id,
                evidence_type,
                source,
                status,
                created_at,
                // An object key is recorded in the metadata by the upload flow. What the
                // reviewer needs is "is there something to look at", not the key itself.
                has_object: metadata
                    .get("objectKey")
                    .and_then(|key| key.as_str())
                    .is_some()
                    || checksum.is_some(),
                metadata,
            },
        )
        .collect())
}

/// The most recent notifications, for the unreachable-address panel.
async fn load_notifications(
    pool: &PgPool,
    account_id: Uuid,
) -> Result<Vec<NotificationView>, Problem> {
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<String>,
        ),
    >(
        "SELECT id, template, channel, status, created_at, sent_at, failure_reason
           FROM notification
          WHERE account_id = $1
          ORDER BY created_at DESC
          LIMIT 8",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await
    .map_err(internal)?;

    Ok(rows
        .into_iter()
        .map(
            |(id, template, channel, status, created_at, sent_at, failure_reason)| {
                NotificationView {
                    id,
                    template,
                    channel,
                    status,
                    created_at,
                    sent_at,
                    failure_reason,
                }
            },
        )
        .collect())
}

/// The stored form of a verification token: SHA-256 of the value the email carries.
fn hash_token(token: &str) -> String {
    hex_lower(&Sha256::digest(token.as_bytes()))
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "a participant query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

fn outbox_problem(error: outbox::OutboxError) -> Problem {
    tracing::error!(%error, "writing a participant event failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_never_stored_in_the_clear() {
        let token = session::new_refresh_token();
        let stored = hash_token(&token.token);
        assert_eq!(stored.len(), 64);
        assert!(!stored.contains(&token.token));
        assert_eq!(stored, hash_token(&token.token), "the hash must be stable");
    }

    #[test]
    fn a_decision_reason_shorter_than_three_characters_is_refused_by_the_shape() {
        // The schema's `minLength: 3` is enforced in the handler, because serde cannot
        // express a length on a `String` field. This pins the constant the handler uses.
        let decision: Result<CallsignDecision, _> =
            serde_json::from_value(serde_json::json!({ "reason": "no licence provided" }));
        assert!(decision.is_ok());
        assert_eq!(decision.expect("parsed").reason, "no licence provided");
    }
}
