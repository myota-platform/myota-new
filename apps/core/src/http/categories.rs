//! The category vocabulary: every code a programme may accept, in one place.
//!
//! A code is a **join key across two services**. `geodata.entity_category.category_code`
//! is validated against the codes a programme accepts in `myota_core`, so the set of legal
//! codes has to be knowable rather than implicit in whatever was typed into a programme.
//! Before this module, `summit` could be "Summit" in one programme and "SOTA summit" in
//! another and nothing noticed — and a typo (`sumit`) was simply a second vocabulary word.
//!
//! ## What a code may not do
//!
//! It may not be deleted or renamed. Entities, programmes and awards cite it, and a code
//! that disappears from under them takes the history with it. Retirement stops new use and
//! keeps every existing reference rendering; that is the only terminal transition here.
//!
//! ## Where the label lives
//!
//! Here, once. A programme's `programme_entity_type` row keeps the code and its own
//! geometry policy — a summit is a point in one programme and an area in another — and
//! serves the catalogue's label rather than a copy of it.

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::audit::{self, event};
use crate::http::{body_problem, principal_from, require_scope, AppState};
use crate::problem::{Problem, ProblemType};

/// Programme configuration is what a category is, so the same scope governs both.
const SCOPE_PROGRAMMES_MANAGE: &str = "programmes.manage";

/// The geometry types a category may accept. A closed set: it mirrors the PostGIS
/// geometry classes the import pipeline can store, and an unknown name here would be a
/// policy that never matches anything.
const GEOMETRY_TYPES: [&str; 6] = [
    "Point",
    "LineString",
    "Polygon",
    "MultiPoint",
    "MultiLineString",
    "MultiPolygon",
];

/// The longest code we accept. Long enough to be descriptive, short enough to remain a
/// readable key in a URL and in an entity row.
const MAX_CODE_LENGTH: usize = 48;
const MAX_LABEL_LENGTH: usize = 80;
const MAX_DESCRIPTION_LENGTH: usize = 2000;

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/admin/categories",
            get(list_categories).post(create_category),
        )
        .route(
            "/v1/admin/categories/{code}",
            axum::routing::patch(update_category),
        )
        .route("/v1/admin/categories/{code}/retire", post(retire_category))
        .route("/v1/categories", get(list_public_categories))
}

// ── shapes ────────────────────────────────────────────────────────────────────

/// One catalogue entry, as a client sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryView {
    /// Immutable. A key in this database and in `myota_geo`.
    pub code: String,
    /// What a person calls it. Defined once, here.
    pub label: String,
    /// What it means, for the person choosing between two similar codes.
    pub description: String,
    /// `active` or `retired`.
    pub status: String,
    /// The geometry it accepts by default. A programme may override it.
    pub default_geometry_policy: serde_json::Value,
    /// How many programmes accept the code, retired included.
    pub programmes: i64,
}

/// The body of `POST /v1/admin/categories`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCategory {
    code: String,
    label: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    default_geometry_policy: Option<serde_json::Value>,
}

/// The body of `PATCH /v1/admin/categories/{code}`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCategory {
    label: Option<String>,
    description: Option<String>,
    default_geometry_policy: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct CategoryQuery {
    cursor: Option<String>,
    limit: Option<i64>,
    status: Option<String>,
}

// ── the administrator surface ─────────────────────────────────────────────────

/// `GET /v1/admin/categories`
///
/// Keyset pagination on `code`, ascending. A code is unique and immutable, so the key is
/// stable under every write this table allows — a rename changes the label, not the sort
/// position, and there is no insert "before" a reader that a later page needs to include.
async fn list_categories(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Query(query): Query<CategoryQuery>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let status = query
        .status
        .as_deref()
        .filter(|value| matches!(*value, "active" | "retired"))
        .map(str::to_string);

    let rows = sqlx::query_as::<_, (String, String, String, String, serde_json::Value, i64)>(
        "SELECT c.code, c.label, c.description, c.status, c.default_geometry_policy,
                (SELECT count(*) FROM programme_entity_type t
                  WHERE t.category_code = c.code) AS programmes
           FROM category c
          WHERE ($1::text IS NULL OR c.status = $1)
            AND ($2::text IS NULL OR c.code > $2)
          ORDER BY c.code
          LIMIT $3",
    )
    .bind(&status)
    .bind(query.cursor.as_deref())
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    // One row past the page is the pagination signal; its code becomes the next cursor.
    // The code of the *last item served* is the cursor, not the extra row's: the extra row
    // is the first item of the next page, and using it would skip that item.
    let has_next = rows.len() as i64 > limit;
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    let next_cursor = if has_next {
        rows.get(keep - 1).map(|row| row.0.clone())
    } else {
        None
    };
    let items: Vec<CategoryView> = rows
        .into_iter()
        .take(keep)
        .map(
            |(code, label, description, status, default_geometry_policy, programmes)| {
                CategoryView {
                    code,
                    label,
                    description,
                    status,
                    default_geometry_policy,
                    programmes,
                }
            },
        )
        .collect();

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `POST /v1/admin/categories`
async fn create_category(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    body: Result<Json<CreateCategory>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let Json(body) = body.map_err(body_problem)?;
    let code = body.code.trim().to_lowercase();
    validate_code(&code).map_err(validation)?;
    let label = validate_label(&body.label).map_err(validation)?;
    let description = validate_description(&body.description).map_err(validation)?;
    let policy =
        validate_geometry_policy(body.default_geometry_policy.as_ref()).map_err(validation)?;

    let existing: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM category WHERE code = $1)")
            .bind(&code)
            .fetch_one(&state.pool)
            .await
            .map_err(internal)?;
    if existing {
        // Active or retired, the answer is the same: a code is a key, and re-introducing
        // a retired one is a decision about the code rather than a second insert.
        return Err(Problem::new(
            ProblemType::Conflict,
            format!("`{code}` already exists in the category catalogue."),
        ));
    }

    sqlx::query(
        "INSERT INTO category (code, label, description, default_geometry_policy)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(&code)
    .bind(&label)
    .bind(&description)
    .bind(&policy)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::CATEGORY_CREATED,
        serde_json::json!({
            "actorId": principal.account_id,
            "code": code,
            "label": label,
        }),
    )
    .await;

    Ok((
        axum::http::StatusCode::CREATED,
        Json(load_category(&state.pool, &code).await?),
    )
        .into_response())
}

