//! The import pipeline's data: upload sessions, runs, candidates, conflation, promotion.
//!
//! Everything in this module talks to `myota_geo` and returns typed values; the HTTP
//! handlers in `http/imports` add authentication and status codes, and the worker calls
//! the same functions. A transition written twice — once for the API and once for the
//! worker — is a transition that disagrees with itself the first time one side is edited.
//!
//! ## The state machine, as the schema spells it
//!
//! `uploaded → running → review → running (stage=publish) → published`, with `failed` and
//! `cancelled` terminal and reachable from any non-terminal state. The design document's
//! `queued`/`publishing`/`completed` are the same states under the names the DDL and the
//! contract use: the table is the mechanism, and a document that names states the
//! constraint rejects is a document that lies.
//!
//! Cancellation is a flag: the API sets `cancelled`, the worker reads the status between
//! batches and stops. There is no `cancelling` state and no queue to drain.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::problem::{Problem, ProblemType};

/// The counters a run carries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    /// Every feature the source produced, valid or not.
    pub total: i64,
    /// Features that passed validation.
    pub valid: i64,
    /// Features that did not, each with an `import_error` row.
    pub invalid: i64,
    /// Candidates a reviewer decided to merge into an existing entity.
    pub merged: i64,
    /// Candidates that will be new entities.
    pub new: i64,
}

/// A run, as a client sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunView {
    /// The run.
    pub id: Uuid,
    /// Where the bytes came from.
    pub source_id: Uuid,
    /// Which programme the entities belong to.
    pub programme_id: Uuid,
    /// The exact bytes, as a snapshot.
    pub snapshot_id: Option<Uuid>,
    /// `upload`, `normalise`, `validate`, `conflate` or `publish`.
    pub stage: String,
    /// `uploaded`, `running`, `review`, `published`, `failed` or `cancelled`.
    pub status: String,
    /// The counters.
    pub counts: Counts,
    /// When the worker first claimed it.
    pub started_at: Option<DateTime<Utc>>,
    /// When it reached a terminal state.
    pub finished_at: Option<DateTime<Utc>>,
}

/// A candidate, as the review screen sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateView {
    /// The candidate.
    pub id: Uuid,
    /// The source's identifier for the feature.
    pub source_feature_id: String,
    /// `pending`, `valid`, `invalid`, `duplicate`, `promoted` or `rejected`.
    pub state: String,
    /// Why it is invalid, when it is.
    pub reject_reason: Option<String>,
    /// The name a person reads.
    pub name: Option<String>,
    /// The centroid, as a GeoJSON Point, when the geometry parsed.
    pub centroid: Option<Value>,
}

/// A conflation row.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflationView {
    /// The row.
    pub id: Uuid,
    /// The candidate it is about.
    pub candidate_id: Uuid,
    /// The entity it may match.
    pub entity_id: Option<Uuid>,
    /// How similar, 0–1.
    pub score: f64,
    /// `new`, `merge`, `skip` or `unresolved`.
    pub resolution: String,
    /// The components that produced the score, so a reviewer sees why.
    pub reason: Value,
    /// The imported feature's centroid, as a GeoJSON Point — the near end of the proposed
    /// match. Carried here rather than joined from the candidates page on the client: a run
    /// can stage more candidates than one page holds, and a map that drew lines only for the
    /// candidates it happened to have paginated would be quietly wrong about the rest.
    pub candidate_centroid: Option<Value>,
    /// The matched entity's centroid, when it still has one. The public entity read refuses an
    /// unpublished entity, so the review screen cannot fetch this itself.
    pub entity_centroid: Option<Value>,
    /// The matched entity's name, so a reviewer sees *which* place without a second request.
    pub entity_name: Option<String>,
}

/// An error row.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorView {
    /// The row.
    pub id: Uuid,
    /// The candidate it is about, when it is about one.
    pub candidate_id: Option<Uuid>,
    /// `error` or `warning`.
    pub severity: String,
    /// A stable code, so a systematic problem is a pattern rather than 4 000 rows.
    pub code: String,
    /// What happened, in a sentence.
    pub message: String,
}

/// A snapshot, which is what `POST /v1/imports` needs.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The snapshot.
    pub id: Uuid,
    /// Its source.
    pub source_id: Uuid,
    /// The object key the bytes live at.
    pub object_key: String,
    /// The SHA-256 the client declared and the bytes were verified against.
    pub checksum: String,
}

