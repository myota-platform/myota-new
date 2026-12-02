//! The Programmes section: what a programme accepts, what it says, and the rules it is
//! evaluated under.
//!
//! ## The one immutability that matters
//!
//! A published `programme_policy_version` is never edited. That is not enforced by the
//! absence of an endpoint alone — a `psql` session or a future handler could still run an
//! `UPDATE` — so the schema carries a trigger that raises on `UPDATE` or `DELETE`
//! (`programme_policy_version_immutable`). An award cites the rules it was evaluated
//! against; editing them in place would rewrite the basis of a certificate somebody
//! already holds.
//!
//! Superseding is a new version. `policy-drafts` is how a new one is prepared, reviewed
//! and then published into that table.
//!
//! ## Why publishing is a two-step state
//!
//! `draft → active → archived`, each a single transition with its own event. A programme
//! that is `active` can be submitted against; `archived` refuses new work and keeps the
//! old. There is no "unpublish": an archived programme that must work again is a new
//! programme with a new slug, because an old activation still references this one.
//!
//! ## The public surface
//!
//! `/v1/programmes` is anonymous and lists only `active` programmes — which is exactly the
//! "hides it from participant search" in the acceptance criterion. An administrator
//! presenting a token that holds `programmes.manage` sees every status, which is what the
//! console's filter uses.

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::audit::{self, event};
use crate::authority::Authority;
use crate::http::{
    body_problem, categories, principal_from, require_fresh, require_scope, AppState,
};
use crate::outbox;
use crate::problem::{Problem, ProblemType};
use crate::programme_rules;

/// The scope that permits defining programmes.
pub const SCOPE_PROGRAMMES_MANAGE: &str = "programmes.manage";

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        // ── administrator ─────────────────────────────────────────────────────
        .route("/v1/admin/programmes", post(create_programme))
        // One path, two methods. Two `.route()` calls for one path would panic at startup with
        // "Overlapping method route", which is the sort of thing a smoke test finds and a
        // compiler does not.
        .route(
            "/v1/admin/programmes/{programme_id}",
            axum::routing::patch(update_programme).delete(purge_programme),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/publish",
            post(publish_programme),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/archive",
            post(archive_programme),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/entity-types",
            put(set_entity_types),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/content",
            post(create_content),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/content/{content_id}/publish",
            post(publish_content),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/policy-versions",
            get(list_policy_versions),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/policy-drafts",
            get(list_policy_drafts).post(create_policy_draft),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}",
            axum::routing::patch(update_policy_draft),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/content/{content_id}",
            axum::routing::patch(update_content),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/submit",
            post(submit_policy_draft),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/approve",
            post(approve_policy_draft),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/reject",
            post(reject_policy_draft),
        )
        .route(
            "/v1/admin/programmes/{programme_id}/policy-drafts/{draft_id}/publish",
            post(publish_policy_draft),
        )
        // ── public ────────────────────────────────────────────────────────────
        // The rule catalogue the composer builds a policy from. A read, so no freshness.
        .route("/v1/admin/programme-rules", get(list_programme_rules))
        .route("/v1/programmes", get(list_public_programmes))
        .route("/v1/programmes/{slug}", get(read_public_programme))
        .route("/v1/programmes/{slug}/content", get(list_public_content))
        .route(
            "/v1/programmes/{slug}/content/{content_id}",
            get(read_public_content),
        )
        .route("/v1/programmes/{slug}/policy", get(read_public_policy))
}

// ── shapes ────────────────────────────────────────────────────────────────────

/// One accepted entity type, as served.
///
/// The label comes from the catalogue rather than from the programme's row: one code has
/// one name, and a programme that carried its own copy is how `summit` and `SOTA summit`
/// became two categories that meant the same thing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityTypeView {
    /// Machine code, `^[a-z0-9_]+$`.
    pub code: String,
    /// What a person calls it — the catalogue's label.
    pub label: String,
    /// Which geometry types the category accepts in this programme.
    pub geometry_policy: serde_json::Value,
}

/// A programme.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgrammeView {
    /// The programme.
    pub id: Uuid,
    /// Its slug, which is what links use.
    pub slug: String,
    /// Its name.
    pub name: String,
    /// `draft`, `active` or `archived`.
    pub status: String,
    /// The category a submission defaults to.
    pub default_entity_type: Option<String>,
    /// Its categories.
    pub entity_types: Vec<EntityTypeView>,
    /// The counter carried on `core.programme.updated.v1` (ADR-0025). A client that caches
    /// a programme compares this with the `revision` in the next event.
    pub revision: i32,
    /// When it became active.
    pub published_at: Option<DateTime<Utc>>,
    /// When it stopped accepting new work.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<DateTime<Utc>>,
}

/// A page of programmes.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgrammePage {
    /// The page.
    pub items: Vec<ProgrammeView>,
    /// Where the next page starts.
    pub next_cursor: Option<String>,
}

/// Published rules.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyVersionView {
    /// The version row.
    pub id: Uuid,
    /// The programme.
    pub programme_id: Uuid,
    /// Its number, 1-based and increasing.
    pub version: i32,
    /// When it was published.
    pub published_at: DateTime<Utc>,
    /// The rules, as published.
    pub rules: serde_json::Value,
}

/// A policy draft.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDraftView {
    /// The draft.
    pub id: Uuid,
    /// The version it will become, as things stand.
    pub version: i32,
    /// `draft`, `in_review`, `approved` or `rejected`.
    pub status: String,
    /// Who approved or rejected it.
    pub reviewer_id: Option<Uuid>,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// When it was decided.
    pub decided_at: Option<DateTime<Utc>>,
    /// When it was published, which happens once.
    pub published_at: Option<DateTime<Utc>>,
    /// The rules it carries.
    pub rules: serde_json::Value,
}

/// A page of drafts.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDraftPage {
    /// The page.
    pub items: Vec<PolicyDraftView>,
    /// Where the next page starts.
    pub next_cursor: Option<String>,
}

/// Programme content, as an administrator sees it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentView {
    /// The row.
    pub id: Uuid,
    /// `rules`, `about` or `faq`.
    pub kind: String,
    /// Language tag.
    pub locale: String,
    /// `draft` or `published`.
    pub status: String,
    /// When it was published.
    pub published_at: Option<DateTime<Utc>>,
    /// The body.
    pub body_markdown: String,
}

// ── request bodies ────────────────────────────────────────────────────────────

/// `POST /v1/admin/programmes`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProgramme {
    slug: String,
    name: String,
    default_entity_type: String,
    entity_types: Vec<EntityTypeInput>,
}

/// One entity type in a request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntityTypeInput {
    code: String,
    /// Accepted and ignored. The label lives in the catalogue; a client written against
    /// the older shape still sends one, and refusing it would break that client for a
    /// field we no longer read. The underscore is what says "parsed, deliberately unused"
    /// to a reader and to the compiler.
    #[serde(rename = "label", default)]
    _label: Option<String>,
    #[serde(default)]
    geometry_policy: Option<serde_json::Value>,
}