/// `PATCH /v1/admin/categories/{code}`
async fn update_category(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Path(code): Path<String>,
    body: Result<Json<UpdateCategory>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let Json(body) = body.map_err(body_problem)?;
    let current = load_category(&state.pool, &code).await?;

    let label = match &body.label {
        Some(label) => Some(validate_label(label).map_err(validation)?),
        None => None,
    };
    let description = match &body.description {
        Some(description) => Some(validate_description(description).map_err(validation)?),
        None => None,
    };
    let policy = match body.default_geometry_policy.as_ref() {
        Some(policy) => Some(validate_geometry_policy(Some(policy)).map_err(validation)?),
        None => None,
    };

    sqlx::query(
        "UPDATE category
            SET label = COALESCE($2, label),
                description = COALESCE($3, description),
                default_geometry_policy = COALESCE($4, default_geometry_policy),
                updated_at = now()
          WHERE code = $1",
    )
    .bind(&current.code)
    .bind(label.as_deref())
    .bind(description.as_deref())
    .bind(policy.as_ref())
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    // A label change is a vocabulary change: every programme serving the old name now
    // serves the new one, which is the point of one label in one place.
    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::CATEGORY_UPDATED,
        serde_json::json!({
            "actorId": principal.account_id,
            "code": current.code,
            "before": { "label": current.label, "description": current.description },
            "after": { "label": label, "description": description },
        }),
    )
    .await;

    Ok(Json(load_category(&state.pool, &current.code).await?).into_response())
}

/// `POST /v1/admin/categories/{code}/retire`
async fn retire_category(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_PROGRAMMES_MANAGE).await?;

    let current = load_category(&state.pool, &code).await?;
    if current.status == "retired" {
        // Idempotent, per the contract: the answer is the same row.
        return Ok(Json(current).into_response());
    }

    // Refused while an *active* programme accepts it. A live programme's next import
    // would fail with a code nobody can fix from the categories screen, and the remedy —
    // archive or re-categorise the programme — is the programme screen's business.
    let accepted_by = sqlx::query_as::<_, (String,)>(
        "SELECT p.name
           FROM programme_entity_type t
           JOIN programme p ON p.id = t.programme_id
          WHERE t.category_code = $1 AND p.status = 'active'
          ORDER BY p.name",
    )
    .bind(&current.code)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    if !accepted_by.is_empty() {
        let names: Vec<&str> = accepted_by.iter().map(|(name,)| name.as_str()).collect();
        let named = names.join(", ");
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "`{}` is accepted by an active programme: {named}. Archive or re-categorise it before retiring the category.",
                current.code
            ),
        ));
    }

    sqlx::query("UPDATE category SET status = 'retired', updated_at = now() WHERE code = $1")
        .bind(&current.code)
        .execute(&state.pool)
        .await
        .map_err(internal)?;

    audit::record(
        &state.pool,
        Some(principal.account_id),
        event::CATEGORY_RETIRED,
        serde_json::json!({ "actorId": principal.account_id, "code": current.code }),
    )
    .await;

    Ok(Json(load_category(&state.pool, &current.code).await?).into_response())
}

// ── the public surface ────────────────────────────────────────────────────────