/// An upload session.
#[derive(Debug, Clone)]
pub struct UploadSession {
    /// The session, which is also the object key's id.
    pub id: Uuid,
    /// Its source.
    pub source_id: Uuid,
    /// `imports/<id>/source`.
    pub object_key: String,
    /// The multipart upload id storage assigned. `None` on a session created before this
    /// column existed, which only a migration fixture can be.
    pub upload_id: Option<String>,
    /// The size the client declared.
    pub size_bytes: i64,
    /// The checksum the client declared.
    pub checksum: String,
    /// `open`, `completed`, `aborted` or `expired`.
    pub state: String,
    /// When it stops being usable.
    pub expires_at: DateTime<Utc>,
}

// ── reads ─────────────────────────────────────────────────────────────────────

/// Loads one run, or 404.
pub async fn load_run(pool: &PgPool, run_id: Uuid) -> Result<RunView, Problem> {
    let row = sqlx::query_as::<_, (Uuid, Uuid, Uuid, Option<Uuid>, String, String, Value, Option<DateTime<Utc>>, Option<DateTime<Utc>>)>(
        "SELECT id, source_id, programme_id, snapshot_id, stage, status, counts, started_at, finished_at
           FROM import_run WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No import run with that id."))?;

    Ok(RunView {
        id: row.0,
        source_id: row.1,
        programme_id: row.2,
        snapshot_id: row.3,
        stage: row.4,
        status: row.5,
        counts: serde_json::from_value(row.6).unwrap_or_default(),
        started_at: row.7,
        finished_at: row.8,
    })
}

/// Loads one upload session, or 404.
pub async fn load_upload(pool: &PgPool, session_id: Uuid) -> Result<UploadSession, Problem> {
    let row = sqlx::query_as::<
        _,
        (
            Uuid,
            Uuid,
            String,
            Option<String>,
            i64,
            String,
            String,
            DateTime<Utc>,
        ),
    >(
        "SELECT id, source_id, object_key, upload_id, size_bytes, checksum, state, expires_at
           FROM upload_session WHERE id = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No upload session with that id."))?;

    Ok(UploadSession {
        id: row.0,
        source_id: row.1,
        object_key: row.2,
        upload_id: row.3,
        size_bytes: row.4,
        checksum: row.5,
        state: row.6,
        expires_at: row.7,
    })
}

/// Loads a snapshot and checks it belongs to `source_id`.
pub async fn load_snapshot(
    pool: &PgPool,
    snapshot_id: Uuid,
    source_id: Uuid,
) -> Result<Snapshot, Problem> {
    let row = sqlx::query_as::<_, (Uuid, Uuid, String, String)>(
        "SELECT id, source_id, object_key, checksum FROM source_snapshot WHERE id = $1",
    )
    .bind(snapshot_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No snapshot with that id."))?;

    if row.1 != source_id {
        return Err(Problem::new(
            ProblemType::NotFound,
            "That snapshot belongs to a different source.",
        ));
    }
    Ok(Snapshot {
        id: row.0,
        source_id: row.1,
        object_key: row.2,
        checksum: row.3,
    })
}

/// The source's declared format and whether it exists.
/// The source's format and the category its records default to when the file names none.
pub async fn source_format_and_category(
    pool: &PgPool,
    source_id: Uuid,
) -> Result<(String, Option<String>), Problem> {
    sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT default_format, default_category FROM source WHERE id = $1",
    )
    .bind(source_id)
    .fetch_optional(pool)
    .await
    .map_err(internal)?
    .ok_or_else(|| Problem::new(ProblemType::NotFound, "No data source with that id."))
}

pub async fn source_format(pool: &PgPool, source_id: Uuid) -> Result<String, Problem> {
    sqlx::query_scalar::<_, String>("SELECT default_format FROM source WHERE id = $1")
        .bind(source_id)
        .fetch_optional(pool)
        .await
        .map_err(internal)?
        .ok_or_else(|| Problem::new(ProblemType::NotFound, "No data source with that id."))
}

// ── transitions ───────────────────────────────────────────────────────────────

/// Creates a run and queues `import.preprocess` **in one transaction**.
///
/// The job is the queue: there is no broker, and a run whose job was not written would sit
/// in `uploaded` forever with nothing to notice it. One transaction is what makes "queued"
/// true the moment the response returns.
/// Creates a run and queues it.
///
/// `snapshot_id` is `None` for a remote format: there is no uploaded file, and the worker fetches
/// the source into a snapshot of its own before reading it (ADR-0027). For a local format it is
/// required, and the snapshot has to belong to the source.
pub async fn create_run(
    pool: &PgPool,
    source_id: Uuid,
    programme_id: Uuid,
    snapshot_id: Option<Uuid>,
) -> Result<RunView, Problem> {
    let snapshot = match snapshot_id {
        Some(snapshot_id) => Some(load_snapshot(pool, snapshot_id, source_id).await?),
        None => {
            // A run without a snapshot is only meaningful for a remote source. Refusing here
            // rather than in the worker is what makes the console show the error at the click
            // that caused it.
            let format = source_format(pool, source_id).await?;
            if !crate::adapters::is_remote(&format) {
                return Err(Problem::new(
                    ProblemType::ValidationFailed,
                    format!(
                        "This source is {format}, which is read from an uploaded file: upload one \
                         and pass its snapshotId. A run without a snapshot is for a remote \
                         source (wfs_geojson or arcgis), which the worker fetches itself."
                    ),
                ));
            }
            None
        }
    };

    let run_id = Uuid::new_v4();
    let mut transaction = pool.begin().await.map_err(internal)?;

    sqlx::query(
        "INSERT INTO import_run (id, source_id, programme_id, snapshot_id, stage, status)
         VALUES ($1, $2, $3, $4, 'upload', 'uploaded')",
    )
    .bind(run_id)
    .bind(source_id)
    .bind(programme_id)
    .bind(snapshot.as_ref().map(|snapshot| snapshot.id))
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;

    // The job is inserted on the same connection as the run, so "queued" is true the
    // moment the response returns; a run whose job was not written would wait forever with
    // nothing to notice it.
    sqlx::query("INSERT INTO ops.job (id, kind, payload) VALUES ($1, 'import.preprocess', $2)")
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({ "runId": run_id }))
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;

    transaction.commit().await.map_err(internal)?;

    load_run(pool, run_id).await
}

/// Marks a run cancelled and discards its candidates.
///
/// Refused once anything was published: the entities exist, and cancelling the run that
/// created them would hide the record rather than undo the publication.
pub async fn cancel_run(pool: &PgPool, run_id: Uuid) -> Result<RunView, Problem> {
    let run = load_run(pool, run_id).await?;
    match run.status.as_str() {
        "cancelled" => return Ok(run),
        "published" => {
            return Err(Problem::new(
                ProblemType::Conflict,
                "That run is published. Its entities are in the catalogue; retiring them is a separate decision.",
            ))
        }
        "failed" => {
            return Err(Problem::new(
                ProblemType::Conflict,
                "That run has already failed; there is nothing to stop.",
            ))
        }
        _ => {}
    }

    let mut transaction = pool.begin().await.map_err(internal)?;
    sqlx::query(
        "UPDATE import_run
            SET status = 'cancelled', finished_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(run_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    // Candidates go with the run: a cancelled run's review queue is not a record anybody
    // needs, and keeping it would make "reviewable candidates" ambiguous.
    sqlx::query("DELETE FROM import_candidate WHERE run_id = $1")
        .bind(run_id)
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;

    load_run(pool, run_id).await
}

/// Refuses a publish when the run is not in `review`, or names the undecided count.
pub async fn ensure_publishable(pool: &PgPool, run: &RunView) -> Result<(), Problem> {
    if run.status != "review" {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "Only a run in review can be published; this one is {}.",
                run.status
            ),
        ));
    }
    let unresolved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM conflation_candidate
          WHERE run_id = $1 AND resolution = 'unresolved'",
    )
    .bind(run.id)
    .fetch_one(pool)
    .await
    .map_err(internal)?;

    if unresolved > 0 {
        return Err(Problem::new(
            ProblemType::Conflict,
            format!(
                "{unresolved} candidate(s) still have an undecided match. Publishing now would double the catalogue: decide each one, or skip it."
            ),
        ));
    }
    Ok(())
}