/// `PATCH /v1/admin/programmes/{id}`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProgramme {
    name: Option<String>,
    default_entity_type: Option<String>,
}

/// `PUT /v1/admin/programmes/{id}/entity-types`
#[derive(Debug, Deserialize)]
struct EntityTypeSet {
    #[serde(rename = "entityTypes")]
    entity_types: Vec<EntityTypeInput>,
}

/// `POST /v1/admin/programmes/{id}/content`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateContent {
    kind: String,
    locale: String,
    body_markdown: String,
}

/// `PATCH /v1/admin/programmes/{id}/content/{contentId}`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContentUpdate {
    body_markdown: String,
}

/// `POST /v1/admin/programmes/{id}/policy-drafts`
#[derive(Debug, Deserialize)]
struct CreatePolicyDraft {
    rules: serde_json::Value,
}

/// `{"reason": "..."}`, the body of a policy rejection.
#[derive(Debug, Deserialize)]
struct PolicyRejection {
    reason: Option<String>,
}

// ── validation ────────────────────────────────────────────────────────────────

/// Slug: lowercase words joined by single hyphens, per the contract's pattern.
fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 80
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

/// Category code: lowercase letters, digits and underscores.
fn valid_category_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A cursor is `<RFC 3339 timestamp>:<uuid>`: the sort key of the last row on a page.
///
/// Not a row number. `row_number()` is recomputed on every query, so a row inserted between
/// two pages shifts every later number and the reader skips or repeats rows. A key comparison
/// is stable: `(sort_at, id) < (cursor_at, cursor_id)` names a position in an ordering that
/// does not move when something is inserted above it.
///
/// The uuid breaks ties, because two programmes can share a `published_at` and two drafts
/// certainly share a creation millisecond.
fn encode_cursor(sort_at: DateTime<Utc>, id: Uuid) -> String {
    format!(
        "{}:{}",
        sort_at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        id
    )
}

/// Parses a cursor, returning `None` for anything that is not one.
///
/// A malformed or stale cursor is ignored rather than refused: a shared link that has
/// outlived its meaning should show the first page, not an error.
fn decode_cursor(cursor: Option<&str>) -> Option<(DateTime<Utc>, Uuid)> {
    // `rsplit_once`, not `split_once`: an RFC 3339 timestamp contains colons of its own
    // (`09:12:34`), so splitting on the first one leaves a fragment that does not parse and
    // the filter is silently dropped — which is exactly the failure this code exists to
    // prevent. A uuid contains none, so the last colon is unambiguous.
    let (timestamp, id) = cursor?.rsplit_once(':')?;
    let sort_at = DateTime::parse_from_rfc3339(timestamp)
        .ok()?
        .with_timezone(&Utc);
    let id = Uuid::parse_str(id).ok()?;
    Some((sort_at, id))
}

/// Validates an entity-type set, returning the failure as a sentence a caller can act on.
fn validate_entity_types(input: &[EntityTypeInput]) -> Result<(), String> {
    if input.is_empty() {
        return Err("A programme needs at least one entity type.".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for entity_type in input {
        if !valid_category_code(&entity_type.code) {
            return Err(format!(
                "{:?} is not a valid category code: lowercase letters, digits and underscores.",
                entity_type.code
            ));
        }
        if !seen.insert(entity_type.code.clone()) {
            return Err(format!("{:?} is listed twice.", entity_type.code));
        }
        if let Some(policy) = &entity_type.geometry_policy {
            let allowed = policy.get("allowed").and_then(|value| value.as_array());
            let Some(allowed) = allowed else {
                return Err(format!(
                    "{}: geometryPolicy must be an object with an `allowed` array.",
                    entity_type.code
                ));
            };
            if allowed.is_empty() {
                return Err(format!(
                    "{}: geometryPolicy.allowed is empty.",
                    entity_type.code
                ));
            }
            for geometry in allowed {
                let Some(value) = geometry.as_str() else {
                    return Err(format!(
                        "{}: geometryPolicy.allowed must hold strings.",
                        entity_type.code
                    ));
                };
                if !matches!(
                    value,
                    "Point"
                        | "LineString"
                        | "Polygon"
                        | "MultiPoint"
                        | "MultiLineString"
                        | "MultiPolygon"
                ) {
                    return Err(format!(
                        "{value:?} is not a geometry type this system stores."
                    ));
                }
            }
        }
    }
    Ok(())
}

// ── administrator handlers ────────────────────────────────────────────────────

/// `POST /v1/admin/programmes`
async fn create_programme(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    body: Result<Json<CreateProgramme>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let Json(body) = body.map_err(body_problem)?;
    if !valid_slug(&body.slug) {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "The slug must be lowercase words joined by single hyphens, e.g. `summits-on-the-air`.",
        ));
    }
    let name = body.name.trim();
    if name.chars().count() < 2 || name.chars().count() > 120 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "The name must be between 2 and 120 characters.",
        ));
    }
    validate_entity_types(&body.entity_types).map_err(validation)?;
    let codes: Vec<String> = body
        .entity_types
        .iter()
        .map(|entity_type| entity_type.code.clone())
        .collect();
    crate::http::categories::ensure_categories_are_acceptable(&state.pool, &codes).await?;
    if !body
        .entity_types
        .iter()
        .any(|entity_type| entity_type.code == body.default_entity_type)
    {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "defaultEntityType must be one of the entityTypes.",
        ));
    }

    let existing: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM programme WHERE slug = $1)")
            .bind(&body.slug)
            .fetch_one(&state.pool)
            .await
            .map_err(internal)?;
    if existing {
        return Err(Problem::new(
            ProblemType::Conflict,
            "A programme with that slug already exists.",
        ));
    }

    let programme_id = Uuid::new_v4();
    let mut transaction = state.pool.begin().await.map_err(internal)?;

    sqlx::query(
        "INSERT INTO programme (id, slug, name, status, default_entity_type)
         VALUES ($1, $2, $3, 'draft', $4)",
    )
    .bind(programme_id)
    .bind(&body.slug)
    .bind(name)
    .bind(&body.default_entity_type)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    insert_entity_types(&mut transaction, programme_id, &body.entity_types).await?;

    transaction.commit().await.map_err(internal)?;

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::PROGRAMME_CREATED,
        serde_json::json!({
            "actorId": principal.account_id,
            "programmeId": programme_id,
            "slug": body.slug,
        }),
    )
    .await;

    let programme = load_programme(&state.pool, programme_id).await?;
    Ok((axum::http::StatusCode::CREATED, Json(programme)).into_response())
}

