//! The worker: one claim loop, four job kinds, no broker.
//!
//! ## Why a job table rather than a stream
//!
//! ADR-0004 removed the message broker. A job row is written in the same transaction as the
//! run that needs it, claimed with `FOR UPDATE SKIP LOCKED`, and leased to one replica. N
//! replicas take disjoint work; a crashed replica's lease simply expires and the job is
//! reclaimed. That is a durable queue without a second system to operate.
//!
//! ## The loop
//!
//! Claim up to `CONCURRENCY` jobs, run them, complete them. A failure records the attempt
//! and backs off; the job that exhausts its attempts becomes `dead` with a dead-letter row,
//! and the run it belonged to is failed with the same reason so the operator sees it in the
//! console rather than in a table they do not read.
//!
//! ## Cancellation
//!
//! The API sets `status = 'cancelled'`. The worker checks the run's status between batches,
//! so a 4 000-feature import stops within one batch of the request — no drain, no separate
//! state, no flag column to fall out of sync with the status beside it.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use serde_json::Value;
use sqlx::PgPool;
use std::sync::atomic::Ordering;
use uuid::Uuid;

use crate::catalogue::Catalogue;
use crate::config::Config;
use crate::imports;
use crate::processing;
use crate::s3::Client as Storage;

/// How many jobs one replica runs at once. One import already saturates a core, and the
/// deployment sets one replica for the worker, so this is a ceiling rather than a target.
const CONCURRENCY: i64 = 1;

/// The loop's idle wait. Short enough that a queued import starts promptly, long enough
/// that an idle worker is not a busy loop against the pooler.
const IDLE_WAIT_SECONDS: u64 = 2;

/// What a worker needs.
#[derive(Clone)]
pub struct Worker {
    /// The database.
    pub pool: PgPool,
    /// Configuration.
    pub config: Arc<Config>,
    /// Object storage, when it is configured.
    pub storage: Option<Arc<Storage>>,
    /// The category vocabulary.
    pub catalogue: Arc<Catalogue>,
    /// Jobs, leases and the outbox.
    pub store: myota_ops::Store,
    /// When this replica last fired the schedule tick, as a unix second. Not correctness: the
    /// unique slot index is; this only stops a query between every claim.
    last_tick: Arc<std::sync::atomic::AtomicI64>,
}

impl Worker {
    /// Builds a worker over a pool.
    #[must_use]
    pub fn new(pool: PgPool, config: Arc<Config>) -> Self {
        let storage = config.storage.as_ref().map(|storage| {
            Arc::new(Storage::new(
                storage.settings(),
                storage.imports_bucket.clone(),
            ))
        });
        let catalogue = Arc::new(Catalogue::new(&config));
        let store = myota_ops::Store::new(pool.clone());
        Self {
            pool,
            config,
            storage,
            catalogue,
            store,
            last_tick: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        }
    }

