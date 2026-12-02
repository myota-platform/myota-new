//! Entity authoring: a place an administrator writes, corrects, publishes and illustrates.
//!
//! The importer is a bulk pipeline, not an editor. A wrong coordinate in a source file could
//! only be fixed by re-running the import with a corrected file or by editing the database —
//! neither an operation with an audit trail. These routes are that editor, and every one of
//! them writes `geodata_audit_event` as it goes.
//!
//! ## Two scopes, on the line the acts fall
//!
//! | Act | Scope | Why |
//! | --- | --- | --- |
//! | create, edit, attach, detach | `geodata.import` | it writes the catalogue's content, which is what importing is |
//! | publish | `geodata.review` | publication is the reviewer's decision, and the one act that makes a place visible |
//!
//! ## Publication is the operation the importer stands in for
//!
//! `POST …/publish` sets `published_at`, checks the programme's geometry policy and publishes
//! `geodata.entity.published.v1`, which is how `activity` learns the place can be activated.
//! Without it a hand-written place would exist and nobody could activate it.
//!
//! ## Optimistic concurrency, because two reviewers is a normal day
//!
//! `PATCH` requires `revision`. A stale one is `409` and never a silent overwrite; an accepted
//! one writes an `entity_review` row naming the actor, so "who changed this and when" survives
//! the account being closed.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::http::{body_problem, require, AppState, PageQuery, SCOPE_IMPORT, SCOPE_REVIEW};
use crate::problem::{Problem, ProblemType};
use crate::processing::inspect_geometry;

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/entities", post(create_entity))
        .route(
            "/v1/entities/{entity_id}",
            axum::routing::patch(update_entity),
        )
        .route("/v1/entities/{entity_id}/publish", post(publish_entity))
        .route(
            "/v1/entities/{entity_id}/attachments",
            post(create_attachment),
        )
        .route(
            "/v1/entities/{entity_id}/attachments/{attachment_id}",
            delete(delete_attachment),
        )
        .route("/v1/entities/{entity_id}/history", get(read_history))
        .route("/v1/entities/{entity_id}/provenance", get(read_provenance))
}

// ── shapes ────────────────────────────────────────────────────────────────────

/// What an administrator sends to write a place by hand.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntityCreate {
    programme_id: Uuid,
    entity_type_code: String,
    name: String,
    geometry: Value,
    elevation_metres: Option<f64>,
    #[serde(default)]
    categories: Vec<String>,
}

/// A partial edit. `revision` is required, not optional-by-omission.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntityUpdate {
    revision: i32,
    name: Option<String>,
    geometry: Option<Value>,
    #[serde(default, deserialize_with = "double_option")]
    elevation_metres: Option<Option<f64>>,
    categories: Option<Vec<String>>,
}

/// Distinguishes "the field is absent" from "the field is null" in a patch.
///
/// A patch that cannot clear a field is a patch that cannot correct one: setting an elevation
/// back to "unknown" is a real edit, and `Option<f64>` alone reads it as "leave it".
fn double_option<'de, D>(deserializer: D) -> Result<Option<Option<f64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<f64>::deserialize(deserializer)?))
}

/// What an administrator sends to reserve an attachment.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachmentCreate {
    kind: String,
    media_type: String,
    size_bytes: i64,
    checksum_sha256: String,
}

// ── create and edit ───────────────────────────────────────────────────────────

