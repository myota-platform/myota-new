//! The import endpoints: resumable uploads, runs, candidates, conflation, publication.
//!
//! Each handler follows the same four steps, and the order is the policy:
//!
//! 1. resolve the caller (a bearer token this service verifies itself);
//! 2. ask `core` whether the account holds the scope, scoped to the run's programme where
//!    there is one — `geodata.import` to create or cancel, `geodata.review` to decide a
//!    match or publish;
//! 3. call one domain function in `imports`;
//! 4. render it.
//!
//! Nothing here trusts the token's `scp` claim for the decision. `auth-model.md` is
//! explicit about why: a snapshot up to ten minutes old would let a revoked administrator
//! keep importing.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use serde::Deserialize;
use uuid::Uuid;

use super::{body_problem, cursor_pair, encode_cursor, page_limit, PageQuery};
use crate::http::{programme_of, require, AppState, SCOPE_IMPORT, SCOPE_REVIEW};
use crate::imports;
use crate::problem::{Problem, ProblemType};
use crate::s3::CompletedPart;

/// The part size the console should use. 8 MiB: the smallest part S3 permits, so a dropped
/// connection loses at most one of them.
const PART_SIZE_BYTES: i64 = 8 * 1024 * 1024;
/// How long an upload session stays usable.
const SESSION_LIFETIME_HOURS: i64 = 24;

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/imports/uploads", post(create_upload))
        .route("/v1/imports/uploads/{session_id}/parts", post(sign_part))
        .route(
            "/v1/imports/uploads/{session_id}/complete",
            post(complete_upload),
        )
        .route("/v1/imports", get(list_runs).post(create_run))
        .route("/v1/imports/{run_id}", get(read_run))
        .route("/v1/imports/{run_id}/cancel", post(cancel_run))
        .route("/v1/imports/{run_id}/candidates", get(list_candidates))
        .route("/v1/imports/{run_id}/errors", get(list_errors))
        .route("/v1/imports/{run_id}/conflations", get(list_conflations))
        .route(
            "/v1/imports/{run_id}/conflations/{candidate_id}/resolve",
            post(resolve_conflation),
        )
        .route("/v1/imports/{run_id}/publish", post(publish_run))
}

// ── request bodies ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadSessionRequest {
    source_id: Uuid,
    filename: String,
    size_bytes: i64,
    checksum_sha256: String,
    format: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartSignRequest {
    part_number: i32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompletionRequest {
    parts: Vec<Part>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    part_number: i32,
    etag: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunRequest {
    source_id: Uuid,
    programme_id: Uuid,
    /// Absent for a remote source: the worker fetches it. Required for an uploaded file.
    #[serde(default)]
    snapshot_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolutionRequest {
    resolution: String,
    entity_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PublishRequest {
    max_candidates: Option<i64>,
}

// ── uploads ──────────────────────────────────────────────────────────────────

/// `POST /v1/imports/uploads`
///
/// The declared size and checksum are recorded here and verified at completion: a client
/// that cannot state them is not uploading a file it knows anything about, and a mismatch
/// found at completion is found before an import ever reads the bytes.
async fn create_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<UploadSessionRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;

    if body.size_bytes <= 0 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "sizeBytes must be positive.",
        ));
    }
    let ceiling = myota_limits::MAX_IMPORT_UPLOAD_BYTES as i64;
    if body.size_bytes > ceiling {
        return Err(Problem::new(
            ProblemType::PayloadTooLarge,
            format!(
                "{} declared; the ceiling is {}.",
                human_bytes(body.size_bytes as u64),
                human_bytes(ceiling as u64)
            ),
        ));
    }
    if body.checksum_sha256.len() != 64
        || !body
            .checksum_sha256
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "checksumSha256 must be 64 hexadecimal characters.",
        ));
    }
    if body.filename.chars().count() > 255 {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "filename must be at most 255 characters.",
        ));
    }

    // The source's declared format is what the worker will parse; a session whose format
    // disagrees would be a file the pipeline reads as something it is not.
    let format = imports::source_format(&state.pool, body.source_id).await?;
    if format != body.format {
        return Err(Problem::new(
            ProblemType::Unprocessable,
            format!(
                "The source is declared as {format}; the upload is {}. Change the source's format first, or upload the format it declares.",
                body.format
            ),
        ));
    }

    let storage = state.storage()?;
    let session_id = Uuid::new_v4();
    let object_key = crate::s3::source_key(session_id);
    let upload_id = storage
        .create_multipart(&object_key)
        .await
        .map_err(|error| {
            tracing::error!(%error, "creating a multipart upload");
            Problem::new(
                ProblemType::Internal,
                "The upload session could not be opened in object storage.",
            )
        })?;

    // The upload id is stored: a second `sign part` call needs it, and keeping it only in
    // the response works until the replica that minted it restarts.
    let expires_at = Utc::now() + Duration::hours(SESSION_LIFETIME_HOURS);
    sqlx::query(
        "INSERT INTO upload_session (id, source_id, object_key, upload_id, size_bytes, checksum, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(session_id)
    .bind(body.source_id)
    .bind(&object_key)
    .bind(&upload_id)
    .bind(body.size_bytes)
    .bind(&body.checksum_sha256)
    .bind(expires_at)
    .execute(&state.pool)
    .await
    .map_err(internal)?;

    // The first part's URL comes back with the session, so the common case — one part, one
    // request — needs no second round trip.
    let first_part = storage.presign_part(&object_key, &upload_id, 1);

    Ok((
        axum::http::StatusCode::CREATED,
        Json(serde_json::json!({
            "id": session_id,
            "objectKey": object_key,
            "sizeBytes": body.size_bytes,
            "state": "open",
            "partSizeBytes": PART_SIZE_BYTES,
            "expiresAt": expires_at,
            "uploadId": upload_id,
            "parts": [{ "partNumber": 1, "uploadUrl": first_part, "expiresAt": expires_at }],
        })),
    )
        .into_response())
}

