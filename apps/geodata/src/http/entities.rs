//! The entity surface this chunk needs: retiring a place.
//!
//! The rest of `/v1/entities` — reads, edits, attachments, proposals — belongs to the
//! participant chunks (P3, P4) and to the review screens that grow around them. What A8 owes
//! is the terminal transition: an entity leaves the catalogue, `activity` is told, and the
//! activations that used it keep their history.

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::{require, AppState, SCOPE_REVIEW};
use crate::problem::{Problem, ProblemType};

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/v1/entities/{entity_id}/retire", post(retire_entity))
}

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
    body: Option<Json<RetireRequest>>,
) -> Result<Response, Problem> {
    let requested = body.map(|Json(body)| body).unwrap_or_default();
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

/// The contract's `EntitySummary`.
async fn summary(state: &AppState, entity_id: Uuid) -> Result<serde_json::Value, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            Uuid,
            String,
            String,
            String,
            f64,
            f64,
            i32,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT id, programme_id, entity_type_code, name, status,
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
        "status": row.4,
        "centroid": { "type": "Point", "coordinates": [row.5, row.6] },
        "revision": row.7,
        "updatedAt": row.8,
    }))
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an entity query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}
