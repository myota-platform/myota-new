//! The catalogue's public reads, the vector tiles, and the one terminal transition.
//!
//! ## What is public, and what is not
//!
//! `GET /v1/entities` and `GET /v1/entities/{id}` are anonymous **for published entities**.
//! A draft or an entity under review answers `404` — not `403` — to a caller who is not an
//! administrator, because "this exists but you may not see it" is itself information about a
//! catalogue that has not been announced. An administrator may list other statuses by passing
//! `?status=`, which needs `geodata.review`; asking without it is refused rather than
//! silently downgraded to published.
//!
//! ## Why the list carries no geometry
//!
//! A map viewport of two hundred places should not be two hundred polygons. The list returns
//! the centroid, which is enough to place a marker; the polygon is one request away. Tiles are
//! how the map draws shapes at every zoom, and `ST_AsMVT` means there is no tile server to run.
//!
//! ## Determinism
//!
//! A tile is cached by URL and by `ETag`, so the same `z/x/y` must produce the same bytes
//! twice. The query orders by `id` before aggregating: `ST_AsMVT` writes features in the order
//! it is given them, and an unordered scan would produce a different ETag on every request.

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{require, AppState, SCOPE_REVIEW};
use crate::problem::{Problem, ProblemType};

/// The tile extent `ST_AsMVT` is asked for, in the vector tile specification's units.
const TILE_EXTENT: i32 = 4096;

/// The largest zoom this endpoint answers. Beyond it a tile holds a single point, and
/// accepting `z=30` from a client is a way to make the database tile the whole planet.
const MAX_ZOOM: u32 = 22;

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/entities", get(list_entities))
        .route("/v1/entities/{entity_id}", get(read_entity))
        .route("/v1/entities/{entity_id}/retire", post(retire_entity))
        // The contract's path is `/v1/tiles/{z}/{x}/{y}.mvt`. The suffix is parsed in the
        // handler: a router that matched `{y}.mvt` would need a grammar the framework does
        // not have, and "one parameter plus a literal" is exactly the request the gateway
        // forwards unchanged.
        .route("/v1/tiles/{z}/{x}/{file}", get(read_tile))
}

// ── list ─────────────────────────────────────────────────────────────────────

/// The list's query string.
#[derive(Debug, Deserialize, Default)]
struct EntityQuery {
    cursor: Option<String>,
    limit: Option<i64>,
    programme: Option<String>,
    category: Option<String>,
    status: Option<String>,
    bbox: Option<String>,
    q: Option<String>,
}

/// One row of the list query, before it becomes JSON.
#[derive(Debug, sqlx::FromRow)]
struct EntityRow {
    id: Uuid,
    programme_id: Uuid,
    entity_type_code: String,
    name: String,
    slug: String,
    status: String,
    centroid: Option<Value>,
    revision: i32,
    updated_at: DateTime<Utc>,
    under_review: bool,
}