/// `POST /v1/imports/uploads/{sessionId}/parts`
async fn sign_part(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
    body: Result<Json<PartSignRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;
    let session = imports::load_upload(&state.pool, session_id).await?;

    if session.state != "open" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "That upload session is {}; only an open session can be signed.",
                session.state
            ),
        ));
    }
    if session.expires_at < Utc::now() {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That upload session has expired; open a new one.",
        ));
    }
    if !(1..=10_000).contains(&body.part_number) {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "partNumber must be between 1 and 10000.",
        ));
    }

    let storage = state.storage()?;
    let Some(upload_id) = session.upload_id.clone() else {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That session predates the upload id being recorded, so no part can be signed. Open a new session.",
        ));
    };

    let url = storage.presign_part(&session.object_key, &upload_id, body.part_number);
    Ok((
        axum::http::StatusCode::CREATED,
        Json(serde_json::json!({
            "partNumber": body.part_number,
            "uploadUrl": url,
            "expiresAt": Utc::now() + storage.presign_ttl(),
        })),
    )
        .into_response())
}

/// `POST /v1/imports/uploads/{sessionId}/complete`
///
/// Completes the multipart upload, then reads the assembled object back and checks it
/// against the size and checksum declared at session creation. A mismatch is `409`: the
/// bytes that arrived are not the bytes the client meant to send, and an import must not be
/// the thing that discovers that.
async fn complete_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<Uuid>,
    body: Result<Json<CompletionRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let Json(body) = body.map_err(body_problem)?;
    let session = imports::load_upload(&state.pool, session_id).await?;

    // Completed before: return the same snapshot, which is what makes a retried completion
    // safe. There is at most one snapshot per object key, because the key is the session id.
    if session.state == "completed" {
        if let Some(snapshot_id) = existing_snapshot(&state, &session.object_key).await? {
            return Ok(Json(serde_json::json!({
                "id": session.id,
                "objectKey": session.object_key,
                "sizeBytes": session.size_bytes,
                "state": "completed",
                "snapshotId": snapshot_id,
            }))
            .into_response());
        }
    }
    if session.state != "open" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!("That upload session is {}.", session.state),
        ));
    }
    if body.parts.is_empty() {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "parts must name at least one uploaded part.",
        ));
    }

    let storage = state.storage()?;
    let Some(upload_id) = session.upload_id.clone() else {
        return Err(Problem::new(
            ProblemType::Conflict,
            "That session predates the upload id being recorded, so it cannot be completed. Open a new session.",
        ));
    };
    let parts: Vec<CompletedPart> = body
        .parts
        .iter()
        .map(|part| CompletedPart {
            part_number: part.part_number,
            etag: part.etag.clone(),
        })
        .collect();

    storage
        .complete_multipart(&session.object_key, &upload_id, &parts)
        .await
        .map_err(|error| {
            tracing::error!(%error, "completing a multipart upload");
            Problem::new(
                ProblemType::Conflict,
                "Object storage refused the completion; the parts it was given do not assemble into the upload.",
            )
        })?;

    // The trust boundary: size and checksum, from one read of the assembled bytes.
    let key = session.object_key.clone();
    let client = std::sync::Arc::clone(storage);
    let verdict = tokio::task::spawn_blocking(move || client.read_and_hash_blocking(&key))
        .await
        .map_err(|error| {
            tracing::error!(%error, "joining the checksum task");
            Problem::new(
                ProblemType::Internal,
                "The uploaded object could not be verified.",
            )
        })?;

    let (digest, size) = match verdict {
        Ok(value) => value,
        Err(error) => {
            tracing::error!(%error, "reading the uploaded object");
            return Err(Problem::new(
                ProblemType::Internal,
                "The uploaded object could not be read back for verification.",
            ));
        }
    };

    if size as i64 != session.size_bytes || !digest.eq_ignore_ascii_case(&session.checksum) {
        // The session cannot be completed with these bytes: the parts are assembled and
        // cannot be replaced. Abort it so the row does not sit open until it expires.
        sqlx::query(
            "UPDATE upload_session SET state = 'aborted', updated_at = now() WHERE id = $1",
        )
        .bind(session.id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "The uploaded object is {} bytes with checksum {digest}, and the session declared {} bytes with {}. Open a new session and upload the same bytes again.",
                size, session.size_bytes, session.checksum
            ),
        ));
    }

    let snapshot_id = Uuid::new_v4();
    let mut transaction = state.pool.begin().await.map_err(internal)?;
    sqlx::query(
        "INSERT INTO source_snapshot (id, source_id, checksum, object_key)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(snapshot_id)
    .bind(session.source_id)
    .bind(&session.checksum)
    .bind(&session.object_key)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    sqlx::query("UPDATE upload_session SET state = 'completed', updated_at = now() WHERE id = $1")
        .bind(session.id)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;

    Ok(Json(serde_json::json!({
        "id": session.id,
        "objectKey": session.object_key,
        "sizeBytes": session.size_bytes,
        "state": "completed",
        "snapshotId": snapshot_id,
        "completedAt": Utc::now(),
    }))
    .into_response())
}

