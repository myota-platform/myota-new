//! The platform's own state, as this service alone can know it.
//!
//! One read for the Operations screen. Everything here is a query against a table that
//! exists — a number on an operations screen that is not a row somewhere is a number nobody
//! can act on, and inventing one would be worse than omitting it.
//!
//! ## Why this is `core`'s endpoint and not one platform-wide one
//!
//! No service may read another's database (ADR-0001), so no service can answer "how many
//! notifications are stuck" *and* "how many imports are in flight". The console asks each
//! service and merges, which is the same rule that lets a screen make two calls rather than
//! a chain of synchronous hops.
//!
//! ## The figures worth watching
//!
//! Two, and both are ages rather than counts: the oldest unpublished outbox event (a relay
//! that stopped) and the oldest undecided callsign (a queue nobody is working). A count tells
//! you how much; an age tells you whether it is moving.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{json, Value};

use crate::http::{principal_from, require_scope, AppState};
use crate::problem::{Problem, ProblemType};

/// The platform's own state is audit-grade read access: the two roles that hold
/// `audit.read` — `platform_admin` and `auditor` — are the two that would be asked to
/// diagnose a problem, and a support administrator is deliberately not one of them.
const SCOPE_AUDIT: &str = "audit.read";

/// Builds the routes this module owns.
pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/v1/admin/operations", get(read_operations))
}

/// One row of the job table, by kind.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobKindSummary {
    /// The job kind.
    pub kind: String,
    /// Waiting, including a job waiting for a retry.
    pub queued: i64,
    /// Claimed by a replica and running.
    pub leased: i64,
    /// Finished, ever.
    pub done: i64,
    /// Exhausted its attempts. Needs a person.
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
    /// Why it died, in the words of whatever failed.
    pub reason: String,
    /// When it was written.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// The outbox, from the relay's point of view.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outbox {
    /// Written and not yet published.
    pub unpublished: i64,
    /// Age of the oldest unpublished event, or null when there is none.
    pub oldest_age_seconds: Option<i64>,
}

/// Everything the screen shows about `core`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Always `core`.
    pub service: &'static str,
    /// When the queries ran.
    pub generated_at: chrono::DateTime<chrono::Utc>,
    /// The service's own event log.
    pub outbox: Outbox,
    /// The job table by kind.
    pub jobs: Vec<JobKindSummary>,
    /// The dead letters, counted and listed.
    pub dead_letters: DeadLetters,
    /// Figures that are this service's own.
    pub domain: Value,
}

/// The dead-letter table, counted and sampled.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeadLetters {
    /// How many, ever.
    pub count: i64,
    /// The five most recent.
    pub recent: Vec<DeadLetter>,
}

/// `GET /v1/admin/operations`
async fn read_operations(
    State(state): State<AppState>,
    peer: axum::Extension<crate::http::PeerAddress>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    let principal = principal_from(&state, &headers, peer.0 .0.as_ref()).await?;
    require_scope(&state, &principal, SCOPE_AUDIT).await?;

    Ok(Json(Snapshot {
        service: "core",
        generated_at: chrono::Utc::now(),
        outbox: outbox(&state.pool).await?,
        jobs: jobs(&state.pool).await?,
        dead_letters: dead_letters(&state.pool).await?,
        domain: domain(&state.pool).await?,
    })
    .into_response())
}

/// The outbox's unpublished tail.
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

/// The job table by kind.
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

/// The dead-letter table, counted and sampled.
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
           FROM ops.dead_letter
          ORDER BY created_at DESC
          LIMIT 5",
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

/// The figures that are `core`'s own.
async fn domain(pool: &sqlx::PgPool) -> Result<Value, Problem> {
    let accounts = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        "SELECT count(*),
                count(*) FILTER (WHERE status = 'active'),
                count(*) FILTER (WHERE status = 'pending'),
                count(*) FILTER (WHERE status = 'closed')
           FROM account",
    )
    .fetch_one(pool)
    .await
    .map_err(internal)?;

    // The review queue's age, not just its depth: a hundred claims that arrived today is a
    // busy day, and ten that have waited a month is a queue nobody is working.
    let callsigns = sqlx::query_as::<_, (i64, Option<f64>)>(
        "SELECT count(*), EXTRACT(EPOCH FROM (now() - min(created_at)))::float8
           FROM callsign WHERE lifecycle_status = 'UNVERIFIED'",
    )
    .fetch_one(pool)
    .await
    .map_err(internal)?;

    let notifications = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        "SELECT count(*) FILTER (WHERE status = 'queued'),
                count(*) FILTER (WHERE status = 'sent'),
                count(*) FILTER (WHERE status = 'failed'),
                count(*) FILTER (WHERE status IN ('dead', 'bounced'))
           FROM notification",
    )
    .fetch_one(pool)
    .await
    .map_err(internal)?;

    let suppressions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM email_suppression WHERE released_at IS NULL")
            .fetch_one(pool)
            .await
            .map_err(internal)?;

    let programmes = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT count(*) FILTER (WHERE status = 'draft'),
                count(*) FILTER (WHERE status = 'active'),
                count(*) FILTER (WHERE status = 'archived')
           FROM programme",
    )
    .fetch_one(pool)
    .await
    .map_err(internal)?;

    // The last day, by type, most frequent first. This is the one figure that would show a
    // credential-stuffing attempt without anybody opening a log — and the rare type is the
    // one that matters, so the list is bounded by reality (a dozen types a day) and not to
    // a top-ten that would drop a new failure the day it appears.
    let events = sqlx::query_as::<_, (String, i64)>(
        "SELECT event_type, count(*)
           FROM security_event
          WHERE occurred_at > now() - interval '1 day'
          GROUP BY event_type
          ORDER BY count(*) DESC, event_type
          LIMIT 50",
    )
    .fetch_all(pool)
    .await
    .map_err(internal)?;

    Ok(json!({
        "accounts": {
            "total": accounts.0,
            "active": accounts.1,
            "pending": accounts.2,
            "closed": accounts.3,
        },
        "callsigns": {
            "awaitingVerification": callsigns.0,
            "oldestAgeSeconds": callsigns.1.map(|seconds| seconds.round() as i64),
        },
        "notifications": {
            "queued": notifications.0,
            "sent": notifications.1,
            "failed": notifications.2,
            "dead": notifications.3,
        },
        "suppressions": suppressions,
        "programmes": {
            "draft": programmes.0,
            "active": programmes.1,
            "archived": programmes.2,
        },
        "securityEvents": events
            .into_iter()
            .map(|(event_type, count)| json!({ "type": event_type, "count": count }))
            .collect::<Vec<_>>(),
    }))
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an operations query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not gather its operational state.",
    )
}