/// `PATCH /v1/admin/programmes/{programmeId}`
async fn update_programme(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
    body: Result<Json<UpdateProgramme>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let current = load_programme(&state.pool, programme_id).await?;
    // "Only a `draft` is editable" — the contract's words. An **active** programme's name and
    // default category are frozen too, not just an archived one: an award already issued cites
    // the programme as it was, and renaming it would reinterpret that certificate. The first
    // version of this handler refused only `archived`, which let a live programme be renamed.
    if current.status != "draft" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "Only a draft programme is editable; this one is {}. An active programme's name and categories are frozen because awards already issued cite them.",
                current.status
            ),
        ));
    }

    let Json(body) = body.map_err(body_problem)?;
    if let Some(name) = &body.name {
        let name = name.trim();
        if name.chars().count() < 2 || name.chars().count() > 120 {
            return Err(Problem::new(
                ProblemType::ValidationFailed,
                "The name must be between 2 and 120 characters.",
            ));
        }
    }
    if let Some(default_entity_type) = &body.default_entity_type {
        if !current
            .entity_types
            .iter()
            .any(|entity_type| &entity_type.code == default_entity_type)
        {
            return Err(Problem::new(
                ProblemType::ValidationFailed,
                "defaultEntityType must be one of the programme's entity types.",
            ));
        }
    }

    sqlx::query(
        "UPDATE programme
            SET name = COALESCE($2, name),
                default_entity_type = COALESCE($3, default_entity_type),
                updated_at = now()
          WHERE id = $1",
    )
    .bind(programme_id)
    .bind(body.name.as_deref().map(str::trim))
    .bind(body.default_entity_type.as_deref())
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    Ok(Json(load_programme(&state.pool, programme_id).await?).into_response())
}

/// `POST /v1/admin/programmes/{programmeId}/publish`
///
/// `draft → active`, and the event that lets `geodata` and `activity` accept submissions.
async fn publish_programme(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;
    // Publishing changes what the outside world may submit against; a stale session should
    // not be able to do it.
    require_fresh(&state, &principal).await?;

    let programme = load_programme(&state.pool, programme_id).await?;
    if programme.status == "active" {
        return Ok(Json(programme).into_response());
    }
    if programme.status == "archived" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "An archived programme cannot be published again; it has already been live.",
        ));
    }
    if programme.entity_types.is_empty() {
        return Err(Problem::new(
            ProblemType::Conflict,
            "A programme needs at least one entity type before it can be published.",
        ));
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;

    sqlx::query(
        "UPDATE programme SET status = 'active', published_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(programme_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    outbox::enqueue(
        &mut transaction,
        "core.programme.published.v1",
        &format!("programme:{programme_id}"),
        serde_json::json!({
            "programmeId": programme_id,
            "slug": programme.slug,
            "name": programme.name,
            "entityTypeCodes": programme
                .entity_types
                .iter()
                .map(|entity_type| entity_type.code.clone())
                .collect::<Vec<_>>(),
        }),
    )
    .await
    .map_err(outbox_problem)?;

    transaction.commit().await.map_err(internal)?;

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::PROGRAMME_PUBLISHED,
        serde_json::json!({ "actorId": principal.account_id, "programmeId": programme_id }),
    )
    .await;

    Ok(Json(load_programme(&state.pool, programme_id).await?).into_response())
}

/// `POST /v1/admin/programmes/{programmeId}/archive`
async fn archive_programme(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;
    require_fresh(&state, &principal).await?;

    let programme = load_programme(&state.pool, programme_id).await?;
    if programme.status == "archived" {
        return Ok(Json(programme).into_response());
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;

    let archived_at: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE programme SET status = 'archived', archived_at = now(), updated_at = now()
          WHERE id = $1
      RETURNING archived_at",
    )
    .bind(programme_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(internal)?;

    outbox::enqueue(
        &mut transaction,
        "core.programme.archived.v1",
        &format!("programme:{programme_id}"),
        serde_json::json!({
            "programmeId": programme_id,
            "slug": programme.slug,
            "archivedAt": archived_at,
        }),
    )
    .await
    .map_err(outbox_problem)?;

    transaction.commit().await.map_err(internal)?;

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::PROGRAMME_ARCHIVED,
        serde_json::json!({ "actorId": principal.account_id, "programmeId": programme_id }),
    )
    .await;

    Ok(Json(load_programme(&state.pool, programme_id).await?).into_response())
}

/// `DELETE /v1/admin/programmes/{programmeId}`
///
/// Deletes a programme that has never left `draft`.
///
/// ## What this is for, and what it refuses
///
/// A programme created by mistake — a typo in the slug, a probe, an import aimed at the wrong
/// one — should not be permanent. Nothing has ever referenced it: an activation requires an
/// **active** programme (`activity` refuses anything else), the public list only shows active
/// programmes, and a draft has never carried a policy version that an award was evaluated
/// under. So deleting one takes nothing with it that anybody can cite.
///
/// The line is `status = 'draft' AND published_at IS NULL`, checked **under a row lock in the
/// same transaction** as the delete, so a concurrent publish either wins the lock first (and
/// this becomes a `409`) or loses (and its own update finds nothing). Everything else gets the
/// repair rather than a bare refusal: archive it. A programme that has been used is permanent
/// ([ADR-0028](../decisions/0028-a-draft-programme-can-be-deleted-and-nothing-else-can.md)).
///
/// ## The exemption, and why it is not a hole
///
/// `programme_policy_version_immutable` raises on `DELETE`, which would block the cascade and
/// make this function fail — the defect X27 was filed about. The transaction names this one
/// programme in `myota.purging_programme`; the trigger allows a `DELETE` whose row belongs to
/// it and nothing else. `set_config(…, true)` is transaction-scoped, so the exemption cannot
/// outlive the statement that needs it, and it cannot be widened to a second programme or to an
/// `UPDATE`.
async fn purge_programme(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;
    // Destructive, so it needs the same five-minute proof a role change does.
    require_fresh(&state, &principal).await?;

    let mut transaction = state.pool.begin().await.map_err(internal)?;

    let row = sqlx::query_as::<_, (String, Option<DateTime<Utc>>, String, String)>(
        "SELECT status, published_at, slug, name FROM programme WHERE id = $1 FOR UPDATE",
    )
    .bind(programme_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No programme with that id."))?;
    let (status, published_at, slug, name) = row;

    if status != "draft" || published_at.is_some() {
        // Roll back rather than commit: nothing changed, and the row lock goes with it.
        transaction.rollback().await.map_err(internal)?;
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "{name} is {status} and cannot be deleted: a programme that has been published is \
                 permanent, because its policy versions are the rules an award was evaluated \
                 under. Archive it instead — that stops new work and keeps the history."
            ),
        ));
    }

    // The exemption the trigger reads. Transaction-scoped, so it cannot survive the commit.
    sqlx::query("SELECT set_config('myota.purging_programme', $1, true)")
        .bind(programme_id.to_string())
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;

    sqlx::query("DELETE FROM programme WHERE id = $1")
        .bind(programme_id)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;

    // No outbox event: there is nothing for a consumer to reconcile. They are told about
    // `published` and `archived`, and this was neither — the programme never reached anything
    // a consumer could have cached. The audit row is the record.
    transaction.commit().await.map_err(internal)?;

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::PROGRAMME_PURGED,
        serde_json::json!({
            "programmeId": programme_id,
            "slug": slug,
            "name": name,
            "actorId": principal.account_id,
        }),
    )
    .await;

    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