async fn existing_snapshot(state: &AppState, object_key: &str) -> Result<Option<Uuid>, Problem> {
    sqlx::query_scalar::<_, Uuid>("SELECT id FROM source_snapshot WHERE object_key = $1")
        .bind(object_key)
        .fetch_optional(&state.pool)
        .await
        .map_err(internal)
}

// ── runs ─────────────────────────────────────────────────────────────────────

/// `POST /v1/imports`
async fn create_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<RunRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    let Json(body) = body.map_err(body_problem)?;
    require(&state, &headers, SCOPE_IMPORT, Some(body.programme_id)).await?;

    let run = imports::create_run(
        &state.pool,
        body.source_id,
        body.programme_id,
        body.snapshot_id,
    )
    .await?;
    Ok((axum::http::StatusCode::CREATED, Json(run)).into_response())
}

/// `GET /v1/imports`
async fn list_runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    require(&state, &headers, SCOPE_IMPORT, None).await?;
    let limit = page_limit(&query);
    let (cursor_at, cursor_id) = cursor_pair(query.cursor.as_deref());
    let status = query.status.as_deref().filter(|value| {
        matches!(
            *value,
            "uploaded" | "running" | "review" | "published" | "failed" | "cancelled"
        )
    });

    let rows = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM import_run
          WHERE ($1::text IS NULL OR status = $1)
            AND ($2::uuid IS NULL OR source_id = $2)
            AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4))
          ORDER BY created_at DESC, id DESC
          LIMIT $5",
    )
    .bind(status)
    .bind(query.source_id)
    .bind(cursor_at)
    .bind(cursor_id)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let has_next = rows.len() as i64 > limit;
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);

    let mut items = Vec::with_capacity(rows.len().min(keep + 1));
    let mut next_cursor = None;
    for (index, (id,)) in rows.into_iter().enumerate() {
        if index == keep {
            break;
        }
        let run = imports::load_run(&state.pool, id).await?;
        if index + 1 == keep && has_next {
            let row: Option<(chrono::DateTime<Utc>,)> =
                sqlx::query_as("SELECT created_at FROM import_run WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&state.pool)
                    .await
                    .map_err(internal)?;
            if let Some((created_at,)) = row {
                next_cursor = Some(encode_cursor(created_at, id));
            }
        }
        items.push(run);
    }

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `GET /v1/imports/{runId}`
async fn read_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<Uuid>,
) -> Result<Response, Problem> {
    require(
        &state,
        &headers,
        SCOPE_IMPORT,
        programme_of(&state, run_id).await,
    )
    .await?;
    Ok(Json(imports::load_run(&state.pool, run_id).await?).into_response())
}