    /// Fetches a remote source into the imports bucket and records it as the snapshot.
    ///
    /// Called for a run whose source is `wfs_geojson` or `arcgis` and which therefore has no
    /// uploaded snapshot. The fetch is bounded and allowlisted by
    /// [`crate::adapters::remote`]; this function's job is the bookkeeping: store the bytes, hash
    /// them, write `source_snapshot`, point the run at it.
    ///
    /// A failed fetch **fails the run** with `format.fetch_failed` and returns `Ok(())`: retrying
    /// a job that failed against a remote service is a loop with no backoff, and the operator's
    /// repair — fix the URL or the allowlist, start a new run — is the same either way.
    async fn fetch_remote_snapshot(
        &self,
        run_id: Uuid,
        source_id: Uuid,
    ) -> Result<Uuid, WorkerError> {
        use sha2::{Digest as _, Sha256};

        let source = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT default_format, homepage FROM source WHERE id = $1",
        )
        .bind(source_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(WorkerError::Database)?;

        let Some((format, homepage)) = source else {
            return Err(WorkerError::Domain(
                "the run's source does not exist".to_string(),
            ));
        };

        // One helper so every refusal is both an `import_error` row (what the operator reads in
        // the console) and a job failure (which is what retries and, once exhausted, fails the
        // run). A transient network error should retry; this returns `Err` so it does.
        async fn refuse(
            worker: &Worker,
            run_id: Uuid,
            message: String,
        ) -> Result<Uuid, WorkerError> {
            let _ = processing::record_error(
                &worker.pool,
                run_id,
                None,
                "error",
                "format.fetch_failed",
                &message,
            )
            .await;
            Err(WorkerError::Domain(message))
        }

        if !crate::adapters::is_remote(&format) {
            return refuse(
                self,
                run_id,
                format!(
                    "The run has no snapshot and {format} is not a remote format, so there is \
                     nothing to fetch and nothing to read."
                ),
            )
            .await;
        }
        let Some(url) = homepage.filter(|value| !value.trim().is_empty()) else {
            return refuse(
                self,
                run_id,
                format!(
                    "The source has no homepage URL, so a {format} import has nothing to fetch. \
                     Set the source's URL, or upload a file instead."
                ),
            )
            .await;
        };

        let bytes = match crate::adapters::remote::fetch(&self.config.fetch, &format, &url).await {
            Ok(bytes) => bytes,
            Err(error) => return refuse(self, run_id, error.to_string()).await,
        };

        let Some(storage) = self.storage.clone() else {
            return Err(WorkerError::Domain(
                "object storage is not configured, so a fetched source cannot be stored"
                    .to_string(),
            ));
        };

        let checksum = hex::encode(Sha256::digest(&bytes));
        let snapshot_id = Uuid::new_v4();
        let key = format!("imports/remote/{snapshot_id}/source");
        let content_type = if format == "arcgis" {
            "application/json"
        } else {
            "application/geo+json"
        };
        storage
            .put_object(&key, bytes.clone(), content_type)
            .await
            .map_err(|error| WorkerError::Domain(error.to_string()))?;

        let mut transaction = self.pool.begin().await.map_err(WorkerError::Database)?;
        sqlx::query(
            "INSERT INTO source_snapshot (id, source_id, checksum, object_key)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(snapshot_id)
        .bind(source_id)
        .bind(&checksum)
        .bind(&key)
        .execute(&mut *transaction)
        .await
        .map_err(WorkerError::Database)?;
        sqlx::query("UPDATE import_run SET snapshot_id = $2, updated_at = now() WHERE id = $1")
            .bind(run_id)
            .bind(snapshot_id)
            .execute(&mut *transaction)
            .await
            .map_err(WorkerError::Database)?;
        transaction.commit().await.map_err(WorkerError::Database)?;

        tracing::info!(
            %run_id,
            %snapshot_id,
            bytes = bytes.len(),
            "worker: fetched a remote source into the snapshot"
        );
        Ok(snapshot_id)
    }

    /// Claims and runs at most one job. Returns whether there was one.
    ///
    /// `run` is this in a loop; tests call it directly, so an integration test exercises the
    /// same claim, dispatch and completion path the deployment does.
    pub async fn run_once(&self) -> bool {
        // The schedule tick, driven here rather than by a timer in the container: a test can
        // call this and watch a schedule fire, and a replica that was down catches up.
        self.tick_schedules().await;
        match self.store.claim(CONCURRENCY).await {
            Ok(jobs) if jobs.is_empty() => false,
            Ok(jobs) => {
                for job in jobs {
                    self.execute(job).await;
                }
                true
            }
            Err(error) => {
                tracing::error!(%error, "worker: claiming failed");
                false
            }
        }
    }

    /// Runs until the process is stopped.
    pub async fn run(self) {
        tracing::info!("worker: claiming jobs");
        loop {
            self.tick_schedules().await;
            match self.store.claim(CONCURRENCY).await {
                Ok(jobs) if jobs.is_empty() => {
                    tokio::time::sleep(std::time::Duration::from_secs(IDLE_WAIT_SECONDS)).await;
                }
                Ok(jobs) => {
                    for job in jobs {
                        self.execute(job).await;
                    }
                }
                Err(error) => {
                    // A database that cannot be reached is not a reason to exit: the replica
                    // would flap, and the lease on whatever it was doing would expire into a
                    // reclaim anyway.
                    tracing::error!(%error, "worker: claiming failed");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }
        }
    }

    /// Fires any due schedule, at most once every half minute.
    ///
    /// The throttle is per replica and not a correctness mechanism: two replicas firing the
    /// same slot is already handled by `ops.job`'s unique `(kind, scheduled_for)` index. It
    /// exists so a burst of jobs does not re-query the schedule table between every claim.
    async fn tick_schedules(&self) {
        let now = Utc::now().timestamp();
        let last = self.last_tick.load(Ordering::Relaxed);
        if now - last < 30 {
            return;
        }
        if self
            .last_tick
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        match crate::schedules::tick(&self.pool, Utc::now()).await {
            Ok(ticked) if ticked.fired > 0 => {
                tracing::info!(
                    considered = ticked.considered,
                    fired = ticked.fired,
                    "worker: schedules fired"
                );
            }
            Ok(_) => {}
            Err(error) => tracing::error!(%error, "worker: the schedule tick failed"),
        }
    }

    /// `import.refresh`: a schedule fired, so open a run for its source.
    ///
    /// The run carries **no snapshot**: the worker fetches a remote source itself, once, and
    /// records what it fetched (ADR-0027). A source that arrives by upload cannot be refreshed
    /// this way, and the API refuses to create such a schedule rather than letting this fail
    /// every night.
    async fn refresh(&self, job: &myota_ops::Job) -> Result<(), WorkerError> {
        let source_id: Uuid = job
            .payload
            .get("sourceId")
            .and_then(|value| value.as_str())
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or_else(|| WorkerError::Domain("the job names no source".to_string()))?;
        let programme_id: Uuid = job
            .payload
            .get("programmeId")
            .and_then(|value| value.as_str())
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or_else(|| WorkerError::Domain("the job names no programme".to_string()))?;

        // `create_run` writes the `import.preprocess` job in the same transaction as the run,
        // and refuses a source that is read from an uploaded file — which the API also refuses
        // when the schedule is created, so reaching that refusal here means a row was edited in
        // SQL.
        let run = crate::imports::create_run(&self.pool, source_id, programme_id, None)
            .await
            .map_err(|problem| WorkerError::Domain(problem.detail))?;
        tracing::info!(run = %run.id, %source_id, "worker: a schedule opened a run");
        Ok(())
    }

    /// Runs one job and records its outcome.
    async fn execute(&self, job: myota_ops::Job) {
        let outcome = match job.kind.as_str() {
            "import.preprocess" => self.preprocess(&job).await,
            "import.publish" => self.publish(&job).await,
            "import.refresh" => self.refresh(&job).await,
            other => {
                tracing::warn!(kind = %other, "worker: no handler for this job kind");
                Ok(())
            }
        };

        match outcome {
            Ok(()) => {
                if let Err(error) = self.store.complete(job.id).await {
                    tracing::error!(%error, job = %job.id, "worker: completing failed");
                }
            }
            Err(error) => {
                tracing::error!(%error, job = %job.id, kind = %job.kind, "worker: job failed");
                match self.store.fail(job.id, &error.to_string()).await {
                    Ok(true) => self.fail_run(&job, &error.to_string()).await,
                    Ok(false) => {}
                    Err(failure) => {
                        tracing::error!(%failure, job = %job.id, "worker: recording the failure failed")
                    }
                }
            }
        }
    }

    /// Marks the run a dead job belonged to as failed, so the console shows it.
    async fn fail_run(&self, job: &myota_ops::Job, reason: &str) {
        let Some(run_id) = job.payload.get("runId").and_then(Value::as_str) else {
            return;
        };
        let Ok(run_id) = Uuid::parse_str(run_id) else {
            return;
        };
        let counts = processing::counts(&self.pool, run_id)
            .await
            .unwrap_or_default();
        if let Err(error) = imports::finish_run(&self.pool, run_id, "failed", &counts).await {
            tracing::error!(%error, %run_id, "worker: marking the run failed");
            return;
        }
        let _ = processing::record_error(
            &self.pool,
            run_id,
            None,
            "error",
            "run.dead_letter",
            &format!("The job exhausted its attempts: {reason}"),
        )
        .await;
    }

    // ── import.preprocess ─────────────────────────────────────────────────────

    /// Normalises, validates and conflates one run.
    async fn preprocess(&self, job: &myota_ops::Job) -> Result<(), WorkerError> {
        let run_id = run_id_of(job)?;
        let run = imports::load_run(&self.pool, run_id)
            .await
            .map_err(|problem| WorkerError::Domain(problem.detail))?;

        // A run cancelled before the claim was cancelled on purpose; there is nothing to do.
        if run.status == "cancelled" {
            return Ok(());
        }
        // A remote source has no uploaded snapshot: it is fetched once, here, and stored as
        // the snapshot. That is what makes the run reproducible and the checksum meaningful —
        // streaming the service straight into the parser would record neither (ADR-0027).
        let snapshot_id = match run.snapshot_id {
            Some(snapshot_id) => snapshot_id,
            None => self.fetch_remote_snapshot(run_id, run.source_id).await?,
        };
        let snapshot = imports::load_snapshot(&self.pool, snapshot_id, run.source_id)
            .await
            .map_err(|problem| WorkerError::Domain(problem.detail))?;

        let (format, default_category) =
            imports::source_format_and_category(&self.pool, run.source_id)
                .await
                .map_err(|problem| WorkerError::Domain(problem.detail))?;
        if !crate::adapters::is_supported(&format) {
            // Every value in the contract's enum has an adapter (X17); this arm is what a value
            // added to the enum without one reaches, and it refuses by name rather than writing
            // an empty review queue and calling it success.
            let message = format!(
                "This source is {format}, which no adapter reads. Supported: GeoJSON, KML, GPX, \
                 shapefile (zip), OSM PBF, CSV with a WKT column, and the remote WFS and ArcGIS \
                 services."
            );
            processing::record_error(
                &self.pool,
                run_id,
                None,
                "error",
                "format.unsupported",
                &message,
            )
            .await
            .map_err(WorkerError::Database)?;
            let counts = processing::counts(&self.pool, run_id)
                .await
                .map_err(WorkerError::Database)?;
            imports::finish_run(&self.pool, run_id, "failed", &counts)
                .await
                .map_err(WorkerError::Database)?;
            return Ok(());
        }

        sqlx::query(
            "UPDATE import_run SET status = 'running', stage = 'normalise',
                    started_at = COALESCE(started_at, now()), updated_at = now()
              WHERE id = $1",
        )
        .bind(run_id)
        .execute(&self.pool)
        .await
        .map_err(WorkerError::Database)?;

        let storage = self.storage.clone().ok_or_else(|| {
            WorkerError::Domain("object storage is not configured for this deployment".to_string())
        })?;
        let catalogue = self
            .catalogue
            .active()
            .await
            .map_err(|error| WorkerError::Domain(error.to_string()))?;

        // The object is read on a blocking thread and parsed feature by feature: the parser
        // wants a synchronous `Read`, and a 1 GiB read on an executor worker starves it.
        let key = snapshot.object_key.clone();
        let declared_checksum = snapshot.checksum.clone();
        let (sender, mut receiver) = tokio::sync::mpsc::channel::<Batch>(4);
        let reader = tokio::task::spawn_blocking(move || {
            read_features(
                &storage,
                &key,
                &format,
                default_category.as_deref(),
                &sender,
            )
        });

        let mut total: i64 = 0;
        while let Some(batch) = receiver.recv().await {
            match batch {
                Batch::Features { position, features } => {
                    for (offset, (feature, problems)) in features.into_iter().enumerate() {
                        total += 1;
                        self.ingest(
                            run_id,
                            run.programme_id,
                            &catalogue,
                            position + offset,
                            feature,
                            problems,
                        )
                        .await?;
                    }
                    // Between batches, not mid-batch: stopping halfway through would leave
                    // a candidate's errors unrecorded, and the batch is bounded.
                    if imports::is_cancelled(&self.pool, run_id)
                        .await
                        .map_err(WorkerError::Database)?
                    {
                        tracing::info!(%run_id, "worker: cancelled between batches");
                        return Ok(());
                    }
                }
                Batch::Failure(error) => {
                    processing::record_error(
                        &self.pool,
                        run_id,
                        None,
                        "error",
                        "source.unreadable",
                        &error,
                    )
                    .await
                    .map_err(WorkerError::Database)?;
                    return Err(WorkerError::Domain(error));
                }
                Batch::End { checksum } => {
                    if !checksum.eq_ignore_ascii_case(&declared_checksum) {
                        let message = format!(
                            "the object's checksum is {checksum}, and the snapshot declared {declared_checksum}. The bytes changed after completion."
                        );
                        processing::record_error(
                            &self.pool,
                            run_id,
                            None,
                            "error",
                            "source.checksum_mismatch",
                            &message,
                        )
                        .await
                        .map_err(WorkerError::Database)?;
                        return Err(WorkerError::Domain(message));
                    }
                }
            }
        }

        match reader.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(error),
            Err(join) => {
                return Err(WorkerError::Domain(format!(
                    "the reader task ended unexpectedly: {join}"
                )))
            }
        }

        let counts = processing::counts(&self.pool, run_id)
            .await
            .map_err(WorkerError::Database)?;
        sqlx::query(
            "UPDATE import_run SET status = 'review', stage = 'conflate',
                    counts = $2, updated_at = now()
              WHERE id = $1 AND status <> 'cancelled'",
        )
        .bind(run_id)
        .bind(serde_json::to_value(&counts).unwrap_or_else(|_| serde_json::json!({})))
        .execute(&self.pool)
        .await
        .map_err(WorkerError::Database)?;

        tracing::info!(%run_id, total, valid = counts.valid, invalid = counts.invalid, "worker: staged a run for review");
        Ok(())
    }

    /// Validates one feature and records the candidate, its errors and any match.
    async fn ingest(
        &self,
        run_id: Uuid,
        programme_id: Uuid,
        catalogue: &HashMap<String, crate::catalogue::Category>,
        position: usize,
        feature: Option<crate::geojson::Feature>,
        problems: Vec<(String, String)>,
    ) -> Result<(), WorkerError> {
        let Some(feature) = feature else {
            // Unparseable: the problem is already described, and there is no candidate to
            // attach it to.
            for (code, message) in problems {
                processing::record_error(&self.pool, run_id, None, "error", &code, &message)
                    .await
                    .map_err(WorkerError::Database)?;
            }
            return Ok(());
        };

        let facts = processing::FeatureFacts {
            name: feature.name.as_deref(),
            category: feature.category.as_deref(),
            geometry: feature.geometry.as_ref(),
        };
        let outcome = processing::validate(&self.pool, &facts, catalogue).await;

        let payload = serde_json::json!({
            "name": feature.name,
            "category": feature.category,
            "centroid": null,
            "properties": feature.properties,
            "elevationMetres": feature.elevation_metres,
            "position": position,
        });

        match outcome {
            processing::Outcome::Valid { verdict, warnings } => {
                let payload = serde_json::json!({
                    "name": feature.name,
                    "category": feature.category,
                    "centroid": verdict.centroid,
                    "geometryType": verdict.geometry_type,
                    "properties": feature.properties,
                    "elevationMetres": feature.elevation_metres,
                    "position": position,
                });
                let candidate_id = processing::upsert_candidate(
                    &self.pool,
                    run_id,
                    &feature.source_feature_id,
                    &payload,
                    &verdict,
                    "valid",
                    None,
                )
                .await
                .map_err(WorkerError::Database)?;

                for (code, message) in warnings {
                    processing::record_error(
                        &self.pool,
                        run_id,
                        Some(candidate_id),
                        "warning",
                        code,
                        &message,
                    )
                    .await
                    .map_err(WorkerError::Database)?;
                }

                // Pre-existing feature-level warnings (a missing `ele`, say) stay warnings;
                // validation refused the ones that matter.
                for (code, message) in problems {
                    processing::record_error(
                        &self.pool,
                        run_id,
                        Some(candidate_id),
                        "warning",
                        &code,
                        &message,
                    )
                    .await
                    .map_err(WorkerError::Database)?;
                }

                if let Some(name) = feature.name.as_deref() {
                    if let Some(category) = feature.category.as_deref() {
                        processing::conflate(
                            &self.pool,
                            run_id,
                            programme_id,
                            candidate_id,
                            name,
                            category,
                        )
                        .await
                        .map_err(WorkerError::Database)?;
                    }
                }
            }
            processing::Outcome::Invalid { code, reason } => {
                let candidate_id = processing::insert_ungraphed_candidate(
                    &self.pool,
                    run_id,
                    &feature.source_feature_id,
                    &payload,
                    "invalid",
                    Some(&reason),
                )
                .await
                .map_err(WorkerError::Database)?;
                processing::record_error(
                    &self.pool,
                    run_id,
                    Some(candidate_id),
                    "error",
                    code,
                    &reason,
                )
                .await
                .map_err(WorkerError::Database)?;
                for (code, message) in problems {
                    processing::record_error(
                        &self.pool,
                        run_id,
                        Some(candidate_id),
                        "warning",
                        &code,
                        &message,
                    )
                    .await
                    .map_err(WorkerError::Database)?;
                }
            }
        }
        Ok(())
    }

    // ── import.publish ───────────────────────────────────────────────────────

    /// Promotes decided candidates in batches until none remain.
    async fn publish(&self, job: &myota_ops::Job) -> Result<(), WorkerError> {
        let run_id = run_id_of(job)?;
        let max_candidates = job
            .payload
            .get("maxCandidates")
            .and_then(Value::as_i64)
            .unwrap_or(i64::from(myota_limits::MAX_PROMOTION_BATCH_CANDIDATES));

        let run = imports::load_run(&self.pool, run_id)
            .await
            .map_err(|problem| WorkerError::Domain(problem.detail))?;
        if run.status == "cancelled" {
            return Ok(());
        }

        loop {
            if imports::is_cancelled(&self.pool, run_id)
                .await
                .map_err(WorkerError::Database)?
            {
                return Ok(());
            }
            let promoted = processing::promote_batch(&self.pool, run_id, max_candidates)
                .await
                .map_err(WorkerError::Database)?;
            if promoted == 0 {
                break;
            }
        }

        let counts = processing::counts(&self.pool, run_id)
            .await
            .map_err(WorkerError::Database)?;
        imports::finish_run(&self.pool, run_id, "published", &counts)
            .await
            .map_err(WorkerError::Database)?;
        tracing::info!(%run_id, published = counts.valid, "worker: published a run");
        Ok(())
    }
}

/// One interpreted feature and the problems that came with it.
type Interpreted = (Option<crate::geojson::Feature>, Vec<(String, String)>);

/// One batch from the blocking reader.
enum Batch {
    /// A run of features, with the position of the first in the file.
    Features {
        /// Index of the first feature in the batch.
        position: usize,
        /// The features, each with its interpretation problems.
        features: Vec<Interpreted>,
    },
    /// The stream ended, with the digest of the bytes that were actually read.
    End {
        /// Hex SHA-256.
        checksum: String,
    },
    /// The stream could not be read.
    Failure(String),
}

/// Reads features from storage and sends them in bounded batches.
///
/// Runs on a blocking thread. The channel is bounded, so a slow database pushes back on the
/// reader rather than letting it buffer the whole file.
fn read_features(
    storage: &Storage,
    key: &str,
    format: &str,
    default_category: Option<&str>,
    sender: &tokio::sync::mpsc::Sender<Batch>,
) -> Result<(), WorkerError> {
    use sha2::{Digest as _, Sha256};

    let response = match storage.get_blocking(key) {
        Ok(response) => response,
        Err(error) => {
            let message = error.to_string();
            let _ = sender.blocking_send(Batch::Failure(message.clone()));
            return Err(WorkerError::Domain(message));
        }
    };

    // The hasher is shared, not owned: the reader is moved into the adapter, so a digest held by
    // the reader would go with it. Every adapter consumes its reader completely, which is what
    // makes the digest cover the whole object rather than a prefix.
    let hasher = std::sync::Arc::new(std::sync::Mutex::new(Sha256::new()));
    let reader = HashingReader {
        inner: response,
        hasher: std::sync::Arc::clone(&hasher),
    };

    let mut batch: Vec<Interpreted> = Vec::with_capacity(BATCH_FEATURES as usize);
    let mut position = 0_usize;
    // The batch's first feature's index in the file: `position` when the batch is empty,
    // and unchanged until the batch is sent.
    let mut batch_start = 0_usize;

    let send = |batch: &mut Vec<Interpreted>, start: usize| -> Result<(), WorkerError> {
        let taken = std::mem::take(batch);
        sender
            .blocking_send(Batch::Features {
                position: start,
                features: taken,
            })
            .map_err(|_| WorkerError::Domain("the consumer stopped reading".to_string()))
    };

    // One entry point for every format: an adapter yields GeoJSON feature bytes, so validation,
    // conflation and promotion never learn which format produced a feature.
    let features = match crate::adapters::open(format, Box::new(reader)) {
        Ok(features) => features,
        Err(error) => {
            let message = error.to_string();
            let _ = sender.blocking_send(Batch::Failure(message.clone()));
            return Err(WorkerError::Domain(message));
        }
    };

    let mut features = features;
    // `for` consumes the box; the loop below needs it dropped before the digest is taken, and
    // `drop` after a `for` is a no-op on a moved value — so it is iterated by `&mut`.
    for item in features.by_ref() {
        match item {
            Ok(raw) => {
                if batch.is_empty() {
                    batch_start = position;
                }
                let interpreted = crate::geojson::interpret(&raw, position, default_category);
                batch.push(interpreted);
                position += 1;
                if batch.len() >= BATCH_FEATURES as usize {
                    send(&mut batch, batch_start)?;
                }
            }
            Err(error) => {
                let message = error.to_string();
                let _ = sender.blocking_send(Batch::Failure(message.clone()));
                return Err(WorkerError::Domain(message));
            }
        }
    }
    if !batch.is_empty() {
        send(&mut batch, batch_start)?;
    }

    drop(features);

    let checksum = {
        let digest = hasher
            .lock()
            .map(|hasher| hasher.clone().finalize())
            .unwrap_or_else(|_| Sha256::new().finalize());
        hex::encode(digest)
    };
    let _ = sender.blocking_send(Batch::End { checksum });
    Ok(())
}

/// The most features one batch may hold, which bounds the worker's memory.
const BATCH_FEATURES: u32 = myota_limits::MAX_PREPROCESS_BATCH_FEATURES;

/// A reader that hashes what it hands out, so the checksum is of the bytes that were parsed
/// rather than of the bytes that were stored.
struct HashingReader<R> {
    inner: R,
    /// Shared with the caller, because the reader is moved into the adapter and the digest has
    /// to outlive it.
    hasher: std::sync::Arc<std::sync::Mutex<sha2::Sha256>>,
}

impl<R: std::io::Read> std::io::Read for HashingReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        use sha2::Digest as _;
        if let Ok(mut hasher) = self.hasher.lock() {
            hasher.update(&buffer[..read]);
        }
        Ok(read)
    }
}

