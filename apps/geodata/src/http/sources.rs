//! Data sources: where a file came from, and what it is.
//!
//! A source is reference data, not an import: it says who publishes the data, under which
//! licence, and in what format, once. Every snapshot and every entity derived from it cites
//! the source, which is what makes attribution answerable years later — a catalogue that
//! cannot state where its data came from cannot be published.
//!
//! `licence` and `attribution` are therefore required, and the adapter and format are a
//! closed set: an import whose format nobody declared is a file the pipeline has to guess
//! at.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    body_problem, cursor_pair, encode_cursor, page_limit, require, AppState, PageQuery,
    SCOPE_IMPORT,
};
use crate::problem::{Problem, ProblemType};

/// The adapters `source.adapter` may name.
const ADAPTERS: [&str; 4] = ["PARKSERVE_US", "OSM", "GOVERNMENT_GIS", "MANUAL"];
/// The formats `source.default_format` may name: the contract's `format` enum.
const FORMATS: [&str; 8] = [
    "geojson",
    "wfs_geojson",
    "arcgis",
    "kml",
    "gpx",
    "shapefile_zip",
    "osm_pbf",
    "csv_wkt",
];

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/admin/sources", get(list_sources).post(create_source))
        .route(
            "/v1/admin/sources/{source_id}",
            axum::routing::patch(update_source),
        )
}

/// A source, as a client sees it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceView {
    /// The source.
    pub id: Uuid,
    /// Its name, unique.
    pub name: String,
    /// The adapter that knows how to read it.
    pub adapter: String,
    /// The format its files are in.
    pub default_format: String,
    /// The licence the data is published under.
    pub licence: String,
    /// Who to credit.
    pub attribution: String,
    /// Where the data lives upstream.
    pub homepage: Option<String>,
    /// The category its records default to when the file names none.
    pub default_category: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSource {
    name: String,
    adapter: String,
    default_format: String,
    licence: String,
    attribution: String,
    #[serde(default)]
    homepage: Option<String>,
    /// Required in practice for a format with no category field (KML, GPX, shapefile, PBF):
    /// without it every candidate is refused for having no category.
    #[serde(default)]
    default_category: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSource {
    name: Option<String>,
    licence: Option<String>,
    attribution: Option<String>,
    homepage: Option<String>,
    default_format: Option<String>,
    default_category: Option<String>,
}

/// `GET /v1/admin/sources`
async fn list_sources(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let limit = page_limit(&query);
    let (cursor_at, cursor_id) = cursor_pair(query.cursor.as_deref());

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT id, name, adapter, default_format, licence, attribution, homepage,
                default_category, created_at
           FROM source
          WHERE ($1::timestamptz IS NULL OR (created_at, id) > ($1, $2))
          ORDER BY created_at, id
          LIMIT $3",
    )
    .bind(cursor_at)
    .bind(cursor_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let has_next = rows.len() as i64 > limit;
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut items = Vec::new();
    let mut next_cursor = None;
    for (
        index,
        (
            id,
            name,
            adapter,
            default_format,
            licence,
            attribution,
            homepage,
            default_category,
            created_at,
        ),
    ) in rows.into_iter().enumerate()
    {
        if index == keep {
            break;
        }
        items.push(SourceView {
            id,
            name,
            adapter,
            default_format,
            licence,
            attribution,
            homepage,
            default_category,
        });
        if index + 1 == keep && has_next {
            next_cursor = Some(encode_cursor(created_at, id));
        }
    }

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `POST /v1/admin/sources`
async fn create_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<CreateSource>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;

    validate(
        &body.name,
        &body.adapter,
        &body.default_format,
        &body.licence,
        &body.attribution,
    )
    .map_err(|message| Problem::new(ProblemType::ValidationFailed, message))?;

    let id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO source
             (id, name, adapter, default_format, licence, attribution, homepage, default_category)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(id)
    .bind(body.name.trim())
    .bind(&body.adapter)
    .bind(&body.default_format)
    .bind(body.licence.trim())
    .bind(body.attribution.trim())
    .bind(
        body.homepage
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty()),
    )
    .bind(
        body.default_category
            .as_deref()
            .map(|code| code.trim().to_ascii_lowercase())
            .filter(|code| !code.is_empty()),
    )
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    if inserted.rows_affected() == 0 {
        return Err(Problem::new(
            ProblemType::Conflict,
            "A source with that name already exists. A name is how a source is cited, so it is unique.",
        ));
    }

    Ok((
        axum::http::StatusCode::CREATED,
        Json(load(&state, id).await?),
    )
        .into_response())
}