/// `POST /v1/imports/{runId}/cancel`
async fn cancel_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<Uuid>,
) -> Result<Response, Problem> {
    require(
        &state,
        &headers,
        SCOPE_IMPORT,
        programme_of(&state, run_id).await,
    )
    .await?;
    Ok(Json(imports::cancel_run(&state.pool, run_id).await?).into_response())
}

// ── review ───────────────────────────────────────────────────────────────────

/// `GET /v1/imports/{runId}/candidates`
async fn list_candidates(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    require(
        &state,
        &headers,
        SCOPE_REVIEW,
        programme_of(&state, run_id).await,
    )
    .await?;
    let run = imports::load_run(&state.pool, run_id).await?;
    let limit = page_limit(&query);
    let (cursor_at, cursor_id) = cursor_pair(query.cursor.as_deref());
    let wanted_state = query.state.as_deref().filter(|value| {
        matches!(
            *value,
            "pending" | "valid" | "invalid" | "duplicate" | "promoted" | "rejected"
        )
    });

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            Option<String>,
            serde_json::Value,
            chrono::DateTime<Utc>,
        ),
    >(
        "SELECT id, source_feature_id, state, reject_reason, payload, created_at
           FROM import_candidate
          WHERE run_id = $1
            AND ($2::text IS NULL OR state = $2)
            AND ($3::timestamptz IS NULL OR (created_at, id) > ($3, $4))
          ORDER BY created_at, id
          LIMIT $5",
    )
    .bind(run.id)
    .bind(wanted_state)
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

    for (index, (id, source_feature_id, state_name, reject_reason, payload, created_at)) in
        rows.into_iter().enumerate()
    {
        if index == keep {
            break;
        }
        items.push(imports::CandidateView {
            id,
            source_feature_id,
            state: state_name,
            reject_reason,
            name: payload
                .get("name")
                .and_then(|value| value.as_str())
                .map(str::to_string),
            centroid: payload
                .get("centroid")
                .cloned()
                .filter(|value| !value.is_null()),
        });
        if index + 1 == keep && has_next {
            next_cursor = Some(encode_cursor(created_at, id));
        }
    }

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `GET /v1/imports/{runId}/errors`
async fn list_errors(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    require(
        &state,
        &headers,
        SCOPE_REVIEW,
        programme_of(&state, run_id).await,
    )
    .await?;
    let limit = page_limit(&query);
    let (cursor_at, cursor_id) = cursor_pair(query.cursor.as_deref());

    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            Option<Uuid>,
            String,
            String,
            String,
            chrono::DateTime<Utc>,
        ),
    >(
        "SELECT id, candidate_id, severity, code, message, created_at
           FROM import_error
          WHERE run_id = $1
            AND ($2::timestamptz IS NULL OR (created_at, id) > ($2, $3))
          ORDER BY created_at, id
          LIMIT $4",
    )
    .bind(run_id)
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
    for (index, (id, candidate_id, severity, code, message, created_at)) in
        rows.into_iter().enumerate()
    {
        if index == keep {
            break;
        }
        items.push(imports::ErrorView {
            id,
            candidate_id,
            severity,
            code,
            message,
        });
        if index + 1 == keep && has_next {
            next_cursor = Some(encode_cursor(created_at, id));
        }
    }

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `GET /v1/imports/{runId}/conflations`
async fn list_conflations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<Uuid>,
    Query(query): Query<PageQuery>,
) -> Result<Response, Problem> {
    require(
        &state,
        &headers,
        SCOPE_REVIEW,
        programme_of(&state, run_id).await,
    )
    .await?;
    let limit = page_limit(&query);
    let (cursor_at, cursor_id) = cursor_pair(query.cursor.as_deref());
    let wanted = query
        .resolution
        .as_deref()
        .filter(|value| matches!(*value, "new" | "merge" | "skip" | "unresolved"));

    // The two centroids and the name come with the row because the review map needs them: the
    // candidate's from the payload the validator wrote, the entity's from the table. Without
    // them a reviewer sees "0.93" and two ids, and the whole point of the screen is that a
    // proposed match can be looked at.
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            Uuid,
            Option<Uuid>,
            f64,
            String,
            serde_json::Value,
            chrono::DateTime<Utc>,
            Option<serde_json::Value>,
            Option<serde_json::Value>,
            Option<String>,
        ),
    >(
        "SELECT cc.id, cc.candidate_id, cc.entity_id, cc.score::float8, cc.resolution,
                cc.reason, cc.created_at,
                c.payload -> 'centroid' AS candidate_centroid,
                ST_AsGeoJSON(e.centroid)::jsonb AS entity_centroid,
                e.name AS entity_name
           FROM conflation_candidate cc
           LEFT JOIN import_candidate c ON c.id = cc.candidate_id
           LEFT JOIN entity e ON e.id = cc.entity_id
          WHERE cc.run_id = $1
            AND ($2::text IS NULL OR cc.resolution = $2)
            AND ($3::timestamptz IS NULL OR (cc.created_at, cc.id) > ($3, $4))
          ORDER BY cc.created_at, cc.id
          LIMIT $5",
    )
    .bind(run_id)
    .bind(wanted)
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
            candidate_id,
            entity_id,
            score,
            resolution,
            reason,
            created_at,
            candidate_centroid,
            entity_centroid,
            entity_name,
        ),
    ) in rows.into_iter().enumerate()
    {
        if index == keep {
            break;
        }
        items.push(imports::ConflationView {
            id,
            candidate_id,
            entity_id,
            score,
            resolution,
            reason,
            candidate_centroid,
            entity_centroid,
            entity_name,
        });
        if index + 1 == keep && has_next {
            next_cursor = Some(encode_cursor(created_at, id));
        }
    }

    Ok(Json(serde_json::json!({ "items": items, "nextCursor": next_cursor })).into_response())
}