/// `GET /v1/entities`
async fn list_entities(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<EntityQuery>,
) -> Result<Response, Problem> {
    let status = match query.status.as_deref() {
        None | Some("") => "published".to_string(),
        Some(value @ ("draft" | "in_review" | "published" | "retired")) => value.to_string(),
        Some(other) => {
            return Err(validation(format!(
                "`status` is {other:?}; use draft, in_review, published or retired."
            )))
        }
    };

    let programme = match query.programme.as_deref().filter(|slug| !slug.is_empty()) {
        None => None,
        Some(slug) => state
            .programmes
            .id_for_slug(slug)
            .await
            .map_err(programmes_unavailable)?,
    };

    // An administrator may ask about unpublished rows; everybody else gets the published
    // catalogue. Refused rather than downgraded: a filter that silently does something other
    // than what it says is worse than a refusal.
    if status != "published" {
        require(&state, &headers, SCOPE_REVIEW, programme).await?;
    } else if programme.is_none()
        && query
            .programme
            .as_deref()
            .is_some_and(|slug| !slug.is_empty())
    {
        // The slug named a programme that does not exist. An empty page is the honest answer
        // — "no published entities for that programme" — and it is also what a client with a
        // stale slug needs to see, rather than a 500 about an unresolvable name.
        return Ok(Json(json!({ "items": [], "nextCursor": null })).into_response());
    }

    let bbox = match query.bbox.as_deref().filter(|value| !value.is_empty()) {
        None => None,
        Some(raw) => Some(parse_bbox(raw)?),
    };

    let q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(128).collect::<String>());

    let category = query
        .category
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let (cursor_name, cursor_id) = decode_cursor(query.cursor.as_deref());

    // One row more than the page, so "is there a next page" is answered without a count.
    let rows: Vec<EntityRow> = sqlx::query_as(
        "SELECT e.id, e.programme_id, e.entity_type_code, e.name, e.slug, e.status,
                ST_AsGeoJSON(e.centroid)::jsonb AS centroid,
                e.revision, e.updated_at,
                COALESCE((SELECT r.decision FROM entity_review r
                           WHERE r.entity_id = e.id
                           ORDER BY r.decided_at DESC LIMIT 1) = 'needs_info', false)
                    AS under_review
           FROM entity e
          WHERE e.status = $1
            AND ($2::uuid IS NULL OR e.programme_id = $2)
            AND ($3::text IS NULL OR EXISTS (
                  SELECT 1 FROM entity_category c
                   WHERE c.entity_id = e.id AND c.category_code = $3))
            AND ($4::text IS NULL OR e.name ILIKE '%' || $4 || '%'
                                  OR e.slug ILIKE '%' || $4 || '%')
            AND ($5::text IS NULL OR e.geom && ST_GeomFromText($5, 4326))
            AND ($6::text IS NULL OR (e.name, e.id) > ($6::text, $7::uuid))
          ORDER BY e.name, e.id
          LIMIT $8",
    )
    .bind(&status)
    .bind(programme)
    .bind(category)
    .bind(q.as_deref())
    .bind(bbox.as_deref())
    .bind(cursor_name.as_deref())
    .bind(cursor_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<Value> = rows.iter().map(row_summary).collect();
    let next_cursor = if rows.len() as i64 > limit {
        items.truncate(limit as usize);
        rows.get(limit as usize - 1)
            .map(|last| encode_cursor(&last.name, last.id))
    } else {
        None
    };

    Ok(Json(json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// One entity as a list sees it: no geometry, by design.
fn row_summary(row: &EntityRow) -> Value {
    json!({
        "id": row.id,
        "programmeId": row.programme_id,
        "entityTypeCode": row.entity_type_code,
        "name": row.name,
        "slug": row.slug,
        "status": row.status,
        "centroid": row.centroid,
        "revision": row.revision,
        "updatedAt": row.updated_at,
        "underReview": row.under_review,
    })
}

// ── read ─────────────────────────────────────────────────────────────────────

/// One row of the detail query.
#[derive(Debug, sqlx::FromRow)]
struct EntityDetailRow {
    id: Uuid,
    programme_id: Uuid,
    entity_type_code: String,
    name: String,
    slug: String,
    status: String,
    centroid: Option<Value>,
    geometry: Option<Value>,
    elevation_metres: Option<f64>,
    revision: i32,
    updated_at: DateTime<Utc>,
    published_at: Option<DateTime<Utc>>,
    under_review: bool,
}

/// `GET /v1/entities/{entityId}`
async fn read_entity(
    State(state): State<AppState>,
    Path(entity_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let row: Option<EntityDetailRow> = sqlx::query_as(
        "SELECT e.id, e.programme_id, e.entity_type_code, e.name, e.slug, e.status,
                ST_AsGeoJSON(e.centroid)::jsonb AS centroid,
                ST_AsGeoJSON(e.geom)::jsonb AS geometry,
                e.elevation_metres::float8 AS elevation_metres,
                e.revision, e.updated_at, e.published_at,
                COALESCE((SELECT r.decision FROM entity_review r
                           WHERE r.entity_id = e.id
                           ORDER BY r.decided_at DESC LIMIT 1) = 'needs_info', false)
                    AS under_review
           FROM entity e
          WHERE e.id = $1 AND e.status = 'published'",
    )
    .bind(entity_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?;

    // A draft and an entity that never existed answer the same sentence, so the endpoint
    // cannot be used to discover what is being prepared.
    let Some(row) = row else {
        return Err(Problem::new(
            ProblemType::NotFound,
            "No entity with that id.",
        ));
    };

    let categories: Vec<(String, bool)> = sqlx::query_as(
        "SELECT category_code, is_primary FROM entity_category
          WHERE entity_id = $1 ORDER BY is_primary DESC, category_code",
    )
    .bind(entity_id)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let attachments: Vec<(Uuid, String, String, i64, Option<String>, String)> = sqlx::query_as(
        "SELECT id, kind, media_type, size_bytes, checksum, object_key
           FROM entity_attachment
          WHERE entity_id = $1 AND confirmed_at IS NOT NULL
          ORDER BY created_at",
    )
    .bind(entity_id)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let detail = json!({
        "id": row.id,
        "programmeId": row.programme_id,
        "entityTypeCode": row.entity_type_code,
        "name": row.name,
        "slug": row.slug,
        "status": row.status,
        "centroid": row.centroid,
        "geometry": row.geometry,
        "elevationMetres": row.elevation_metres,
        "revision": row.revision,
        "categories": categories
            .into_iter()
            .map(|(code, primary)| json!({ "code": code, "primary": primary }))
            .collect::<Vec<_>>(),
        "publishedAt": row.published_at,
        "updatedAt": row.updated_at,
        "underReview": row.under_review,
        "attachments": attachments
            .into_iter()
            .map(|(id, kind, media_type, size_bytes, checksum, object_key)| json!({
                "id": id,
                "kind": kind,
                "mediaType": media_type,
                "sizeBytes": size_bytes,
                "checksumSha256": checksum,
                "objectKey": object_key,
            }))
            .collect::<Vec<_>>(),
    });

    Ok(Json(detail).into_response())
}

// ── tiles ────────────────────────────────────────────────────────────────────

/// `GET /v1/tiles/{z}/{x}/{y}.mvt`
async fn read_tile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((zoom, x, file)): Path<(u32, u32, String)>,
) -> Result<Response, Problem> {
    let Some(raw_y) = file.strip_suffix(".mvt") else {
        return Err(Problem::new(
            ProblemType::NotFound,
            "Tiles are served as `.mvt`.",
        ));
    };
    let y: u32 = raw_y
        .parse()
        .map_err(|_| validation(format!("{raw_y:?} is not a tile row.")))?;

    if zoom > MAX_ZOOM {
        return Err(validation(format!(
            "Zoom {zoom} is beyond the {MAX_ZOOM} this service serves."
        )));
    }
    let span = 1u64 << zoom;
    if u64::from(x) >= span || u64::from(y) >= span {
        return Err(validation(format!(
            "At zoom {zoom} the valid x and y are 0 to {}.",
            span - 1
        )));
    }

    // The one query that matters. `ST_TileEnvelope` builds the tile's bounds in Web Mercator,
    // the `&&` is answered by the GiST index on the geometry in WGS 84, and `ST_AsMVTGeom`
    // clips and quantises into the tile's coordinate space.
    let tile: Option<Vec<u8>> = sqlx::query_scalar(
        "WITH bounds AS (SELECT ST_TileEnvelope($1::int, $2::int, $3::int) AS geom),
              features AS (
                SELECT ST_AsMVTGeom(ST_Transform(e.geom, 3857), b.geom, $4::int, 64, true) AS geom,
                       e.id::text           AS id,
                       e.name               AS name,
                       e.slug               AS slug,
                       e.entity_type_code   AS kind
                  FROM entity e, bounds b
                 WHERE e.status = 'published'
                   AND e.geom IS NOT NULL
                   AND e.geom && ST_Transform(b.geom, 4326)
                 ORDER BY e.id
              )
         SELECT ST_AsMVT(features.*, 'entities', $4::int, 'geom') FROM features",
    )
    .bind(zoom as i32)
    .bind(x as i32)
    .bind(y as i32)
    .bind(TILE_EXTENT)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    let body = tile.unwrap_or_default();

    // A strong validator: the hash of exactly the bytes this response carries, so a client
    // that sends it back can be answered `304` without the database being asked again.
    let etag = format!("\"{}\"", hex(&Sha256::digest(&body)));
    if let Some(supplied) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    {
        if supplied.split(',').any(|tag| tag.trim() == etag) {
            return Ok(not_modified(&etag));
        }
    }

    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/vnd.mapbox-vector-tile")],
        body,
    )
        .into_response();
    let outgoing = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        outgoing.insert(header::ETAG, value);
    }
    outgoing.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    Ok(response)
}

/// A `304` that carries the validator and the cache lifetime, and no body.
fn not_modified(etag: &str) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    let outgoing = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(etag) {
        outgoing.insert(header::ETAG, value);
    }
    outgoing.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    response
}

// ── retire (A8) ─────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
struct RetireRequest {
    #[serde(default)]
    reason: Option<String>,
}

/// `POST /v1/entities/{entityId}/retire`
///
/// Soft retirement, never deletion: a place that has been activated is somebody's history,
/// and the name and elevation were captured at activation start precisely so that retiring
/// it does not rewrite anyone's log.
async fn retire_entity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entity_id): Path<Uuid>,
    body: axum::body::Bytes,
) -> Result<Response, Problem> {
    let requested: RetireRequest = super::optional_body(body)?;
    let programme: Option<Uuid> =
        sqlx::query_scalar("SELECT programme_id FROM entity WHERE id = $1")
            .bind(entity_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(internal)?;

    let Some(programme) = programme else {
        return Err(Problem::new(
            ProblemType::NotFound,
            "No entity with that id.",
        ));
    };
    require(&state, &headers, SCOPE_REVIEW, Some(programme)).await?;

    let reason = requested
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    // Idempotent, and checked before the write: retiring a retired entity republishes no
    // event, because the fact did not change and `activity` has already been told.
    let current: String = sqlx::query_scalar("SELECT status FROM entity WHERE id = $1")
        .bind(entity_id)
        .fetch_one(&state.pool)
        .await
        .map_err(internal)?;
    if current == "retired" {
        return Ok(Json(summary(&state, entity_id).await?).into_response());
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    let retired_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE entity
            SET status = 'retired', retired_at = now(),
                revision = revision + 1, updated_at = now()
          WHERE id = $1
          RETURNING retired_at",
    )
    .bind(entity_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(internal)?;
    sqlx::query(
        "INSERT INTO geodata_audit_event (id, entity_id, action, after)
         VALUES ($1, $2, 'entity.retired', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(entity_id)
    .bind(serde_json::json!({ "reason": reason, "retiredAt": retired_at }))
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    let event = myota_ops::Event::new(
        "geodata.entity.retired.v1",
        format!("entity:{entity_id}"),
        serde_json::json!({
            "entityId": entity_id,
            "retiredAt": retired_at,
            "reason": reason,
        }),
    );
    myota_ops::outbox::enqueue(&mut transaction, &event)
        .await
        .map_err(|error| {
            tracing::error!(%error, "writing the retirement event");
            Problem::new(
                ProblemType::Internal,
                "The service could not complete the request.",
            )
        })?;
    transaction.commit().await.map_err(internal)?;

    Ok(Json(summary(&state, entity_id).await?).into_response())
}

/// The contract's `EntitySummary`, for the retirement response.
async fn summary(state: &AppState, entity_id: Uuid) -> Result<serde_json::Value, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            Uuid,
            String,
            String,
            String,
            String,
            f64,
            f64,
            i32,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT id, programme_id, entity_type_code, name, slug, status,
                ST_X(centroid)::float8, ST_Y(centroid)::float8, revision, updated_at
           FROM entity WHERE id = $1",
    )
    .bind(entity_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No entity with that id."))?;

    Ok(serde_json::json!({
        "id": row.0,
        "programmeId": row.1,
        "entityTypeCode": row.2,
        "name": row.3,
        "slug": row.4,
        "status": row.5,
        "centroid": { "type": "Point", "coordinates": [row.6, row.7] },
        "revision": row.8,
        "updatedAt": row.9,
    }))
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an entity query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

fn validation(message: String) -> Problem {
    Problem::new(ProblemType::ValidationFailed, message)
}

fn programmes_unavailable(error: crate::programmes::ProgrammeError) -> Problem {
    tracing::error!(%error, "resolving a programme slug");
    Problem::new(
        ProblemType::Internal,
        "The programme names could not be read, so the filter cannot be applied.",
    )
}

/// Parses `minLon,minLat,maxLon,maxLat` into a WKT polygon for `ST_GeomFromText`.
fn parse_bbox(raw: &str) -> Result<String, Problem> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 4 {
        return Err(validation(
            "`bbox` is four numbers: minLon,minLat,maxLon,maxLat.".to_string(),
        ));
    }
    let mut values = [0f64; 4];
    for (slot, part) in values.iter_mut().zip(parts) {
        *slot = part
            .trim()
            .parse()
            .map_err(|_| validation(format!("`bbox` is four numbers; {part:?} is not one.")))?;
    }
    let [min_lon, min_lat, max_lon, max_lat] = values;
    if !(-180.0..=180.0).contains(&min_lon)
        || !(-180.0..=180.0).contains(&max_lon)
        || !(-90.0..=90.0).contains(&min_lat)
        || !(-90.0..=90.0).contains(&max_lat)
    {
        return Err(validation(
            "`bbox` is in degrees: longitude within ±180, latitude within ±90.".to_string(),
        ));
    }
    if min_lon >= max_lon || min_lat >= max_lat {
        return Err(validation(
            "`bbox` is minLon,minLat,maxLon,maxLat with min before max on both axes.".to_string(),
        ));
    }
    Ok(format!(
        "POLYGON(({min_lon} {min_lat}, {max_lon} {min_lat}, {max_lon} {max_lat}, \
         {min_lon} {max_lat}, {min_lon} {min_lat}))"
    ))
}

/// Encodes the `(name, id)` keyset.
///
/// Base64url of `name\u{0}id` rather than the timestamp cursors the import lists use: an
/// entity name may contain a colon, and a separator the value can also hold is a cursor that
/// decodes into a different page.
fn encode_cursor(name: &str, id: Uuid) -> String {
    URL_SAFE_NO_PAD.encode(format!("{name}\u{0}{id}"))
}

fn decode_cursor(cursor: Option<&str>) -> (Option<String>, Option<Uuid>) {
    let Some(cursor) = cursor else {
        return (None, None);
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(cursor) else {
        return (None, None);
    };
    let Ok(decoded) = String::from_utf8(bytes) else {
        return (None, None);
    };
    match decoded.rsplit_once('\u{0}') {
        Some((name, id)) => (Some(name.to_string()), Uuid::parse_str(id).ok()),
        None => (None, None),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bbox_is_four_numbers_in_degrees() {
        let wkt = parse_bbox("-8.9,41.1,-8.5,41.4").expect("valid");
        assert!(wkt.starts_with("POLYGON(("));
        assert!(wkt.contains("-8.9 41.1"));
    }

    #[test]
    fn a_bbox_with_a_reversed_axis_is_refused() {
        // A reversed box returns nothing at all, which looks like "no places here" and is
        // almost always a client bug rather than an empty catalogue.
        assert!(parse_bbox("-8.5,41.1,-8.9,41.4").is_err());
        assert!(parse_bbox("-8.9,41.4,-8.5,41.1").is_err());
    }

    #[test]
    fn a_bbox_off_the_planet_is_refused() {
        assert!(parse_bbox("-200,0,-100,10").is_err());
        assert!(parse_bbox("-8,0,-5,100").is_err());
    }

    #[test]
    fn a_bbox_with_the_wrong_number_of_parts_is_refused() {
        assert!(parse_bbox("-8.9,41.1,-8.5").is_err());
        assert!(parse_bbox("").is_err());
    }

    #[test]
    fn a_name_cursor_survives_a_name_with_a_colon() {
        let name = "Parque: Peneda-Gerês";
        let id = Uuid::new_v4();
        let cursor = encode_cursor(name, id);
        let (decoded_name, decoded_id) = decode_cursor(Some(&cursor));
        assert_eq!(decoded_name.as_deref(), Some(name));
        assert_eq!(decoded_id, Some(id));
    }

    #[test]
    fn a_malformed_cursor_starts_from_the_first_page() {
        // Refusing would be defensible; starting over is what a client holding a cursor from
        // an older page size needs, and it cannot loop: the first row is the first row.
        assert_eq!(decode_cursor(Some("not-base64!!")).0, None);
        assert_eq!(
            decode_cursor(Some(&URL_SAFE_NO_PAD.encode("no separator"))).0,
            None
        );
    }
}
