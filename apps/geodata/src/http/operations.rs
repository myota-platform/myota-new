//! The catalogue's own state, as `geodata` alone can know it.
//!
//! The other half of the Operations screen. `core` answers for accounts and notifications;
//! this answers for imports, review queues and the spatial catalogue — and neither can
//! answer the other's question, because no service reads another's database (ADR-0001).
//!
//! Every figure is a query. The two ages — the oldest run waiting for review, and the oldest
//! unresolved conflated match — are the ones that mean something: a depth says how much
//! work there is, an age says whether anybody is doing it.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{json, Value};

use super::{require, AppState};
use crate::problem::{Problem, ProblemType};

/// The platform's own state is audit-grade read access, held by `platform_admin` and
/// `auditor`. The decision is `core`'s, asked through `/internal/authorize`.
const SCOPE_AUDIT: &str = "audit.read";

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/v1/admin/catalogue/operations", get(read_operations))
}

/// One row of the job table, by kind.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobKindSummary {
    /// The job kind.
    pub kind: String,
    /// Waiting, including a job waiting for a retry.
    pub queued: i64,
    /// Claimed by the worker.
    pub leased: i64,
    /// Finished, ever.
    pub done: i64,
    /// Exhausted its attempts.
    pub dead: i64,
}

/// A row that exhausted its attempts.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeadLetter {
    /// The row.
    pub id: uuid::Uuid,
    /// The table it came from.
    pub source_table: String,
    /// The record it is about.
    pub ref_id: uuid::Uuid,
    /// Why it died.
    pub reason: String,
    /// When it was written.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// The outbox's unpublished tail.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outbox {
    /// Written and not yet published.
    pub unpublished: i64,
    /// Age of the oldest, when there is one.
    pub oldest_age_seconds: Option<i64>,
}

/// The dead letters, counted and sampled.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeadLetters {
    /// How many, ever.
    pub count: i64,
    /// The five most recent.
    pub recent: Vec<DeadLetter>,
}

/// One run, as the operations panel lists it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentRun {
    /// The run.
    pub id: uuid::Uuid,
    /// Which programme it imports into.
    pub programme_id: uuid::Uuid,
    /// Its status.
    pub status: String,
    /// Its stage.
    pub stage: String,
    /// The counters it finished with.
    pub counts: Value,
    /// When it was created.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Everything the screen shows about `geodata`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Always `geodata`.
    pub service: &'static str,
    /// When the queries ran.
    pub generated_at: chrono::DateTime<chrono::Utc>,
    /// The service's own event log.
    pub outbox: Outbox,
    /// The job table by kind.
    pub jobs: Vec<JobKindSummary>,
    /// The dead letters.
    pub dead_letters: DeadLetters,
    /// Figures that are this service's own.
    pub domain: Value,
}