/// `POST /v1/imports/{runId}/conflations/{candidateId}/resolve`
///
/// Records `merge`, `new` or `skip` for one candidate. The scope is checked per request, not
/// merely a valid token — the legacy system got this wrong on exactly this endpoint, and a
/// reviewer who can publish is a reviewer who can rewrite the catalogue in bulk.
async fn resolve_conflation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((run_id, candidate_id)): Path<(Uuid, Uuid)>,
    body: Result<Json<ResolutionRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Problem> {
    require(
        &state,
        &headers,
        SCOPE_REVIEW,
        programme_of(&state, run_id).await,
    )
    .await?;
    let Json(body) = body.map_err(body_problem)?;

    if !matches!(body.resolution.as_str(), "new" | "merge" | "skip") {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "resolution must be `new`, `merge` or `skip`.",
        ));
    }
    if body.resolution == "merge" && body.entity_id.is_none() {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            "A merge names the entity it merges into.",
        ));
    }
    if let Some(entity_id) = body.entity_id {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM entity WHERE id = $1)")
            .bind(entity_id)
            .fetch_one(&state.pool)
            .await
            .map_err(internal)?;
        if !exists {
            return Err(Problem::new(
                ProblemType::NotFound,
                "No entity with that id.",
            ));
        }
    }

    let run = imports::load_run(&state.pool, run_id).await?;
    if run.status != "review" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "Conflations are decided while a run is in review; this one is {}.",
                run.status
            ),
        ));
    }

    // The decision's answer is the same shape as a row of the list, including the two
    // centroids: the review map redraws from this response, and a row that came back without
    // them would drop its line until the page was reloaded.
    let updated = sqlx::query_as::<
        _,
        (
            Uuid,
            Uuid,
            Option<Uuid>,
            f64,
            String,
            serde_json::Value,
            Option<serde_json::Value>,
            Option<serde_json::Value>,
            Option<String>,
        ),
    >(
        "WITH decided AS (
             UPDATE conflation_candidate
                SET resolution = $3, entity_id = $4, updated_at = now()
              WHERE run_id = $1 AND candidate_id = $2
              RETURNING id, candidate_id, entity_id, score, resolution, reason
         )
         SELECT d.id, d.candidate_id, d.entity_id, d.score::float8, d.resolution, d.reason,
                c.payload -> 'centroid' AS candidate_centroid,
                ST_AsGeoJSON(e.centroid)::jsonb AS entity_centroid,
                e.name AS entity_name
           FROM decided d
           LEFT JOIN import_candidate c ON c.id = d.candidate_id
           LEFT JOIN entity e ON e.id = d.entity_id",
    )
    .bind(run_id)
    .bind(candidate_id)
    .bind(&body.resolution)
    .bind(body.entity_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| {
        Problem::new(
            ProblemType::NotFound,
            "No conflation row for that candidate in this run.",
        )
    })?;

    // A skipped candidate stops being promotable; a merged or new one stays valid.
    if body.resolution == "skip" {
        sqlx::query(
            "UPDATE import_candidate SET state = 'rejected', reject_reason = 'Skipped by a reviewer.', updated_at = now()
              WHERE id = $1 AND state = 'valid'",
        )
        .bind(candidate_id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    } else {
        sqlx::query(
            "UPDATE import_candidate SET state = 'valid', reject_reason = NULL, updated_at = now()
              WHERE id = $1 AND state = 'rejected'",
        )
        .bind(candidate_id)
        .execute(&state.pool)
        .await
        .map_err(internal)?;
    }
    imports::refresh_counts(&state.pool, run_id)
        .await
        .map_err(internal)?;

    Ok(Json(imports::ConflationView {
        id: updated.0,
        candidate_id: updated.1,
        entity_id: updated.2,
        score: updated.3,
        resolution: updated.4,
        reason: updated.5,
        candidate_centroid: updated.6,
        entity_centroid: updated.7,
        entity_name: updated.8,
    })
    .into_response())
}