fn run_id_of(job: &myota_ops::Job) -> Result<Uuid, WorkerError> {
    job.payload
        .get("runId")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| WorkerError::Domain("the job payload has no runId".to_string()))
}

/// Why a job failed.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// The database refused or did not answer.
    #[error("database: {0}")]
    Database(sqlx::Error),
    /// The run cannot proceed for a reason the operator can act on.
    #[error("{0}")]
    Domain(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_without_a_run_id_is_refused_by_name() {
        let job = myota_ops::Job::new("import.preprocess", serde_json::json!({}));
        let error = run_id_of(&job).expect_err("refused");
        assert!(error.to_string().contains("runId"), "{error}");
    }

    #[test]
    fn a_well_formed_payload_yields_its_run() {
        let id = Uuid::new_v4();
        let job = myota_ops::Job::new("import.preprocess", serde_json::json!({ "runId": id }));
        assert_eq!(run_id_of(&job).expect("an id"), id);
    }

    #[test]
    fn the_reader_hashes_the_bytes_it_hands_out() {
        use sha2::Digest as _;
        let mut reader = HashingReader {
            inner: std::io::Cursor::new(b"abc".to_vec()),
            hasher: std::sync::Arc::new(std::sync::Mutex::new(sha2::Sha256::new())),
        };
        let mut buffer = [0_u8; 8];
        let read = std::io::Read::read(&mut reader, &mut buffer).expect("reads");
        assert_eq!(&buffer[..read], b"abc");
        let digest = hex::encode(reader.hasher.lock().expect("the hasher").clone().finalize());
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