/// Moves a run into `running`/`publish` and queues one promotion job.
pub async fn queue_publish(
    pool: &PgPool,
    run_id: Uuid,
    max_candidates: i64,
) -> Result<RunView, Problem> {
    let mut transaction = pool.begin().await.map_err(internal)?;
    sqlx::query(
        "UPDATE import_run SET status = 'running', stage = 'publish', updated_at = now()
          WHERE id = $1",
    )
    .bind(run_id)
    .execute(&mut *transaction)
    .await
    .map_err(internal)?;
    sqlx::query("INSERT INTO ops.job (id, kind, payload) VALUES ($1, 'import.publish', $2)")
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({ "runId": run_id, "maxCandidates": max_candidates }))
        .execute(&mut *transaction)
        .await
        .map_err(internal)?;
    transaction.commit().await.map_err(internal)?;
    load_run(pool, run_id).await
}

/// Records a terminal state and publishes `geodata.import.completed.v1`.
///
/// The event goes to `core`, which turns it into an administrator notification: geodata
/// does not send mail, and an import that finished while nobody was watching is exactly
/// what a notification is for.
pub async fn finish_run(
    pool: &PgPool,
    run_id: Uuid,
    status: &str,
    counts: &Counts,
) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "UPDATE import_run SET status = $2, finished_at = now(), updated_at = now(),
                counts = $3
          WHERE id = $1",
    )
    .bind(run_id)
    .bind(status)
    .bind(serde_json::to_value(counts).unwrap_or_else(|_| serde_json::json!({})))
    .execute(&mut *transaction)
    .await?;

    let row: Option<(Uuid, Uuid)> =
        sqlx::query_as("SELECT source_id, programme_id FROM import_run WHERE id = $1")
            .bind(run_id)
            .fetch_optional(&mut *transaction)
            .await?;

    if let Some((source_id, programme_id)) = row {
        let event = myota_ops::Event::new(
            "geodata.import.completed.v1",
            format!("import:{run_id}"),
            serde_json::json!({
                "runId": run_id,
                "sourceId": source_id,
                "programmeId": programme_id,
                "status": status,
                "counts": {
                    "total": counts.total,
                    "valid": counts.valid,
                    "invalid": counts.invalid,
                    "merged": counts.merged,
                    "new": counts.new,
                },
            }),
        );
        myota_ops::outbox::enqueue(&mut transaction, &event)
            .await
            .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
    }

    transaction.commit().await
}