/// `GET /v1/admin/catalogue/operations`
///
/// Not `/v1/admin/operations`: that is `core`'s, and under `/v1/admin/` the gateway routes
/// on three segments, so one path cannot be owned by two services.
async fn read_operations(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    // Resolved against `core`'s published keys, decided on by `core` — the same path every
    // other authenticated route takes. No programme: the platform's state is not scoped to
    // one, and `audit.read` is a role-level grant.
    require(&state, &headers, SCOPE_AUDIT, None).await?;

    let runs = sqlx::query_as::<_, (String, i64)>(
        "SELECT status, count(*) FROM import_run GROUP BY status ORDER BY status",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;
    let by_status: serde_json::Map<String, Value> = runs
        .into_iter()
        .map(|(status, count)| (status, json!(count)))
        .collect();

    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run WHERE status IN ('uploaded', 'running')",
    )
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    // The review queue: how many candidates, and how long the oldest has waited. A candidate
    // is `valid` when it is ready for a decision; `promoted` and `rejected` are done.
    let candidates = sqlx::query_as::<_, (i64, Option<f64>)>(
        "SELECT count(*),
                EXTRACT(EPOCH FROM (now() - min(created_at)))::float8
           FROM import_candidate
          WHERE state = 'valid'",
    )
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    let unresolved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM conflation_candidate WHERE resolution = 'unresolved'",
    )
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    let entities = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        "SELECT count(*) FILTER (WHERE status = 'published'),
                count(*) FILTER (WHERE status = 'retired'),
                count(*) FILTER (WHERE status = 'draft'),
                count(*) FILTER (WHERE status = 'in_review')
           FROM entity",
    )
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;

    let recent = sqlx::query_as::<
        _,
        (
            uuid::Uuid,
            uuid::Uuid,
            String,
            String,
            Value,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT id, programme_id, status, stage, counts, created_at
           FROM import_run ORDER BY created_at DESC LIMIT 5",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(internal)?;

    let domain = json!({
        "runs": {
            "active": active,
            "byStatus": by_status,
        },
        "candidates": {
            "awaitingReview": candidates.0,
            "oldestAgeSeconds": candidates.1.map(|seconds| seconds.round() as i64),
        },
        "conflations": { "unresolved": unresolved },
        "entities": {
            "published": entities.0,
            "retired": entities.1,
            "draft": entities.2,
            "inReview": entities.3,
        },
        "recentRuns": recent
            .into_iter()
            .map(|(id, programme_id, status, stage, counts, created_at)| RecentRun {
                id,
                programme_id,
                status,
                stage,
                counts,
                created_at,
            })
            .collect::<Vec<_>>(),
    });

    Ok(Json(Snapshot {
        service: "geodata",
        generated_at: chrono::Utc::now(),
        outbox: outbox(&state.pool).await?,
        jobs: jobs(&state.pool).await?,
        dead_letters: dead_letters(&state.pool).await?,
        domain,
    })
    .into_response())
}

async fn outbox(pool: &sqlx::PgPool) -> Result<Outbox, Problem> {
    let row = sqlx::query_as::<_, (i64, Option<f64>)>(
        "SELECT count(*),
                EXTRACT(EPOCH FROM (now() - min(created_at)))::float8
           FROM ops.outbox_event
          WHERE published_at IS NULL",
    )
    .fetch_one(pool)
    .await
    .map_err(internal)?;
    Ok(Outbox {
        unpublished: row.0,
        oldest_age_seconds: row.1.map(|seconds| seconds.round() as i64),
    })
}

async fn jobs(pool: &sqlx::PgPool) -> Result<Vec<JobKindSummary>, Problem> {
    let rows = sqlx::query_as::<_, (String, i64, i64, i64, i64)>(
        "SELECT kind,
                count(*) FILTER (WHERE state = 'queued'),
                count(*) FILTER (WHERE state = 'leased'),
                count(*) FILTER (WHERE state = 'done'),
                count(*) FILTER (WHERE state = 'dead')
           FROM ops.job
          GROUP BY kind
          ORDER BY count(*) FILTER (WHERE state IN ('queued', 'leased', 'dead')) DESC, kind",
    )
    .fetch_all(pool)
    .await
    .map_err(internal)?;
    Ok(rows
        .into_iter()
        .map(|(kind, queued, leased, done, dead)| JobKindSummary {
            kind,
            queued,
            leased,
            done,
            dead,
        })
        .collect())
}

async fn dead_letters(pool: &sqlx::PgPool) -> Result<DeadLetters, Problem> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.dead_letter")
        .fetch_one(pool)
        .await
        .map_err(internal)?;
    let rows = sqlx::query_as::<
        _,
        (
            uuid::Uuid,
            String,
            uuid::Uuid,
            String,
            chrono::DateTime<chrono::Utc>,
        ),
    >(
        "SELECT id, source_table, ref_id, reason, created_at
           FROM ops.dead_letter ORDER BY created_at DESC LIMIT 5",
    )
    .fetch_all(pool)
    .await
    .map_err(internal)?;
    Ok(DeadLetters {
        count,
        recent: rows
            .into_iter()
            .map(
                |(id, source_table, ref_id, reason, created_at)| DeadLetter {
                    id,
                    source_table,
                    ref_id,
                    reason,
                    created_at,
                },
            )
            .collect(),
    })
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an operations query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not gather its operational state.",
    )
}