/// `PUT /v1/admin/programmes/{programmeId}/entity-types`
///
/// Replaces the set. A type that is in use by a submitted entity cannot be removed —
/// `geodata` holds the entities, so the check is here on the count of *declared* types
/// only: the programme must keep at least one, and the default must remain present.
async fn set_entity_types(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
    body: Result<Json<EntityTypeSet>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let programme = load_programme(&state.pool, programme_id).await?;
    if programme.status == "archived" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "An archived programme's categories are history; they cannot change.",
        ));
    }

    let Json(body) = body.map_err(body_problem)?;
    validate_entity_types(&body.entity_types).map_err(validation)?;

    // Every code has to exist in the catalogue and still be active. A programme that
    // accepts an unknown code is a programme whose imports cannot classify a single
    // entity, and the failure would surface in `geodata` far from the decision that
    // caused it.
    let codes: Vec<String> = body
        .entity_types
        .iter()
        .map(|entity_type| entity_type.code.clone())
        .collect();
    categories::ensure_categories_are_acceptable(&state.pool, &codes).await?;

    // The default category must survive the replacement, or the programme has a default it
    // no longer accepts.
    if let Some(default) = &programme.default_entity_type {
        if !body
            .entity_types
            .iter()
            .any(|entity_type| &entity_type.code == default)
        {
            return Err(Problem::new(
                ProblemType::Conflict,
                format!(
                    "{default} is the default entity type; change the default before removing it."
                ),
            ));
        }
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    sqlx::query("DELETE FROM programme_entity_type WHERE programme_id = $1")
        .bind(programme_id)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    insert_entity_types(&mut transaction, programme_id, &body.entity_types).await?;

    // The categories are an input `geodata` validates against, so replacing them is a change
    // a consumer has to hear about. The bump and the event are in the same transaction as the
    // replacement: a consumer that saw revision N+1 without the new rows would be consistent
    // with itself and wrong about the world (ADR-0025).
    sqlx::query("UPDATE programme SET revision = revision + 1, updated_at = now() WHERE id = $1")
        .bind(programme_id)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    enqueue_programme_updated(&mut transaction, programme_id).await?;

    transaction.commit().await.map_err(internal)?;

    Ok(Json(load_programme(&state.pool, programme_id).await?).into_response())
}

/// `POST /v1/admin/programmes/{programmeId}/content`
async fn create_content(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
    body: Result<Json<CreateContent>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let payload = body.map_err(body_problem)?.0;
    let _ = load_programme(&state.pool, programme_id).await?;

    if !matches!(payload.kind.as_str(), "rules" | "about" | "faq") {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "kind must be one of `rules`, `about` or `faq`.",
        ));
    }
    if payload.locale.trim().is_empty() || payload.locale.len() > 16 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "locale must be a short language tag such as `en`.",
        ));
    }
    if payload.body_markdown.len() > 200_000 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "bodyMarkdown is longer than 200000 characters.",
        ));
    }

    let content_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO programme_content (id, programme_id, kind, locale, body_markdown, status)
         VALUES ($1, $2, $3, $4, $5, 'draft')",
    )
    .bind(content_id)
    .bind(programme_id)
    .bind(&payload.kind)
    .bind(payload.locale.trim())
    .bind(&payload.body_markdown)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    Ok((
        axum::http::StatusCode::CREATED,
        Json(load_content(&state.pool, content_id).await?),
    )
        .into_response())
}

/// `PATCH /v1/admin/programmes/{programmeId}/content/{contentId}`
///
/// Corrects a **draft** document. A published one is what participants are reading;
/// correcting it means publishing a new draft, which supersedes it — the same rule that keeps
/// a half-written rules page from ever becoming the public one.
async fn update_content(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((programme_id, content_id)): Path<(Uuid, Uuid)>,
    body: Result<Json<ContentUpdate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let Json(payload) = body.map_err(body_problem)?;
    if payload.body_markdown.len() > 200_000 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "bodyMarkdown is longer than 200000 characters.",
        ));
    }

    let (status,): (String,) =
        sqlx::query_as("SELECT status FROM programme_content WHERE id = $1 AND programme_id = $2")
            .bind(content_id)
            .bind(programme_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?
            .ok_or_else(|| {
                Problem::new(
                    ProblemType::NotFound,
                    "No content with that id on that programme.",
                )
            })?;

    if status != "draft" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "A published document cannot be edited; publish a new draft to supersede it.",
        ));
    }

    sqlx::query(
        "UPDATE programme_content SET body_markdown = $2, updated_at = now() WHERE id = $1",
    )
    .bind(content_id)
    .bind(&payload.body_markdown)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    Ok(Json(load_content(&state.pool, content_id).await?).into_response())
}