/// `POST /v1/entities`
async fn create_entity(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<EntityCreate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let actor = require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;

    let name = body.name.trim().to_string();
    if name.chars().count() < 2 {
        return Err(validation(
            "An entity needs a name of at least two characters.",
        ));
    }
    let allowed = geometry_policy(&state, body.programme_id, &body.entity_type_code).await?;
    let geometry = validate(&state, &body.geometry, &allowed).await?;

    let mut categories = body.categories.clone();
    if !categories.contains(&body.entity_type_code) {
        // The entity's own type is a category, and a place with no category is a place every
        // programme's policy refuses. Adding it is the only sane default.
        categories.push(body.entity_type_code.clone());
    }
    let vocabulary = catalogue_vocabulary(&state).await?;
    for code in &categories {
        if !vocabulary.contains_key(code) {
            return Err(validation(format!(
                "`{code}` is not in the category catalogue; add it there before using it."
            )));
        }
    }

    let entity_id = Uuid::new_v4();
    let slug = unique_slug(&state, body.programme_id, &name, entity_id).await?;

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status,
                             geom, centroid, bbox, elevation_metres)
         VALUES ($1, $2, $3, $4, $5, 'draft',
                 ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326),
                 ST_Centroid(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                 ST_MakeEnvelope(
                     ST_XMin(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                     ST_YMin(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                     ST_XMax(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)),
                     ST_YMax(ST_SetSRID(ST_GeomFromGeoJSON($6::text), 4326)), 4326),
                 $7)",
    )
    .bind(entity_id)
    .bind(body.programme_id)
    .bind(&body.entity_type_code)
    .bind(&name)
    .bind(&slug)
    .bind(geometry.to_string())
    .bind(body.elevation_metres)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    let primary = body.entity_type_code.clone();
    for code in &categories {
        sqlx::query(
            "INSERT INTO entity_category (entity_id, category_code, is_primary)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(entity_id)
        .bind(code)
        .bind(code == &primary)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    }

    // Provenance says `manual`: a person wrote this, and no snapshot was read.
    sqlx::query(
        "INSERT INTO entity_provenance (id, entity_id, kind, confidence)
         VALUES ($1, $2, 'manual', 1.0)",
    )
    .bind(Uuid::new_v4())
    .bind(entity_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    audit(
        &mut transaction,
        entity_id,
        actor.account_id,
        "entity.created",
        None,
        json!({ "name": name, "status": "draft", "entityTypeCode": body.entity_type_code }),
    )
    .await?;

    transaction.commit().await.map_err(internal)?;
    Ok((StatusCode::CREATED, Json(detail(&state, entity_id).await?)).into_response())
}

/// `PATCH /v1/entities/{entityId}`
async fn update_entity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entity_id): Path<Uuid>,
    body: Result<Json<EntityUpdate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let actor = require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;

    let current = load_current(&state, entity_id).await?;
    if current.status == "retired" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That entity is retired. Restore is not an edit; propose it again as a new entity.",
        ));
    }
    if body.revision != current.revision {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "That entity is at revision {}; you sent {}. Re-read it and send the same \
                 revision you read.",
                current.revision, body.revision
            ),
        ));
    }

    let geometry = match &body.geometry {
        Some(geometry) => {
            let allowed =
                geometry_policy(&state, current.programme_id, &current.entity_type_code).await?;
            Some(validate(&state, geometry, &allowed).await?)
        }
        None => None,
    };
    if let Some(name) = &body.name {
        if name.trim().chars().count() < 2 {
            return Err(validation(
                "An entity needs a name of at least two characters.",
            ));
        }
    }
    if let Some(categories) = &body.categories {
        let vocabulary = catalogue_vocabulary(&state).await?;
        for code in categories {
            if !vocabulary.contains_key(code) {
                return Err(validation(format!(
                    "`{code}` is not in the category catalogue."
                )));
            }
        }
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    let updated = sqlx::query(
        "UPDATE entity
            SET name = COALESCE($2, name),
                geom = COALESCE(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326), geom),
                centroid = COALESCE(ST_Centroid(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)), centroid),
                bbox = COALESCE(ST_MakeEnvelope(
                           ST_XMin(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)),
                           ST_YMin(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)),
                           ST_XMax(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)),
                           ST_YMax(ST_SetSRID(ST_GeomFromGeoJSON($3::text), 4326)), 4326), bbox),
                elevation_metres = CASE WHEN $4 THEN $5 ELSE elevation_metres END,
                revision = revision + 1,
                updated_at = now()
          WHERE id = $1 AND revision = $6",
    )
    .bind(entity_id)
    .bind(body.name.as_deref().map(str::trim))
    .bind(geometry.as_ref().map(Value::to_string))
    .bind(body.elevation_metres.is_some())
    .bind(body.elevation_metres.flatten())
    .bind(body.revision)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    if updated.rows_affected() == 0 {
        // The `WHERE revision = …` is the second lock: a concurrent edit between the read above
        // and this statement loses, and is told to re-read rather than overwriting.
        return Err(Problem::new(
            ProblemType::Conflict,
            "That entity changed while this edit was being applied. Re-read it and try again.",
        ));
    }

    if let Some(categories) = &body.categories {
        sqlx::query("DELETE FROM entity_category WHERE entity_id = $1")
            .bind(entity_id)
            .execute(&mut *transaction)
            .await
            .map_err(internal)?;
        for (index, code) in categories.iter().enumerate() {
            sqlx::query(
                "INSERT INTO entity_category (entity_id, category_code, is_primary)
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(entity_id)
            .bind(code)
            .bind(index == 0)
            .execute(&mut *transaction)
            .await
            .map_err(internal)?;
        }
    }

    // The review row is what makes an edit auditable in the table a reviewer already reads.
    sqlx::query(
        "INSERT INTO entity_review (id, entity_id, reviewer_id, decision, notes)
         VALUES ($1, $2, $3, 'approve', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(entity_id)
    .bind(actor.account_id)
    .bind("Edited directly by an administrator")
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    audit(
        &mut transaction,
        entity_id,
        actor.account_id,
        "entity.updated",
        Some(json!({ "revision": body.revision, "name": current.name })),
        json!({
            "revision": body.revision + 1,
            "name": body.name.as_deref().map(str::trim).unwrap_or(&current.name),
            "geometryChanged": geometry.is_some(),
        }),
    )
    .await?;

    transaction.commit().await.map_err(internal)?;
    Ok(Json(detail(&state, entity_id).await?).into_response())
}

// ── publish ───────────────────────────────────────────────────────────────────

/// `POST /v1/entities/{entityId}/publish`
async fn publish_entity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entity_id): Path<Uuid>,
) -> Result<Response, Problem> {
    let actor = require(&state, &headers, SCOPE_REVIEW, None).await?;
    let current = load_current(&state, entity_id).await?;
    if current.status == "retired" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That entity is retired, and a retired place is not publishable.",
        ));
    }
    if current.status == "published" {
        // The contract says republishing is a no-op that republishes no event. Returning the
        // entity is the honest answer; a second `entity.published.v1` would make `activity`
        // re-cache a place that never changed.
        return Ok(Json(detail(&state, entity_id).await?).into_response());
    }

    // The geometry policy is checked here as well as at creation: a policy can be narrowed
    // after a place was written, and publication is the act that makes the mismatch public.
    let allowed = geometry_policy(&state, current.programme_id, &current.entity_type_code).await?;
    let geometry: Option<Value> =
        sqlx::query_scalar("SELECT ST_AsGeoJSON(geom)::jsonb FROM entity WHERE id = $1")
            .bind(entity_id)
            .fetch_one(&state.pool)
            .await
            .map_err(internal)?;
    let geometry = geometry.ok_or_else(|| {
        Problem::new(
            ProblemType::Conflict,
            "That entity has no geometry, and a place with no shape cannot be published.",
        )
    })?;
    if let Err(refusal) = inspect_geometry(&state.pool, &geometry, &allowed).await {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "That entity does not satisfy the programme's geometry policy ({}): {}",
                refusal.code, refusal.message
            ),
        ));
    }

    let mut transaction = state.pool.begin().await.map_err(internal)?;
    let published_at: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE entity
            SET status = 'published', published_at = now(), revision = revision + 1,
                updated_at = now()
          WHERE id = $1
          RETURNING published_at",
    )
    .bind(entity_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(internal)?;

    let facts = sqlx::query_as::<_, (String, String, f64, f64, Option<f64>)>(
        "SELECT entity_type_code, name, ST_X(centroid)::float8, ST_Y(centroid)::float8,
                elevation_metres::float8
           FROM entity WHERE id = $1",
    )
    .bind(entity_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(internal)?;

    // The event is what lets `activity` accept activations at this place. Written in the same
    // transaction as the status: a published entity nobody hears about is a place participants
    // can see and cannot activate.
    let event = myota_ops::Event::new(
        "geodata.entity.published.v1",
        format!("entity:{entity_id}"),
        json!({
            "entityId": entity_id,
            "programmeId": current.programme_id,
            "entityTypeCode": facts.0,
            "name": facts.1,
            "centroid": { "lon": facts.2, "lat": facts.3 },
            "elevationMetres": facts.4,
        }),
    );
    myota_ops::outbox::enqueue(&mut transaction, &event)
        .await
        .map_err(|error| internal(sqlx::Error::Protocol(error.to_string())))?;

    audit(
        &mut transaction,
        entity_id,
        actor.account_id,
        "entity.published",
        Some(json!({ "status": current.status })),
        json!({ "status": "published", "publishedAt": published_at }),
    )
    .await?;

    transaction.commit().await.map_err(internal)?;
    Ok(Json(detail(&state, entity_id).await?).into_response())
}

// ── attachments ───────────────────────────────────────────────────────────────

/// `POST /v1/entities/{entityId}/attachments`
///
/// Reserves the row and returns a presigned `PUT`: the bytes go from the browser to storage,
/// and never through this service (ADR-0021). The row is unconfirmed until the object is
/// verified, because a presigned URL proves intent and not arrival.
async fn create_attachment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entity_id): Path<Uuid>,
    body: Result<Json<AttachmentCreate>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let actor = require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;

    if !matches!(body.kind.as_str(), "photo" | "map" | "document") {
        return Err(validation("kind must be `photo`, `map` or `document`."));
    }
    if body.size_bytes < 1 || body.size_bytes > 8 * 1024 * 1024 {
        return Err(validation(
            "An attachment is between 1 byte and 8 MiB; a dataset belongs in the import pipeline.",
        ));
    }
    if body.checksum_sha256.len() != 64
        || !body
            .checksum_sha256
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase())
    {
        return Err(validation(
            "checksumSha256 must be 64 lowercase hex characters.",
        ));
    }
    if !body.media_type.starts_with("image/") && body.kind != "document" {
        return Err(validation(
            "A photo or a map is an `image/…` media type; a document may be anything small.",
        ));
    }

    let current = load_current(&state, entity_id).await?;
    if current.status == "retired" {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That entity is retired; an attachment to it would be an attachment to history.",
        ));
    }

    let storage = content_storage(&state)?;
    let attachment_id = Uuid::new_v4();
    // The key is derived from ids and never from the client's filename: a filename in a key
    // brings path traversal and personal data into a URL a proxy logs.
    let object_key = format!("entities/{entity_id}/{attachment_id}");
    let upload_url = storage.presign_put(&object_key);

    sqlx::query(
        "INSERT INTO entity_attachment
             (id, entity_id, kind, object_key, media_type, size_bytes, checksum)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(attachment_id)
    .bind(entity_id)
    .bind(&body.kind)
    .bind(&object_key)
    .bind(&body.media_type)
    .bind(body.size_bytes)
    .bind(&body.checksum_sha256)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    audit_direct(
        &state.pool,
        entity_id,
        actor.account_id,
        "entity.attachment_reserved",
        json!({ "attachmentId": attachment_id, "kind": body.kind }),
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": attachment_id,
            "kind": body.kind,
            "mediaType": body.media_type,
            "sizeBytes": body.size_bytes,
            "checksumSha256": body.checksum_sha256,
            "objectKey": object_key,
            "uploadUrl": upload_url,
        })),
    )
        .into_response())
}