/// `PATCH /v1/admin/sources/{sourceId}`
///
/// The adapter and the format are not editable: snapshots already cite the source as it
/// was, and changing what its bytes are would rewrite what an earlier import read. A
/// different format is a different source.
async fn update_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(source_id): Path<Uuid>,
    body: Result<Json<UpdateSource>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;
    load(&state, source_id).await?;

    if let Some(format) = &body.default_format {
        if !FORMATS.contains(&format.as_str()) {
            return Err(Problem::new(
                ProblemType::ValidationFailed,
                format!(
                    "{format:?} is not a format; use one of {}.",
                    FORMATS.join(", ")
                ),
            ));
        }
        return Err(Problem::new(
            ProblemType::Conflict,
            "A source's format is not editable: snapshots already cite the source as it was. Create a source for the new format.",
        ));
    }

    sqlx::query(
        "UPDATE source
            SET name = COALESCE($2, name),
                licence = COALESCE($3, licence),
                attribution = COALESCE($4, attribution),
                homepage = COALESCE($5, homepage),
                default_category = COALESCE($6, default_category),
                updated_at = now()
          WHERE id = $1",
    )
    .bind(source_id)
    .bind(body.name.as_deref().map(str::trim))
    .bind(body.licence.as_deref().map(str::trim))
    .bind(body.attribution.as_deref().map(str::trim))
    .bind(body.homepage.as_deref().map(str::trim))
    .bind(
        body.default_category
            .as_deref()
            .map(|code| code.trim().to_ascii_lowercase())
            .filter(|code| !code.is_empty()),
    )
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    Ok(Json(load(&state, source_id).await?).into_response())
}

async fn load(state: &AppState, source_id: Uuid) -> Result<SourceView, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
        ),
    >(
        "SELECT id, name, adapter, default_format, licence, attribution, homepage,
                default_category
           FROM source WHERE id = $1",
    )
    .bind(source_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No data source with that id."))?;

    Ok(SourceView {
        id: row.0,
        name: row.1,
        adapter: row.2,
        default_format: row.3,
        licence: row.4,
        attribution: row.5,
        homepage: row.6,
        default_category: row.7,
    })
}

fn validate(
    name: &str,
    adapter: &str,
    format: &str,
    licence: &str,
    attribution: &str,
) -> Result<(), String> {
    if name.trim().chars().count() < 2 || name.trim().chars().count() > 120 {
        return Err("A source name must be between 2 and 120 characters.".to_string());
    }
    if !ADAPTERS.contains(&adapter) {
        return Err(format!(
            "{adapter:?} is not an adapter; use one of {}.",
            ADAPTERS.join(", ")
        ));
    }
    if !FORMATS.contains(&format) {
        return Err(format!(
            "{format:?} is not a format; use one of {}.",
            FORMATS.join(", ")
        ));
    }
    if licence.trim().is_empty() {
        return Err(
            "A source needs a licence: an entity derived from it inherits the terms it may be redistributed under."
                .to_string(),
        );
    }
    if attribution.trim().is_empty() {
        return Err(
            "A source needs an attribution line: the catalogue has to say who to credit."
                .to_string(),
        );
    }
    Ok(())
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "a source query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}