/// `POST /v1/admin/programmes/{programmeId}/content/{contentId}/publish`
///
/// Publishing supersedes the previous live document of the same kind and locale, because
/// `programme_content_live` allows exactly one.
async fn publish_content(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((programme_id, content_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let (kind, locale, status): (String, String, String) = sqlx::query_as(
        "SELECT kind, locale, status FROM programme_content WHERE id = $1 AND programme_id = $2",
    )
    .bind(content_id)
    .bind(programme_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        Problem::new(
            ProblemType::NotFound,
            "No content with that id on that programme.",
        )
    })?;

    if status == "published" {
        return Ok(Json(load_content(&state.pool, content_id).await?).into_response());
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    sqlx::query(
        "UPDATE programme_content SET status = 'draft', updated_at = now()
          WHERE programme_id = $1 AND kind = $2 AND locale = $3 AND status = 'published'",
    )
    .bind(programme_id)
    .bind(&kind)
    .bind(&locale)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    sqlx::query(
        "UPDATE programme_content
            SET status = 'published', published_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(content_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;

    Ok(Json(load_content(&state.pool, content_id).await?).into_response())
}

/// `GET /v1/admin/programmes/{programmeId}/policy-drafts`
async fn list_policy_drafts(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let (cursor_at, cursor_id) = match decode_cursor(query.cursor.as_deref()) {
        Some((created_at, id)) => (Some(created_at), Some(id)),
        None => (None, None),
    };

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            i32,
            String,
            Option<Uuid>,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            serde_json::Value,
        ),
    >(
        "SELECT id, version, status, reviewer_id, created_at, decided_at, published_at, rules
           FROM programme_policy_draft
          WHERE programme_id = $1
            AND ($2::timestamptz IS NULL OR (created_at, id) < ($2::timestamptz, $3::uuid))
          ORDER BY created_at DESC, id DESC
          LIMIT $4",
    )
    .bind(programme_id)
    .bind(cursor_at)
    .bind(cursor_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<PolicyDraftView> = rows
        .iter()
        .take(limit as usize)
        .map(
            |(id, version, status, reviewer_id, created_at, decided_at, published_at, rules)| {
                PolicyDraftView {
                    id: *id,
                    version: *version,
                    status: status.clone(),
                    reviewer_id: *reviewer_id,
                    created_at: *created_at,
                    decided_at: *decided_at,
                    published_at: *published_at,
                    rules: rules.clone(),
                }
            },
        )
        .collect();
    let next_cursor = (rows.len() as i64 > limit)
        .then(|| {
            items
                .last()
                .map(|draft| encode_cursor(draft.created_at, draft.id))
        })
        .flatten();
    items.truncate(limit as usize);

    Ok(Json(PolicyDraftPage { items, next_cursor }).into_response())
}

/// `POST /v1/admin/programmes/{programmeId}/policy-drafts`
async fn create_policy_draft(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
    body: Result<Json<CreatePolicyDraft>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let programme = load_programme(&state.pool, programme_id).await?;
    if programme.status == "archived" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "An archived programme's policy is fixed; it is what its awards were evaluated under.",
        ));
    }

    let Json(payload) = body.map_err(body_problem)?;
    checked_rules(&payload.rules)?;

    let draft_id = Uuid::new_v4();
    let version: i32 = sqlx::query_scalar(
        "SELECT COALESCE(max(version), 0) + 1 FROM programme_policy_version WHERE programme_id = $1",
    )
    .bind(programme_id)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    sqlx::query(
        "INSERT INTO programme_policy_draft (id, programme_id, version, rules, status)
         VALUES ($1, $2, $3, $4, 'draft')",
    )
    .bind(draft_id)
    .bind(programme_id)
    .bind(version)
    .bind(&payload.rules)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    Ok((
        axum::http::StatusCode::CREATED,
        Json(load_draft(&state.pool, programme_id, draft_id).await?),
    )
        .into_response())
}

/// `PATCH /v1/admin/programmes/{programmeId}/policy-drafts/{draftId}`
///
/// Corrects a draft's rules **while it is still a draft**. Once submitted it is under
/// review, and an approval has to refer to the rules that were approved; editing them
/// afterwards would make the review meaningless.
async fn update_policy_draft(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((programme_id, draft_id)): Path<(Uuid, Uuid)>,
    body: Result<Json<CreatePolicyDraft>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let Json(payload) = body.map_err(body_problem)?;
    checked_rules(&payload.rules)?;

    let draft = load_draft(&state.pool, programme_id, draft_id).await?;
    if draft.published_at.is_some() {
        return Err(Problem::new(
            ProblemType::Conflict,
            "A published draft cannot be edited; publish a new draft to supersede its version.",
        ));
    }
    if draft.status != "draft" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "Only a draft can be edited; this one is {}. A submitted draft is under review, and an approval has to refer to the rules that were approved.",
                draft.status
            ),
        ));
    }

    sqlx::query("UPDATE programme_policy_draft SET rules = $2, updated_at = now() WHERE id = $1")
        .bind(draft_id)
        .bind(&payload.rules)
        .execute(&state.pool)
        .await
        .map_err(internal)?;

    Ok(Json(load_draft(&state.pool, programme_id, draft_id).await?).into_response())
}