/// `DELETE /v1/entities/{entityId}/attachments/{attachmentId}`
async fn delete_attachment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((entity_id, attachment_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, Problem> {
    let actor = require(&state, &headers, SCOPE_IMPORT, None).await?;

    let object_key: Option<String> = sqlx::query_scalar(
        "SELECT object_key FROM entity_attachment WHERE id = $1 AND entity_id = $2",
    )
    .bind(attachment_id)
    .bind(entity_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?;
    let Some(object_key) = object_key else {
        return Err(Problem::new(
            ProblemType::NotFound,
            "No attachment with that id on that entity.",
        ));
    };

    // The row goes first: an object with no row is unreachable garbage that a sweep can find,
    // while a row with no object is a broken link a participant will meet on the page.
    sqlx::query("DELETE FROM entity_attachment WHERE id = $1 AND entity_id = $2")
        .bind(attachment_id)
        .bind(entity_id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;

    // Best-effort: the row is already gone, and failing the request because storage refused a
    // delete leaves the operator with a removed attachment reported as an error.
    if let Ok(storage) = content_storage(&state) {
        if let Err(error) = storage.delete_object(&object_key).await {
            tracing::warn!(%error, %object_key, "the attachment row was removed but its object was not");
        }
    }

    audit_direct(
        &state.pool,
        entity_id,
        actor.account_id,
        "entity.attachment_removed",
        json!({ "attachmentId": attachment_id, "objectKey": object_key }),
    )
    .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}

// ── history and provenance ────────────────────────────────────────────────────

/// `GET /v1/entities/{entityId}/history`
async fn read_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entity_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_REVIEW, None).await?;
    load_current(&state, entity_id).await?;

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let after = query.cursor.as_deref().and_then(|cursor| {
        let (at, id) = cursor.rsplit_once(':')?;
        Some((
            DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc),
            Uuid::parse_str(id).ok()?,
        ))
    });

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            Option<Uuid>,
            Option<Value>,
            Option<Value>,
            DateTime<Utc>,
        ),
    >(
        "SELECT id, action, actor_id, before, after, occurred_at
           FROM geodata_audit_event
          WHERE entity_id = $1
            AND ($2::timestamptz IS NULL OR (occurred_at, id) < ($2, $3))
          ORDER BY occurred_at DESC, id DESC
          LIMIT $4",
    )
    .bind(entity_id)
    .bind(after.map(|(at, _)| at))
    .bind(after.map(|(_, id)| id))
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<Value> = rows
        .iter()
        .map(|(id, action, actor_id, before, after, occurred_at)| {
            json!({
                "id": id,
                "action": action,
                "actorId": actor_id,
                "occurredAt": occurred_at,
                "before": before,
                "after": after,
            })
        })
        .collect();
    let next_cursor = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        rows.get(limit as usize - 1)
            .map(|row| format!("{}:{}", row.5.to_rfc3339(), row.0))
    } else {
        None
    };
    Ok(Json(json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `GET /v1/entities/{entityId}/provenance`
///
/// Public, like the catalogue: an attribution claim is the point of the table, and a claim only
/// its author can read is not one. A draft's provenance is an administrator's business until the
/// place is published, so a draft is a `404` to an anonymous reader and a `200` with the admin
/// scope.
async fn read_provenance(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(entity_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    let current = load_current(&state, entity_id).await?;
    if current.status != "published" {
        let admin = state
            .guard
            .optional_admin(&headers, SCOPE_REVIEW)
            .await
            .is_some();
        if !admin {
            return Err(Problem::new(
                ProblemType::NotFound,
                "No entity with that id.",
            ));
        }
    }

    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let rows = sqlx::query_as::<
        _,
        (
            String,
            Option<Uuid>,
            Option<Uuid>,
            Option<String>,
            Option<String>,
            f32,
            Option<DateTime<Utc>>,
        ),
    >(
        "SELECT p.kind, s.id AS source_id, p.snapshot_id, s.name AS source_name,
                p.source_feature_id, p.confidence::float4, sn.retrieved_at
           FROM entity_provenance p
           LEFT JOIN source_snapshot sn ON sn.id = p.snapshot_id
           LEFT JOIN source s ON s.id = sn.source_id
          WHERE p.entity_id = $1
          ORDER BY p.created_at, p.id
          LIMIT $2",
    )
    .bind(entity_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let mut items: Vec<Value> = rows
        .iter()
        .map(
            |(kind, source_id, snapshot_id, source_name, feature_id, confidence, retrieved_at)| {
                json!({
                    "kind": kind,
                    "sourceId": source_id,
                    "sourceName": source_name,
                    "snapshotId": snapshot_id,
                    "sourceFeatureId": feature_id,
                    "confidence": confidence,
                    "retrievedAt": retrieved_at,
                })
            },
        )
        .collect();
    let next_cursor = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        // Provenance is appended, so an index cursor is stable; the contract asks for one and
        // the rows are few enough that an offset is honest here.
        Some(limit.to_string())
    } else {
        None
    };
    Ok(Json(json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// The fields both an edit and a publication need to know.
struct Current {
    programme_id: Uuid,
    entity_type_code: String,
    name: String,
    status: String,
    revision: i32,
}

async fn load_current(state: &AppState, entity_id: Uuid) -> Result<Current, Problem> {
    let row = sqlx::query_as::<_, (Uuid, String, String, String, i32)>(
        "SELECT programme_id, entity_type_code, name, status, revision
           FROM entity WHERE id = $1",
    )
    .bind(entity_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No entity with that id."))?;
    Ok(Current {
        programme_id: row.0,
        entity_type_code: row.1,
        name: row.2,
        status: row.3,
        revision: row.4,
    })
}

/// One attachment row, as the detail view renders it.
type AttachmentRow = (
    Uuid,
    String,
    String,
    i64,
    Option<String>,
    String,
    Option<DateTime<Utc>>,
);

/// The category vocabulary, as `code → definition`.
async fn catalogue_vocabulary(
    state: &AppState,
) -> Result<std::collections::HashMap<String, crate::catalogue::Category>, Problem> {
    state.catalogue.active().await.map_err(|error| {
        tracing::warn!(%error, "reading the category catalogue");
        Problem::new(
            ProblemType::Unavailable,
            "The category catalogue is not reachable, so the entity cannot be validated now.",
        )
    })
}

/// The geometry types a programme accepts for one category, falling back to the catalogue's.
async fn geometry_policy(
    state: &AppState,
    programme_id: Uuid,
    category: &str,
) -> Result<Vec<String>, Problem> {
    let allowed = match state.programmes.detail(programme_id).await {
        Ok(programme) => programme.geometry_policy(category),
        // A programme this service cannot read is not a reason to refuse a write: the
        // catalogue's default is a policy, and the publish step asks again.
        Err(error) => {
            tracing::warn!(%error, "reading a programme's geometry policy; using the catalogue's");
            Vec::new()
        }
    };
    if !allowed.is_empty() {
        return Ok(allowed);
    }
    Ok(state
        .catalogue
        .allowed_geometry(category)
        .await
        .unwrap_or_default())
}

async fn validate(
    state: &AppState,
    geometry: &Value,
    allowed: &[String],
) -> Result<Value, Problem> {
    match inspect_geometry(&state.pool, geometry, allowed).await {
        Ok(verdict) => Ok(verdict.geometry),
        Err(refusal) => Err(validation(format!("{}: {}", refusal.code, refusal.message))),
    }
}

/// A slug that cannot collide: the name plus six hex characters of the entity id.
async fn unique_slug(
    state: &AppState,
    programme_id: Uuid,
    name: &str,
    entity_id: Uuid,
) -> Result<String, Problem> {
    let base = crate::proposals::slug_of(name);
    let candidate = format!("{base}-{}", &entity_id.simple().to_string()[..6]);
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM entity WHERE programme_id = $1 AND slug = $2)",
    )
    .bind(programme_id)
    .bind(&candidate)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;
    if taken {
        // Practically impossible (six hex characters of a fresh uuid), and still answered
        // rather than left to a unique-index violation the caller cannot read.
        return Err(Problem::new(
            ProblemType::Conflict,
            "A place with that name already exists in this programme.",
        ));
    }
    Ok(candidate)
}

/// The administrative view of an entity: every status, with its geometry and attachments.
async fn detail(state: &AppState, entity_id: Uuid) -> Result<Value, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            Uuid,
            String,
            String,
            String,
            String,
            Option<Value>,
            Option<Value>,
            Option<f64>,
            i32,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
        ),
    >(
        "SELECT id, programme_id, entity_type_code, name, slug, status,
                ST_AsGeoJSON(centroid)::jsonb, ST_AsGeoJSON(geom)::jsonb,
                elevation_metres::float8, revision, published_at, updated_at
           FROM entity WHERE id = $1",
    )
    .bind(entity_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No entity with that id."))?;

    let categories: Vec<(String, bool)> = sqlx::query_as(
        "SELECT category_code, is_primary FROM entity_category
          WHERE entity_id = $1 ORDER BY is_primary DESC, category_code",
    )
    .bind(entity_id)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let attachments: Vec<AttachmentRow> = sqlx::query_as(
        "SELECT id, kind, media_type, size_bytes, checksum, object_key, confirmed_at
               FROM entity_attachment WHERE entity_id = $1 ORDER BY created_at",
    )
    .bind(entity_id)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    Ok(json!({
        "id": row.0,
        "programmeId": row.1,
        "entityTypeCode": row.2,
        "name": row.3,
        "slug": row.4,
        "status": row.5,
        "centroid": row.6,
        "geometry": row.7,
        "elevationMetres": row.8,
        "revision": row.9,
        "categories": categories
            .into_iter()
            .map(|(code, primary)| json!({ "code": code, "primary": primary }))
            .collect::<Vec<_>>(),
        "publishedAt": row.10,
        "updatedAt": row.11,
        "attachments": attachments
            .into_iter()
            .map(|(id, kind, media_type, size_bytes, checksum, object_key, confirmed_at)| json!({
                "id": id,
                "kind": kind,
                "mediaType": media_type,
                "sizeBytes": size_bytes,
                "checksumSha256": checksum,
                "objectKey": object_key,
                "confirmedAt": confirmed_at,
            }))
            .collect::<Vec<_>>(),
    }))
}

fn content_storage(state: &AppState) -> Result<&std::sync::Arc<crate::s3::Client>, Problem> {
    state.content_storage.as_ref().ok_or_else(|| {
        Problem::new(
            ProblemType::Unavailable,
            "Object storage for attachments is not configured for this service, so an \
             attachment cannot be accepted. The deployment is missing \
             `GEODATA_S3_BUCKET_CONTENT` and the `s3-credentials` Secret.",
        )
    })
}

async fn audit(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    entity_id: Uuid,
    actor: Uuid,
    action: &str,
    before: Option<Value>,
    after: Value,
) -> Result<(), Problem> {
    sqlx::query(
        "INSERT INTO geodata_audit_event (id, entity_id, actor_id, action, before, after)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::new_v4())
    .bind(entity_id)
    .bind(actor)
    .bind(action)
    .bind(before)
    .bind(after)
    .execute(&mut **transaction)
    .await
    .map_err(internal)?;
    Ok(())
}

async fn audit_direct(
    pool: &sqlx::PgPool,
    entity_id: Uuid,
    actor: Uuid,
    action: &str,
    after: Value,
) {
    let result = sqlx::query(
        "INSERT INTO geodata_audit_event (id, entity_id, actor_id, action, after)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(entity_id)
    .bind(actor)
    .bind(action)
    .bind(&after)
    .execute(pool)
    .await;
    if let Err(error) = result {
        tracing::error!(%error, action, "could not write the geodata audit event");
    }
}

fn validation(message: impl Into<String>) -> Problem {
    Problem::new(ProblemType::ValidationFailed, message.into())
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an entity authoring operation failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}