/// `POST /v1/imports/{runId}/publish`
async fn publish_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<Uuid>,
    body: axum::body::Bytes,
) -> Result<Response, Problem> {
    require(
        &state,
        &headers,
        SCOPE_REVIEW,
        programme_of(&state, run_id).await,
    )
    .await?;
    let requested: PublishRequest = super::optional_body(body)?;
    let max_candidates = requested
        .max_candidates
        .unwrap_or(i64::from(myota_limits::MAX_PROMOTION_BATCH_CANDIDATES));

    // `> 300` is refused rather than clamped: a caller that asked for 1 000 candidates
    // believes it is publishing 1 000, and publishing 300 would be a partial answer to a
    // question nobody asked. The limit is the contract's, and the constant is `libs/limits`.
    if max_candidates < 1
        || max_candidates > i64::from(myota_limits::MAX_PROMOTION_BATCH_CANDIDATES)
    {
        return Err(Problem::new(
            ProblemType::ValidationFailed,
            format!(
                "maxCandidates must be between 1 and {}.",
                myota_limits::MAX_PROMOTION_BATCH_CANDIDATES
            ),
        ));
    }

    let run = imports::load_run(&state.pool, run_id).await?;
    imports::ensure_publishable(&state.pool, &run).await?;

    let queued = imports::queue_publish(&state.pool, run_id, max_candidates).await?;
    Ok((axum::http::StatusCode::ACCEPTED, Json(queued)).into_response())
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn human_bytes(bytes: u64) -> String {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    if bytes >= GIB {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes} bytes")
    }
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an import query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}