/// `GET /v1/admin/programmes/{programmeId}/policy-versions`
///
/// The published history, newest first. There is no write here: versions are created by
/// publishing a draft, and immutable afterwards.
async fn list_policy_versions(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(programme_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;
    let _ = load_programme(&state.pool, programme_id).await?;

    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let (cursor_at, cursor_id) = match decode_cursor(query.cursor.as_deref()) {
        Some((published_at, id)) => (Some(published_at), Some(id)),
        None => (None, None),
    };

    let rows = sqlx::query_as::<_, (Uuid, i32, DateTime<Utc>, serde_json::Value)>(
        "SELECT id, version, published_at, rules
           FROM programme_policy_version
          WHERE programme_id = $1
            AND ($2::timestamptz IS NULL OR (published_at, id) < ($2::timestamptz, $3::uuid))
          ORDER BY published_at DESC, id DESC
          LIMIT $4",
    )
    .bind(programme_id)
    .bind(cursor_at)
    .bind(cursor_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<PolicyVersionView> = rows
        .iter()
        .take(limit as usize)
        .map(|(id, version, published_at, rules)| PolicyVersionView {
            id: *id,
            programme_id,
            version: *version,
            published_at: *published_at,
            rules: rules.clone(),
        })
        .collect();
    let next_cursor = (rows.len() as i64 > limit)
        .then(|| {
            items
                .last()
                .map(|version| encode_cursor(version.published_at, version.id))
        })
        .flatten();
    items.truncate(limit as usize);

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `POST …/policy-drafts/{draftId}/submit`
async fn submit_policy_draft(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((programme_id, draft_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Problem> {
    transition_draft(
        state,
        peer,
        headers,
        programme_id,
        draft_id,
        DraftTransition::Submit,
    )
    .await
}

/// `POST …/policy-drafts/{draftId}/approve`
async fn approve_policy_draft(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((programme_id, draft_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Problem> {
    transition_draft(
        state,
        peer,
        headers,
        programme_id,
        draft_id,
        DraftTransition::Approve,
    )
    .await
}

/// `POST …/policy-drafts/{draftId}/reject`
async fn reject_policy_draft(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((programme_id, draft_id)): Path<(Uuid, Uuid)>,
    body: Result<Json<PolicyRejection>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let reason = body
        .map_err(body_problem)?
        .0
        .reason
        .map(|reason| reason.trim().to_string())
        .filter(|reason| !reason.is_empty());
    transition_draft(
        state,
        peer,
        headers,
        programme_id,
        draft_id,
        DraftTransition::Reject(reason),
    )
    .await
}

/// `POST …/policy-drafts/{draftId}/publish`
///
/// Copies the approved rules into an immutable `programme_policy_version`. From here the
/// rules can only be superseded, never edited.
async fn publish_policy_draft(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((programme_id, draft_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;
    require_fresh(&state, &principal).await?;

    let draft = load_draft(&state.pool, programme_id, draft_id).await?;
    if draft.published_at.is_some() {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That draft has already been published. A new draft supersedes it.",
        ));
    }
    if draft.status != "approved" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "Only an approved draft can be published; this one is {}.",
                draft.status
            ),
        ));
    }

    // The freeze. Whatever this check passes becomes immutable, so it runs on the exact
    // bytes about to be frozen rather than trusting that they were valid when written.
    checked_rules(&draft.rules)?;

    let version_id = Uuid::new_v4();
    let mut transaction = state.pool.begin().await.map_err(internal)?;

    // The version number is taken at publication, not from the draft: two drafts created
    // against the same published version both say "next", and only one of them gets to be.
    let version: i32 = sqlx::query_scalar(
        "SELECT COALESCE(max(version), 0) + 1 FROM programme_policy_version WHERE programme_id = $1",
    )
    .bind(programme_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(internal)?;

    let published_at: DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO programme_policy_version (id, programme_id, version, rules)
         VALUES ($1, $2, $3, $4)
      RETURNING published_at",
    )
    .bind(version_id)
    .bind(programme_id)
    .bind(version)
    .bind(&draft.rules)
    .fetch_one(&mut *transaction)
    .await
    .map_err(internal)?;

    sqlx::query(
        "UPDATE programme_policy_draft SET published_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(draft_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    // A published version is immutable and `activity` evaluates awards against the latest
    // one, so this is the transition that made a cached rule set stale with nothing to say so.
    // Same transaction as the version row, for the reason in `enqueue_programme_updated`.
    sqlx::query("UPDATE programme SET revision = revision + 1, updated_at = now() WHERE id = $1")
        .bind(programme_id)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    enqueue_programme_updated(&mut transaction, programme_id).await?;

    transaction.commit().await.map_err(internal)?;

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::POLICY_PUBLISHED,
        serde_json::json!({
            "actorId": principal.account_id,
            "programmeId": programme_id,
            "draftId": draft_id,
            "versionId": version_id,
            "version": version,
        }),
    )
    .await;

    Ok((
        axum::http::StatusCode::CREATED,
        Json(PolicyVersionView {
            id: version_id,
            programme_id,
            version,
            published_at,
            rules: draft.rules,
        }),
    )
        .into_response())
}

/// Which transition a caller asked for.
enum DraftTransition {
    /// `draft → in_review`.
    Submit,
    /// `in_review → approved`.
    Approve,
    /// `in_review → rejected`, with a reason.
    Reject(Option<String>),
}

/// The shared body of submit, approve and reject.
async fn transition_draft(
    state: AppState,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    programme_id: Uuid,
    draft_id: Uuid,
    transition: DraftTransition,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let draft = load_draft(&state.pool, programme_id, draft_id).await?;
    if draft.published_at.is_some() {
        return Err(Problem::new(
            ProblemType::Conflict,
            "A published draft cannot change status.",
        ));
    }

    // A draft can predate a change to the catalogue, so its stored rules are checked here
    // as well as on write: submitting for review is the first moment somebody asks another
    // person to approve them.
    if matches!(transition, DraftTransition::Submit) {
        checked_rules(&draft.rules)?;
    }

    let (required_from, new_status) = match &transition {
        DraftTransition::Submit => ("draft", "in_review"),
        DraftTransition::Approve => ("in_review", "approved"),
        DraftTransition::Reject(_) => ("in_review", "rejected"),
    };
    if draft.status != required_from {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "That draft is {}; this transition needs {required_from}.",
                draft.status
            ),
        ));
    }

    // An approval or a rejection is a review decision, and a review decision is attributed.
    let (reviewer, decided_at) = match &transition {
        DraftTransition::Submit => (None, None),
        _ => (Some(principal.account_id), Some(Utc::now())),
    };

    sqlx::query(
        "UPDATE programme_policy_draft
            SET status = $2,
                reviewer_id = COALESCE($3, reviewer_id),
                decided_at = COALESCE($4, decided_at),
                updated_at = now()
          WHERE id = $1",
    )
    .bind(draft_id)
    .bind(new_status)
    .bind(reviewer)
    .bind(decided_at)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    if let DraftTransition::Reject(reason) = &transition {
        audit::record(
            &state.pool,
            Some(principal.account_id),
            event::POLICY_REJECTED,
            serde_json::json!({
                "actorId": principal.account_id,
                "programmeId": programme_id,
                "draftId": draft_id,
                "reason": reason,
            }),
        )
        .await;
    }

    Ok(Json(load_draft(&state.pool, programme_id, draft_id).await?).into_response())
}

// ── public handlers ───────────────────────────────────────────────────────────

/// A page cursor for the programme lists.
#[derive(Debug, Deserialize)]
struct PageQuery {
    cursor: Option<String>,
    limit: Option<i64>,
    /// `draft`, `active` or `archived` — honoured only for an administrator.
    status: Option<String>,
}

/// `GET /v1/admin/programme-rules`
///
/// The vocabulary a policy is composed from, with every rule's parameters, defaults, ranges
/// and options. The console builds its composer from this rather than carrying rule names
/// of its own — the same reason the category picker reads the catalogue.
async fn list_programme_rules(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    Ok(Json(serde_json::json!({
        "version": programme_rules::VERSION,
        "items": programme_rules::catalogue_view(),
    }))
    .into_response())
}

/// Refuses a policy that is not a composition of the rule catalogue.
///
/// Called where a policy is **written** — draft creation and correction — and again where
/// it is submitted and published. The second pair matters because a draft can predate a
/// rule change: validating only on write would let an old draft become an immutable version
/// that nothing can evaluate.
fn checked_rules(rules: &serde_json::Value) -> Result<(), Problem> {
    programme_rules::validate(rules)
        .map_err(|message| Problem::new(ProblemType::ValidationFailed, message))
}

/// `GET /v1/programmes`
///
/// Anonymous callers see `active` only; that is what "archived disappears from participant
/// search" means, and it is enforced here rather than by the caller remembering a filter.
/// An administrator holding `programmes.manage` may ask for any status.
async fn list_public_programmes(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    let administrator = is_programme_administrator(&state, &headers, peer.0 .0.as_ref()).await;

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let (cursor_at, cursor_id) = match decode_cursor(query.cursor.as_deref()) {
        Some((sort_at, id)) => (Some(sort_at), Some(id)),
        None => (None, None),
    };
    let status = if administrator {
        query
            .status
            .as_deref()
            .filter(|value| matches!(*value, "draft" | "active" | "archived"))
            .map(str::to_string)
    } else {
        Some("active".to_string())
    };

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            Option<String>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            i32,
            DateTime<Utc>,
        ),
    >(
        "SELECT id, slug, name, status, default_entity_type, published_at, archived_at,
                revision, COALESCE(published_at, created_at) AS sort_at
           FROM programme
          WHERE ($1::text IS NULL OR status = $1)
            AND ($2::timestamptz IS NULL
                 OR (COALESCE(published_at, created_at), id) < ($2::timestamptz, $3::uuid))
          ORDER BY COALESCE(published_at, created_at) DESC, id DESC
          LIMIT $4",
    )
    .bind(&status)
    .bind(cursor_at)
    .bind(cursor_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    // One row past the page is the pagination signal. Its key becomes the cursor; a page that
    // came back short has no next page, and a cursor pointing at nothing would earn the reader
    // an empty page and a second round trip.
    let has_next_page = rows.len() as i64 > limit;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize + 1));
    let mut next_cursor = None;
    for (
        index,
        (id, slug, name, status, default_entity_type, published_at, archived_at, revision, sort_at),
    ) in rows.into_iter().enumerate()
    {
        if index as i64 == limit {
            break;
        }
        if has_next_page && index as i64 == limit - 1 {
            next_cursor = Some(encode_cursor(sort_at, id));
        }
        items.push(ProgrammeView {
            id,
            slug,
            name,
            status,
            default_entity_type,
            entity_types: load_entity_types(&state.pool, id).await?,
            revision,
            published_at,
            archived_at,
        });
    }

    let mut response = Json(ProgrammePage { items, next_cursor }).into_response();
    // **Only the anonymous answer is cacheable.** An administrator's request may return
    // drafts and archived programmes, and `public` on that response lets a shared cache hand a
    // draft catalogue to the next caller. The first version set this header unconditionally.
    if !administrator {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("public, max-age=60"),
        );
    } else {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    Ok(response)
}