/// Recomputes a run's counters from its rows and stores them.
///
/// Recomputed rather than incremented: an increment that runs twice — a retried batch, a
/// reclaimed job — is a count that drifts from the rows it claims to summarise, and this is
/// one query per run rather than one per feature.
pub async fn refresh_counts(pool: &PgPool, run_id: Uuid) -> Result<Counts, sqlx::Error> {
    // `promoted` counts as valid: publication changes a candidate's state, and a run's
    // counters are the record of what it contained. Counting only `valid` made a published
    // run report "0 valid, 0 new" — its own history erased by the act of publishing it.
    let row: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM import_candidate WHERE run_id = $1) AS total,
            (SELECT count(*) FROM import_candidate WHERE run_id = $1
              AND state IN ('valid', 'promoted')) AS valid,
            (SELECT count(*) FROM import_candidate WHERE run_id = $1 AND state = 'invalid') AS invalid,
            (SELECT count(*) FROM import_candidate c
               JOIN conflation_candidate k ON k.candidate_id = c.id
              WHERE c.run_id = $1 AND c.state IN ('valid', 'promoted')
                AND k.resolution = 'merge') AS merged,
            (SELECT count(*) FROM import_candidate c
               LEFT JOIN conflation_candidate k ON k.candidate_id = c.id
              WHERE c.run_id = $1 AND c.state IN ('valid', 'promoted')
                AND (k.id IS NULL OR k.resolution = 'new')) AS new",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await?;

    let counts = Counts {
        total: row.0,
        valid: row.1,
        invalid: row.2,
        merged: row.3,
        new: row.4,
    };
    sqlx::query("UPDATE import_run SET counts = $2, updated_at = now() WHERE id = $1")
        .bind(run_id)
        .bind(serde_json::to_value(&counts).unwrap_or_else(|_| serde_json::json!({})))
        .execute(pool)
        .await?;
    Ok(counts)
}

/// Whether the run was cancelled while the worker was working.
pub async fn is_cancelled(pool: &PgPool, run_id: Uuid) -> Result<bool, sqlx::Error> {
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM import_run WHERE id = $1")
        .bind(run_id)
        .fetch_optional(pool)
        .await?;
    Ok(matches!(status.as_deref(), Some("cancelled")))
}

fn internal(error: sqlx::Error) -> Problem {
    tracing::error!(%error, "an import query failed");
    Problem::new(
        ProblemType::Internal,
        "The service could not complete the request.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_serialise_with_the_contract_names() {
        let counts = Counts {
            total: 10,
            valid: 9,
            invalid: 1,
            merged: 2,
            new: 7,
        };
        let value = serde_json::to_value(&counts).expect("serialises");
        assert_eq!(value["total"], 10);
        assert_eq!(value["valid"], 9);
        assert_eq!(value["invalid"], 1);
        assert_eq!(value["merged"], 2);
        assert_eq!(value["new"], 7);
    }

    #[test]
    fn a_run_serialises_with_camel_case_keys() {
        let run = RunView {
            id: Uuid::nil(),
            source_id: Uuid::nil(),
            programme_id: Uuid::nil(),
            snapshot_id: None,
            stage: "review".to_string(),
            status: "review".to_string(),
            counts: Counts::default(),
            started_at: None,
            finished_at: None,
        };
        let value = serde_json::to_value(&run).expect("serialises");
        assert!(value.get("sourceId").is_some(), "{value}");
        assert!(value.get("snapshotId").is_some(), "{value}");
    }
}