/// `GET /v1/categories`
///
/// Active codes only, and cacheable: it is reference data, the same answer for everybody,
/// and it changes when an administrator decides something — not per request.
async fn list_public_categories(State(state): State<AppState>) -> Result<Response, Problem> {
    let rows = sqlx::query_as::<_, (String, String, String, serde_json::Value, i64)>(
        "SELECT c.code, c.label, c.description, c.default_geometry_policy,
                (SELECT count(*) FROM programme_entity_type t
                  WHERE t.category_code = c.code) AS programmes
           FROM category c
          WHERE c.status = 'active'
          ORDER BY c.code",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let items: Vec<CategoryView> = rows
        .into_iter()
        .map(
            |(code, label, description, default_geometry_policy, programmes)| CategoryView {
                code,
                label,
                description,
                status: "active".to_string(),
                default_geometry_policy,
                programmes,
            },
        )
        .collect();

    let mut response = Json(serde_json::json!({ "items": items })).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    Ok(response)
}

// ── shared with the programme handlers ────────────────────────────────────────

/// Refuses a programme that accepts a code the catalogue does not offer.
///
/// Called by `POST /v1/admin/programmes` and `PUT …/entity-types`. The refusal names the
/// code: a console that shows "a category is not in the catalogue" makes the operator
/// hunt for which one, and the catalogue is one screen away.
pub(crate) async fn ensure_categories_are_acceptable(
    pool: &sqlx::PgPool,
    codes: &[String],
) -> Result<(), Problem> {
    if codes.is_empty() {
        return Ok(());
    }
    let rows = sqlx::query_as::<_, (String, String)>(
        "SELECT code, status FROM category WHERE code = ANY($1)",
    )
    .bind(codes)
    .fetch_all(pool)
    .await
    .map_err(internal)?;

    let known: std::collections::HashMap<String, String> = rows.into_iter().collect();
    for code in codes {
        match known.get(code) {
            None => {
                return Err(Problem::new(
                    ProblemType::Conflict,
                    format!(
                        "`{code}` is not in the category catalogue. Choose a category from the catalogue, or add the code there first."
                    ),
                ));
            }
            Some(status) if status == "retired" => {
                return Err(Problem::new(
                    ProblemType::Conflict,
                    format!(
                        "`{code}` has been retired and cannot be accepted by a programme. Choose an active category, or introduce a new code."
                    ),
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// Loads one catalogue entry, or 404.
pub(crate) async fn load_category(
    pool: &sqlx::PgPool,
    code: &str,
) -> Result<CategoryView, Problem> {
    let row = sqlx::query_as::<_, (String, String, String, String, serde_json::Value, i64)>(
        "SELECT c.code, c.label, c.description, c.status, c.default_geometry_policy,
                (SELECT count(*) FROM programme_entity_type t
                  WHERE t.category_code = c.code) AS programmes
           FROM category c
          WHERE c.code = $1",
    )
    .bind(code)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        Problem::new(
            ProblemType::NotFound,
            format!("No category with the code `{code}`."),
        )
    })?;

    Ok(CategoryView {
        code: row.0,
        label: row.1,
        description: row.2,
        status: row.3,
        default_geometry_policy: row.4,
        programmes: row.5,
    })
}

// ── validation ────────────────────────────────────────────────────────────────

fn validate_code(code: &str) -> Result<(), String> {
    if code.is_empty() || code.len() > MAX_CODE_LENGTH {
        return Err(format!(
            "A category code must be 1 to {MAX_CODE_LENGTH} characters."
        ));
    }
    if !code.chars().all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
    }) || code.starts_with('_')
    {
        return Err(
            "A category code is lowercase letters, digits and underscores, and does not start with an underscore."
                .to_string(),
        );
    }
    Ok(())
}

fn validate_label(label: &str) -> Result<String, String> {
    let label = label.trim();
    let length = label.chars().count();
    if !(2..=MAX_LABEL_LENGTH).contains(&length) {
        return Err(format!(
            "A category label must be between 2 and {MAX_LABEL_LENGTH} characters."
        ));
    }
    Ok(label.to_string())
}

fn validate_description(description: &str) -> Result<String, String> {
    let description = description.trim();
    if description.chars().count() > MAX_DESCRIPTION_LENGTH {
        return Err(format!(
            "A category description must be at most {MAX_DESCRIPTION_LENGTH} characters."
        ));
    }
    Ok(description.to_string())
}

/// Accepts `{}` (no default policy) or `{"allowed": [...]}` over the closed geometry set.
fn validate_geometry_policy(
    policy: Option<&serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let Some(policy) = policy else {
        return Ok(serde_json::json!({}));
    };
    if policy.is_null() {
        return Ok(serde_json::json!({}));
    }
    let Some(object) = policy.as_object() else {
        return Err("defaultGeometryPolicy must be an object with an `allowed` array.".to_string());
    };
    if object.is_empty() {
        return Ok(serde_json::json!({}));
    }
    let Some(allowed) = object.get("allowed").and_then(|value| value.as_array()) else {
        return Err("defaultGeometryPolicy must be an object with an `allowed` array.".to_string());
    };
    if allowed.is_empty() {
        return Err(
            "defaultGeometryPolicy.allowed must name at least one geometry type.".to_string(),
        );
    }
    for geometry in allowed {
        let Some(name) = geometry.as_str() else {
            return Err("defaultGeometryPolicy.allowed must hold strings.".to_string());
        };
        if !GEOMETRY_TYPES.contains(&name) {
            return Err(format!(
                "{name:?} is not a geometry type; use one of {}.",
                GEOMETRY_TYPES.join(", ")
            ));
        }
    }
    Ok(serde_json::json!({ "allowed": allowed }))
}

fn validation(message: String) -> Problem {
    Problem::new(ProblemType::ValidationFailed, message)
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "a category query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}