/// `GET /v1/programmes/{slug}`
async fn read_public_programme(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response, Problem> {
    let administrator = is_programme_administrator(&state, &headers, peer.0 .0.as_ref()).await;
    let programme = find_programme_by_slug(&state.pool, &slug, !administrator).await?;
    Ok(Json(programme).into_response())
}

/// `GET /v1/programmes/{slug}/content`
async fn list_public_content(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response, Problem> {
    let administrator = is_programme_administrator(&state, &headers, peer.0 .0.as_ref()).await;
    let programme = find_programme_by_slug(&state.pool, &slug, !administrator).await?;

    let rows = sqlx::query_as::<_, (Uuid, String, String, String, Option<DateTime<Utc>>, String)>(
        "SELECT id, kind, locale, status, published_at, body_markdown
           FROM programme_content
          WHERE programme_id = $1 AND ($2 OR status = 'published')
          ORDER BY kind, locale",
    )
    .bind(programme.id)
    .bind(administrator)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let items: Vec<ContentView> = rows
        .into_iter()
        .map(
            |(id, kind, locale, status, published_at, body_markdown)| ContentView {
                id,
                kind,
                locale,
                status,
                published_at,
                body_markdown,
            },
        )
        .collect();

    Ok(Json(serde_json::json!({ "items": items })).into_response())
}

/// `GET /v1/programmes/{slug}/content/{contentId}`
async fn read_public_content(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path((slug, content_id)): Path<(String, Uuid)>,
) -> Result<Response, Problem> {
    let administrator = is_programme_administrator(&state, &headers, peer.0 .0.as_ref()).await;
    let programme = find_programme_by_slug(&state.pool, &slug, !administrator).await?;

    let row = sqlx::query_as::<_, (Uuid, String, String, String, Option<DateTime<Utc>>, String)>(
        "SELECT id, kind, locale, status, published_at, body_markdown
           FROM programme_content
          WHERE id = $1 AND programme_id = $2 AND ($3 OR status = 'published')",
    )
    .bind(content_id)
    .bind(programme.id)
    .bind(administrator)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such content for that programme."))?;

    Ok(Json(ContentView {
        id: row.0,
        kind: row.1,
        locale: row.2,
        status: row.3,
        published_at: row.4,
        body_markdown: row.5,
    })
    .into_response())
}

/// `GET /v1/programmes/{slug}/policy`
async fn read_public_policy(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: axum::http::HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response, Problem> {
    let administrator = is_programme_administrator(&state, &headers, peer.0 .0.as_ref()).await;
    let programme = find_programme_by_slug(&state.pool, &slug, !administrator).await?;

    let row = sqlx::query_as::<_, (Uuid, i32, DateTime<Utc>, serde_json::Value)>(
        "SELECT id, version, published_at, rules
           FROM programme_policy_version
          WHERE programme_id = $1
          ORDER BY version DESC
          LIMIT 1",
    )
    .bind(programme.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        Problem::new(
            ProblemType::NotFound,
            "That programme has no published policy yet.",
        )
    })?;

    Ok(Json(PolicyVersionView {
        id: row.0,
        programme_id: programme.id,
        version: row.1,
        published_at: row.2,
        rules: row.3,
    })
    .into_response())
}

/// Whether the caller is an administrator with `programmes.manage`.
///
/// Optional on purpose: the same endpoint serves an anonymous participant and a console.
/// A credential that is present but invalid is treated as anonymous rather than as an
/// error — a public catalogue should not fail because a stale cookie was attached to it.
async fn is_programme_administrator(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    peer: Option<&std::net::SocketAddr>,
) -> bool {
    match principal_from(state, headers, peer).await {
        Ok(principal) => Authority { pool: &state.pool }
            .holds(principal.account_id, SCOPE_PROGRAMMES_MANAGE)
            .await
            .unwrap_or(false),
        Err(_) => false,
    }
}

// ── loaders ───────────────────────────────────────────────────────────────────

/// Loads one programme by id.
/// Emits `core.programme.updated.v1` carrying the programme's whole cached snapshot.
///
/// Called from the two transitions that change what a consumer caches without changing the
/// programme's lifecycle: a new policy version, and a replacement set of accepted categories
/// (ADR-0025). Both used to write nothing, so a consumer that had cached the rules or the
/// category list had no way to learn it was stale.
///
/// The snapshot is read *inside* the caller's transaction, so the event and the rows it
/// describes commit together or not at all — and `revision` is read from the row rather than
/// passed in, so the counter on the event is the counter in the database by construction.
/// The caller is responsible for the `revision = revision + 1`; this function cannot bump it
/// and emit an event about a bump that rolled back.
async fn enqueue_programme_updated(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    programme_id: Uuid,
) -> Result<(), Problem> {
    let snapshot = sqlx::query_as::<_, (String, String, String, i32, Vec<String>, i32)>(
        "SELECT p.slug,
                p.name,
                p.status,
                p.revision,
                COALESCE((SELECT array_agg(t.category_code ORDER BY t.category_code)
                            FROM programme_entity_type t
                           WHERE t.programme_id = p.id), '{}'::text[]),
                COALESCE((SELECT max(v.version)
                            FROM programme_policy_version v
                           WHERE v.programme_id = p.id), 0)
           FROM programme p
          WHERE p.id = $1",
    )
    .bind(programme_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(internal)?;

    outbox::enqueue(
        transaction,
        "core.programme.updated.v1",
        &format!("programme:{programme_id}"),
        serde_json::json!({
            "programmeId": programme_id,
            "slug": snapshot.0,
            "name": snapshot.1,
            "status": snapshot.2,
            "revision": snapshot.3,
            "entityTypeCodes": snapshot.4,
            "policyVersion": snapshot.5,
        }),
    )
    .await
    .map_err(outbox_problem)?;

    Ok(())
}

async fn load_programme(pool: &PgPool, programme_id: Uuid) -> Result<ProgrammeView, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            Option<String>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            i32,
        ),
    >(
        "SELECT id, slug, name, status, default_entity_type, published_at, archived_at, revision
           FROM programme WHERE id = $1",
    )
    .bind(programme_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No programme with that id."))?;

    Ok(ProgrammeView {
        id: row.0,
        slug: row.1,
        name: row.2,
        status: row.3,
        default_entity_type: row.4,
        entity_types: load_entity_types(pool, programme_id).await?,
        revision: row.7,
        published_at: row.5,
        archived_at: row.6,
    })
}

/// Loads one programme by slug, optionally refusing anything that is not active.
async fn find_programme_by_slug(
    pool: &PgPool,
    slug: &str,
    active_only: bool,
) -> Result<ProgrammeView, Problem> {
    let row = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM programme WHERE slug = $1 AND (NOT $2 OR status = 'active')",
    )
    .bind(slug)
    .bind(active_only)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such programme."))?;
    load_programme(pool, row.0).await
}

/// The programme's categories.
async fn load_entity_types(
    pool: &PgPool,
    programme_id: Uuid,
) -> Result<Vec<EntityTypeView>, Problem> {
    let rows = sqlx::query_as::<_, (String, String, serde_json::Value)>(
        "SELECT t.category_code, c.label, t.geometry_policy
           FROM programme_entity_type t
           JOIN category c ON c.code = t.category_code
          WHERE t.programme_id = $1
          ORDER BY t.category_code",
    )
    .bind(programme_id)
    .fetch_all(pool)
    .await
    .map_err(internal)?;

    Ok(rows
        .into_iter()
        .map(|(code, label, geometry_policy)| EntityTypeView {
            code,
            label,
            geometry_policy,
        })
        .collect())
}

/// One content row.
async fn load_content(pool: &PgPool, content_id: Uuid) -> Result<ContentView, Problem> {
    let row = sqlx::query_as::<_, (Uuid, String, String, String, Option<DateTime<Utc>>, String)>(
        "SELECT id, kind, locale, status, published_at, body_markdown
           FROM programme_content WHERE id = $1",
    )
    .bind(content_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No such content."))?;

    Ok(ContentView {
        id: row.0,
        kind: row.1,
        locale: row.2,
        status: row.3,
        published_at: row.4,
        body_markdown: row.5,
    })
}

/// One draft.
async fn load_draft(
    pool: &PgPool,
    programme_id: Uuid,
    draft_id: Uuid,
) -> Result<PolicyDraftView, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            i32,
            String,
            Option<Uuid>,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            serde_json::Value,
        ),
    >(
        "SELECT id, version, status, reviewer_id, created_at, decided_at, published_at, rules
           FROM programme_policy_draft
          WHERE id = $1 AND programme_id = $2",
    )
    .bind(draft_id)
    .bind(programme_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        Problem::new(
            ProblemType::NotFound,
            "No draft with that id on that programme.",
        )
    })?;

    Ok(PolicyDraftView {
        id: row.0,
        version: row.1,
        status: row.2,
        reviewer_id: row.3,
        created_at: row.4,
        decided_at: row.5,
        published_at: row.6,
        rules: row.7,
    })
}

/// Inserts a validated set of categories.
async fn insert_entity_types(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    programme_id: Uuid,
    entity_types: &[EntityTypeInput],
) -> Result<(), Problem> {
    for entity_type in entity_types {
        sqlx::query(
            "INSERT INTO programme_entity_type (programme_id, category_code, geometry_policy)
             VALUES ($1, $2, $3)
             ON CONFLICT (programme_id, category_code) DO UPDATE
                 SET geometry_policy = EXCLUDED.geometry_policy,
                     updated_at = now()",
        )
        .bind(programme_id)
        .bind(&entity_type.code)
        .bind(
            entity_type
                .geometry_policy
                .clone()
                .unwrap_or_else(|| serde_json::json!({})),
        )
        .execute(&mut **transaction)
        .await
        .map_err(internal)?;
    }
    Ok(())
}

fn validation(message: String) -> Problem {
    Problem::new(ProblemType::ValidationFailed, message)
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "a programme query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

fn outbox_problem(error: outbox::OutboxError) -> Problem {
    tracing::error!(%error, "writing a programme event failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slug_is_lowercase_words_with_single_hyphens() {
        for good in ["sota", "summits-on-the-air", "iota-2026"] {
            assert!(valid_slug(good), "{good}");
        }
        for bad in [
            "",
            "SOTA",
            "summits--on",
            "-sota",
            "sota-",
            "sota_2026",
            "sota on air",
        ] {
            assert!(!valid_slug(bad), "{bad} should be refused");
        }
    }

    #[test]
    fn a_category_code_is_lowercase_with_underscores() {
        for good in ["summit", "park_ref", "sota2026"] {
            assert!(valid_category_code(good), "{good}");
        }
        for bad in ["", "Summit", "park-ref", "park ref"] {
            assert!(!valid_category_code(bad), "{bad} should be refused");
        }
    }

    fn entity_type(code: &str) -> EntityTypeInput {
        EntityTypeInput {
            code: code.into(),
            _label: None,
            geometry_policy: None,
        }
    }

    #[test]
    fn a_programme_needs_at_least_one_category() {
        assert!(validate_entity_types(&[]).is_err());
        assert!(validate_entity_types(&[entity_type("summit")]).is_ok());
    }

    #[test]
    fn a_duplicate_category_is_refused() {
        let error = validate_entity_types(&[entity_type("summit"), entity_type("summit")])
            .expect_err("refused");
        assert!(error.contains("twice"), "{error}");
    }

    #[test]
    fn a_geometry_policy_must_name_known_geometry_types() {
        let mut with_policy = entity_type("summit");
        with_policy.geometry_policy = Some(serde_json::json!({ "allowed": ["Point"] }));
        assert!(validate_entity_types(&[with_policy.clone()]).is_ok());

        with_policy.geometry_policy = Some(serde_json::json!({ "allowed": ["Blob"] }));
        let error = validate_entity_types(&[with_policy]).expect_err("refused");
        assert!(error.contains("Blob"), "{error}");
    }

    #[test]
    fn a_cursor_round_trips_through_its_own_encoding() {
        // The regression this exists for: an RFC 3339 timestamp contains colons, so a cursor
        // split on the *first* one did not parse and the filter was silently dropped —
        // pagination restarted from the top on every page after the first.
        let sort_at = DateTime::parse_from_rfc3339("2026-11-30T09:12:34.567890Z")
            .expect("a timestamp")
            .with_timezone(&Utc);
        let id = Uuid::new_v4();

        let cursor = encode_cursor(sort_at, id);
        assert!(cursor.contains(':'), "the separator is a colon: {cursor}");
        assert_eq!(decode_cursor(Some(&cursor)), Some((sort_at, id)));
    }

    #[test]
    fn a_cursor_that_is_not_one_is_ignored_rather_than_refused() {
        // A stale or hand-edited link should show the first page, not an error.
        for nonsense in [
            "",
            "not-a-cursor",
            "2026-11-30T09:12:34Z",
            "x:y",
            "2026-11-30T09:12:34Z:not-a-uuid",
        ] {
            assert_eq!(decode_cursor(Some(nonsense)), None, "{nonsense:?}");
        }
        assert_eq!(decode_cursor(None), None);
    }

    #[test]
    fn an_empty_geometry_policy_is_refused() {
        let mut with_policy = entity_type("summit");
        with_policy.geometry_policy = Some(serde_json::json!({ "allowed": [] }));
        assert!(validate_entity_types(&[with_policy]).is_err());
    }
}
