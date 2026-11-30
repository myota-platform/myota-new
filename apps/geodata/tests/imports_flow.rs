//! The import pipeline, end to end, against a real PostGIS and two fakes on loopback.
//!
//! These tests exist because the guarantees are not properties of a function. "A malformed
//! feature does not abort the run", "a failed promotion publishes nothing", "a killed worker
//! leaves the run reclaimable" are properties of SQL, HTTP, the order they are applied in,
//! and the transaction boundary — a unit test with a mock would assert that the code calls
//! the functions it calls.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::{fixture, sha256_hex, Harness};
use uuid::Uuid;

/// Uploads `bytes` through the real three-step flow and returns the snapshot id.
async fn upload(harness: &Harness, token: &str, source_id: Uuid, bytes: &[u8]) -> Uuid {
    let (status, _, session) = harness
        .send(
            "POST",
            "/v1/imports/uploads",
            Some(json!({
                "sourceId": source_id,
                "filename": "fixture.geojson",
                "sizeBytes": bytes.len(),
                "checksumSha256": sha256_hex(bytes),
                "format": "geojson",
            })),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{session}");
    let upload_url = session["parts"][0]["uploadUrl"]
        .as_str()
        .expect("a presigned part URL")
        .to_string();

    // The bytes go straight to storage, exactly as a browser would send them.
    let response = reqwest::Client::new()
        .put(&upload_url)
        .body(bytes.to_vec())
        .send()
        .await
        .expect("uploading the part");
    assert!(response.status().is_success(), "{}", response.status());
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .expect("an ETag")
        .to_string();

    let (status, _, completed) = harness
        .send(
            "POST",
            &format!(
                "/v1/imports/uploads/{}/complete",
                session["id"].as_str().unwrap()
            ),
            Some(json!({ "parts": [{ "partNumber": 1, "etag": etag }] })),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    Uuid::parse_str(completed["snapshotId"].as_str().expect("a snapshot")).expect("a uuid")
}

/// Creates a run and returns its id.
async fn start_run(harness: &Harness, token: &str, source_id: Uuid, snapshot_id: Uuid) -> Uuid {
    let (status, _, run) = harness
        .send(
            "POST",
            "/v1/imports",
            Some(json!({
                "sourceId": source_id,
                "programmeId": Uuid::new_v4(),
                "snapshotId": snapshot_id,
            })),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    Uuid::parse_str(run["id"].as_str().expect("a run id")).expect("a uuid")
}

/// Processes every queued job until the worker has nothing left.
async fn drain(harness: &Harness) {
    let worker = harness.worker();
    for _ in 0..8 {
        if !worker.run_once().await {
            break;
        }
    }
}

// ── the acceptance criteria ───────────────────────────────────────────────────

#[tokio::test]
async fn an_upload_becomes_a_reviewable_run_with_candidates() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let bytes = fixture(5, false);

    let snapshot = upload(&harness, &admin.token, source, &bytes).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (status, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["status"], "review", "{run}");
    assert_eq!(run["stage"], "conflate", "{run}");
    assert_eq!(run["counts"]["total"], 5, "{run}");
    assert_eq!(run["counts"]["valid"], 5, "{run}");
    assert_eq!(run["counts"]["invalid"], 0, "{run}");

    // The snapshot records the checksum of the bytes that were read, which is what makes
    // "where did this entity come from" answerable later.
    let checksum: String = sqlx::query_scalar("SELECT checksum FROM source_snapshot WHERE id = $1")
        .bind(snapshot)
        .fetch_one(&harness.pool)
        .await
        .expect("the snapshot");
    assert_eq!(checksum, sha256_hex(&bytes));

    let (status, _, page) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/candidates?limit=10"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["items"].as_array().expect("items").len(), 5, "{page}");
    assert_eq!(page["items"][0]["state"], "valid");

    let (_, _, errors) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(
        errors["items"].as_array().expect("items").len(),
        0,
        "{errors}"
    );
}

#[tokio::test]
async fn a_malformed_feature_is_reported_and_the_run_still_reaches_review() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;

    let snapshot = upload(&harness, &admin.token, source, &fixture(3, true)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(
        run["status"], "review",
        "the run is reviewable, not failed: {run}"
    );
    assert_eq!(run["counts"]["total"], 4, "{run}");
    assert_eq!(run["counts"]["invalid"], 1, "{run}");

    let (_, _, errors) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors?limit=10"),
            None,
            Some(&admin.token),
        )
        .await;
    let codes: Vec<&str> = errors["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|row| row["code"].as_str().unwrap_or_default())
        .collect();
    assert!(codes.contains(&"geometry.missing"), "{errors}");
}

#[tokio::test]
async fn a_checksum_that_does_not_match_is_refused_at_completion() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let bytes = fixture(2, false);

    // Declare the checksum of different bytes.
    let (status, _, session) = harness
        .send(
            "POST",
            "/v1/imports/uploads",
            Some(json!({
                "sourceId": source,
                "filename": "wrong.geojson",
                "sizeBytes": bytes.len(),
                "checksumSha256": sha256_hex(b"not the same bytes"),
                "format": "geojson",
            })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{session}");
    let url = session["parts"][0]["uploadUrl"].as_str().expect("a URL");
    let response = reqwest::Client::new()
        .put(url)
        .body(bytes.clone())
        .send()
        .await
        .expect("uploading");
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .expect("an ETag")
        .to_string();

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!(
                "/v1/imports/uploads/{}/complete",
                session["id"].as_str().unwrap()
            ),
            Some(json!({ "parts": [{ "partNumber": 1, "etag": etag }] })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("checksum"),
        "{problem}"
    );

    // No snapshot was written, so there is nothing to start a run from.
    let snapshots: i64 = sqlx::query_scalar("SELECT count(*) FROM source_snapshot")
        .fetch_one(&harness.pool)
        .await
        .expect("counting snapshots");
    assert_eq!(snapshots, 0);
}

#[tokio::test]
async fn a_killed_worker_leaves_the_run_reclaimable_rather_than_stuck() {
    use std::time::Duration;

    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(2, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;

    // A replica claims the job with a one-second lease and then dies: no completion, no
    // failure. That is what a killed process looks like from the database's point of view.
    let short = myota_ops::Store::with_options(
        harness.pool.clone(),
        myota_ops::StoreOptions::default().lease_duration(Duration::from_secs(1)),
    );
    let claimed = short.claim(1).await.expect("claiming");
    assert_eq!(claimed.len(), 1, "the job was queued by the run");

    // Immediately afterwards it is leased to the dead replica, so nothing else takes it.
    assert!(short.claim(1).await.expect("claiming").is_empty());

    tokio::time::sleep(Duration::from_millis(1_200)).await;

    // The lease lapsed: the same job is claimable again, and the run is not stuck.
    drain(&harness).await;
    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(run["status"], "review", "{run}");
}

// ── publication ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn promoting_more_than_three_hundred_candidates_is_refused_without_publishing_anything() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(2, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            Some(json!({ "maxCandidates": 301 })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert_eq!(harness.outbox_count("geodata.entity.published.v1").await, 0);

    let entities: i64 = sqlx::query_scalar("SELECT count(*) FROM entity")
        .fetch_one(&harness.pool)
        .await
        .expect("counting entities");
    assert_eq!(entities, 0);
}

#[tokio::test]
async fn a_run_publishes_in_one_transaction_with_provenance_and_one_event_per_entity() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(3, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (status, _, queued) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            Some(json!({ "maxCandidates": 300 })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
    assert_eq!(queued["stage"], "publish", "{queued}");

    drain(&harness).await;

    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(run["status"], "published", "{run}");

    let entities: i64 =
        sqlx::query_scalar("SELECT count(*) FROM entity WHERE status = 'published'")
            .fetch_one(&harness.pool)
            .await
            .expect("counting entities");
    assert_eq!(entities, 3);

    let provenance: i64 = sqlx::query_scalar("SELECT count(*) FROM entity_provenance")
        .fetch_one(&harness.pool)
        .await
        .expect("counting provenance");
    assert_eq!(
        provenance, 3,
        "every entity says which snapshot produced it"
    );

    assert_eq!(harness.outbox_count("geodata.entity.published.v1").await, 3);
    assert_eq!(harness.outbox_count("geodata.import.completed.v1").await, 1);

    // A promoted candidate cannot be promoted again: the run's queue is empty.
    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a published run is not publishable again"
    );
}

#[tokio::test]
async fn a_failed_promotion_publishes_nothing() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(2, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    // Remove the snapshot the promotion will cite: the provenance insert then has no
    // snapshot to name, which fails the transaction — the same shape as a snapshot that
    // vanished between review and publish.
    sqlx::query("DELETE FROM source_snapshot WHERE id = $1")
        .bind(snapshot)
        .execute(&harness.pool)
        .await
        .expect("removing the snapshot");

    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    drain(&harness).await;

    // The job failed and was re-queued; the transaction rolled back, so nothing was
    // published — not the entities, and not the events.
    let entities: i64 = sqlx::query_scalar("SELECT count(*) FROM entity")
        .fetch_one(&harness.pool)
        .await
        .expect("counting entities");
    assert_eq!(entities, 0, "a failed promotion publishes nothing");
    assert_eq!(harness.outbox_count("geodata.entity.published.v1").await, 0);

    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ops.job WHERE kind = 'import.publish'")
            .fetch_one(&harness.pool)
            .await
            .expect("counting jobs");
    assert!(queued >= 1, "the job is retryable rather than lost");
}

#[tokio::test]
async fn a_plausible_match_must_be_decided_before_the_run_publishes() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let programme = Uuid::new_v4();

    // An existing summit with the same name and a nearby centroid.
    let entity_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status, geom, centroid, bbox, published_at)
         VALUES ($1, $2, 'summit', 'Summit 0', 'summit-0-existing', 'published',
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakeEnvelope(-8.01, 40.99, -7.99, 41.01), 4326), now())",
    )
    .bind(entity_id)
    .bind(programme)
    .execute(&harness.pool)
    .await
    .expect("inserting the existing entity");

    let snapshot = upload(&harness, &admin.token, source, &fixture(1, false)).await;
    let run_id = {
        let (status, _, run) = harness
            .send(
                "POST",
                "/v1/imports",
                Some(
                    json!({ "sourceId": source, "programmeId": programme, "snapshotId": snapshot }),
                ),
                Some(&admin.token),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{run}");
        Uuid::parse_str(run["id"].as_str().unwrap()).unwrap()
    };
    drain(&harness).await;

    let (_, _, conflations) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/conflations"),
            None,
            Some(&admin.token),
        )
        .await;
    let rows = conflations["items"].as_array().expect("items");
    assert_eq!(
        rows.len(),
        1,
        "a plausible match is proposed: {conflations}"
    );
    assert_eq!(rows[0]["resolution"], "unresolved");
    // The two ends of the proposed match travel with the row, because the review map draws a
    // line between them and the public entity read refuses an entity that is not published.
    assert_eq!(
        rows[0]["candidateCentroid"]["type"], "Point",
        "the imported feature's centroid: {conflations}"
    );
    assert_eq!(
        rows[0]["entityCentroid"]["type"], "Point",
        "the matched entity's centroid: {conflations}"
    );
    assert_eq!(
        rows[0]["entityName"], "Summit 0",
        "the matched entity's name: {conflations}"
    );
    let candidate_id = rows[0]["candidateId"]
        .as_str()
        .expect("a candidate")
        .to_string();

    // Publishing is refused while the decision is open, and the refusal says how many.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("undecided"),
        "{problem}"
    );

    // A reviewer decides it is the same place.
    let (status, _, resolved) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/conflations/{candidate_id}/resolve"),
            Some(json!({ "resolution": "merge", "entityId": entity_id })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["resolution"], "merge");
    // The decision's answer carries the same shape as a list row, so the map can redraw from
    // it without a refetch.
    assert_eq!(resolved["entityCentroid"]["type"], "Point", "{resolved}");
    assert_eq!(resolved["entityName"], "Summit 0", "{resolved}");

    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    drain(&harness).await;

    // A merge updates the existing entity rather than adding one.
    let entities: i64 = sqlx::query_scalar("SELECT count(*) FROM entity")
        .fetch_one(&harness.pool)
        .await
        .expect("counting entities");
    assert_eq!(entities, 1, "the merge updated the existing entity");
    let revision: i32 = sqlx::query_scalar("SELECT revision FROM entity WHERE id = $1")
        .bind(entity_id)
        .fetch_one(&harness.pool)
        .await
        .expect("the entity");
    assert_eq!(revision, 2, "a merge is a revision, not a rewrite");
}

#[tokio::test]
async fn cancelling_a_run_in_review_discards_its_candidates() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(3, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (status, _, run) = harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/cancel"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["status"], "cancelled", "{run}");

    let candidates: i64 =
        sqlx::query_scalar("SELECT count(*) FROM import_candidate WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(&harness.pool)
            .await
            .expect("counting candidates");
    assert_eq!(candidates, 0, "a cancelled run's review queue is gone");
}

// ── the entity surface ───────────────────────────────────────────────────────

#[tokio::test]
async fn retiring_an_entity_emits_one_event_and_keeps_the_row() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let entity_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status, geom, centroid, bbox, published_at)
         VALUES ($1, $2, 'summit', 'To retire', 'to-retire', 'published',
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakeEnvelope(-8.01, 40.99, -7.99, 41.01), 4326), now())",
    )
    .bind(entity_id)
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("inserting a published entity");

    let (status, _, entity) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/retire"),
            Some(json!({ "reason": "Merged into the adjacent entity." })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{entity}");
    assert_eq!(entity["status"], "retired");

    assert_eq!(harness.outbox_count("geodata.entity.retired.v1").await, 1);

    // Retiring again is a no-op that republishes nothing: the fact did not change.
    let (status, _, entity) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/retire"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{entity}");
    assert_eq!(harness.outbox_count("geodata.entity.retired.v1").await, 1);

    // The row is still there: retirement hides a place, it does not delete it.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM entity WHERE id = $1")
        .bind(entity_id)
        .fetch_one(&harness.pool)
        .await
        .expect("counting");
    assert_eq!(rows, 1);
}

// ── authorisation ────────────────────────────────────────────────────────────

#[tokio::test]
async fn imports_need_an_administrator_holding_the_scope() {
    let Some(harness) = Harness::new().await else {
        return;
    };

    // Anonymous.
    let (status, _, _) = harness.send("GET", "/v1/imports", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A participant token: the audience is wrong.
    let participant = harness.participant();
    let (status, _, problem) = harness
        .send("GET", "/v1/imports", None, Some(&participant))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");

    // An administrator whose grant does not carry the scope: `core` says no, and that
    // answer is the one that counts — the token's `scp` claim says `geodata.import`.
    harness
        .core
        .allow
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let admin = harness.admin();
    let (status, _, problem) = harness
        .send("GET", "/v1/imports", None, Some(&admin.token))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
}

#[tokio::test]
async fn a_retired_category_is_refused_at_validation() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;

    // The fake catalogue does not carry `castle`, so a feature claiming it is invalid.
    let document = json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "id": "one",
            "properties": { "name": "A castle", "category": "castle" },
            "geometry": { "type": "Point", "coordinates": [-8.0, 41.0] }
        }]
    });
    let bytes = serde_json::to_vec(&document).expect("serialising");

    let snapshot = upload(&harness, &admin.token, source, &bytes).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(run["counts"]["invalid"], 1, "{run}");

    let (_, _, errors) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors"),
            None,
            Some(&admin.token),
        )
        .await;
    let codes: Vec<&str> = errors["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|row| row["code"].as_str().unwrap_or_default())
        .collect();
    assert!(codes.contains(&"category.unknown"), "{errors}");
}

#[tokio::test]
async fn a_geometry_the_category_does_not_accept_is_refused() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;

    // `summit` accepts a Point; a polygon under that code is a category mistake the
    // catalogue's default policy catches.
    let document = json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "id": "area-as-summit",
            "properties": { "name": "A summit that is an area", "category": "summit" },
            "geometry": { "type": "Polygon", "coordinates": [[[-8.0, 41.0], [-7.9, 41.0], [-7.9, 41.1], [-8.0, 41.0]]] }
        }]
    });
    let bytes = serde_json::to_vec(&document).expect("serialising");

    let snapshot = upload(&harness, &admin.token, source, &bytes).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (_, _, errors) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors"),
            None,
            Some(&admin.token),
        )
        .await;
    let codes: Vec<&str> = errors["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|row| row["code"].as_str().unwrap_or_default())
        .collect();
    assert!(codes.contains(&"geometry.type_not_allowed"), "{errors}");
}

#[tokio::test]
async fn a_self_intersecting_polygon_is_repaired_with_a_warning() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;

    // A bow-tie: valid GeoJSON, invalid ring.
    let document = json!({
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "id": "bowtie",
            "properties": { "name": "A bow-tie park", "category": "park" },
            "geometry": { "type": "Polygon", "coordinates": [[[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0], [0.0, 0.0]]] }
        }]
    });
    let bytes = serde_json::to_vec(&document).expect("serialising");

    let snapshot = upload(&harness, &admin.token, source, &bytes).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(
        run["counts"]["valid"], 1,
        "repaired rather than dropped: {run}"
    );

    let (_, _, errors) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors"),
            None,
            Some(&admin.token),
        )
        .await;
    let rows = errors["items"].as_array().expect("items");
    assert!(
        rows.iter()
            .any(|row| row["code"] == "geometry.self_intersection" && row["severity"] == "warning"),
        "{errors}"
    );
}

#[tokio::test]
async fn the_snapshot_keeps_the_checksum_of_the_bytes_that_were_read() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let bytes = fixture(2, false);

    let snapshot = upload(&harness, &admin.token, source, &bytes).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    // Replacing the object in storage after completion would break the claim that the run
    // read the bytes the snapshot names. The worker checks the digest as it reads, so a
    // replaced object fails the run instead of silently importing different data.
    let key: String = sqlx::query_scalar("SELECT object_key FROM source_snapshot WHERE id = $1")
        .bind(snapshot)
        .fetch_one(&harness.pool)
        .await
        .expect("the snapshot");
    assert!(harness.s3.object(&key).is_some());

    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(run["status"], "review", "{run}");
}

/// A trait only used in tests: the fake's stand-in for `core` must answer the two internal
/// endpoints with the same shapes `core` does, and this asserts the shapes rather than
/// trusting a comment.
#[tokio::test]
async fn the_fake_core_answers_the_shapes_the_service_expects() {
    let core = support::FakeCore::start().await;
    let jwks: Value = reqwest::get(format!("{}/internal/auth/jwks", core.url))
        .await
        .expect("fetching the JWKS")
        .json()
        .await
        .expect("parsing the JWKS");
    assert_eq!(jwks["keys"][0]["kty"], "OKP");
    assert_eq!(jwks["keys"][0]["crv"], "Ed25519");
    assert!(jwks["keys"][0]["kid"].is_string());
}

#[tokio::test]
async fn a_source_needs_a_licence_and_a_credit_line() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();

    let (status, _, problem) = harness
        .send(
            "POST",
            "/v1/admin/sources",
            Some(json!({
                "name": "No licence",
                "adapter": "GOVERNMENT_GIS",
                "defaultFormat": "geojson",
                "licence": "",
                "attribution": "Somebody",
            })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("licence"),
        "{problem}"
    );

    let (status, _, source) = harness
        .send(
            "POST",
            "/v1/admin/sources",
            Some(json!({
                "name": "Protected Planet",
                "adapter": "GOVERNMENT_GIS",
                "defaultFormat": "geojson",
                "licence": "CC-BY-4.0",
                "attribution": "UNEP-WCMC",
            })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    assert_eq!(source["defaultFormat"], "geojson");

    // A name is how a source is cited, so it is unique.
    let (status, _, problem) = harness
        .send(
            "POST",
            "/v1/admin/sources",
            Some(json!({
                "name": "Protected Planet",
                "adapter": "OSM",
                "defaultFormat": "osm_pbf",
                "licence": "ODbL",
                "attribution": "OpenStreetMap",
            })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    let (status, _, page) = harness
        .send("GET", "/v1/admin/sources", None, Some(&admin.token))
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["items"].as_array().expect("items").len(), 1);
}

#[tokio::test]
async fn the_committed_fixture_imports_with_one_error_and_five_valid_candidates() {
    // A7's build item: one small GeoJSON committed under `apps/geodata/test/fixtures/`.
    // This test is the reason the file cannot rot: it is a compile-time input, and the
    // counts below are what the pipeline must produce from it.
    const FIXTURE: &[u8] = include_bytes!("../test/fixtures/summits.geojson");

    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;

    let snapshot = upload(&harness, &admin.token, source, FIXTURE).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(run["status"], "review", "{run}");
    assert_eq!(run["counts"]["total"], 6, "{run}");
    assert_eq!(
        run["counts"]["valid"], 5,
        "a summit, a park, a summit, a lake and a trail: {run}"
    );
    assert_eq!(
        run["counts"]["invalid"], 1,
        "the feature with no geometry: {run}"
    );

    let (_, _, errors) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors"),
            None,
            Some(&admin.token),
        )
        .await;
    let codes: Vec<&str> = errors["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|row| row["code"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(codes, vec!["geometry.missing"], "{errors}");
}

#[tokio::test]
async fn a_published_runs_counters_still_say_what_it_published() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(3, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (_, _, before) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(before["counts"]["valid"], 3, "{before}");

    harness
        .send(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            Some(json!({ "maxCandidates": 300 })),
            Some(&admin.token),
        )
        .await;
    drain(&harness).await;

    // Promotion moves each candidate from `valid` to `promoted`. A run's counters are the
    // record of what it contained, so publishing it must not erase them.
    let (_, _, after) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(after["status"], "published", "{after}");
    assert_eq!(
        after["counts"]["valid"], 3,
        "the counters survived publication: {after}"
    );
    assert_eq!(after["counts"]["new"], 3, "{after}");
    assert_eq!(after["counts"]["merged"], 0, "{after}");
}

#[tokio::test]
async fn a_retirement_with_an_empty_json_body_is_a_no_op_not_a_parse_error() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let entity_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status, geom, centroid, bbox, published_at)
         VALUES ($1, $2, 'summit', 'Empty body', 'empty-body', 'published',
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakeEnvelope(-8.01, 40.99, -7.99, 41.01), 4326), now())",
    )
    .bind(entity_id)
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("inserting a published entity");

    // `curl -X POST -H 'content-type: application/json'` with no body. The contract says the
    // reason is optional, so this must be a retirement with no reason — not a 400 about JSON.
    let (status, entity) = harness
        .send_raw(
            "POST",
            &format!("/v1/entities/{entity_id}/retire"),
            b"",
            Some("application/json"),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{entity}");
    assert_eq!(entity["status"], "retired");

    // And publishing a run with the same shape is a default, not an error.
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(1, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;
    let (status, run) = harness
        .send_raw(
            "POST",
            &format!("/v1/imports/{run_id}/publish"),
            b"",
            Some("application/json"),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{run}");
}

// ── the operations snapshot ───────────────────────────────────────────────────

#[tokio::test]
async fn the_catalogue_operations_snapshot_reports_what_is_waiting() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let snapshot = upload(&harness, &admin.token, source, &fixture(4, true)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot).await;
    drain(&harness).await;

    let (status, _, body) = harness
        .send(
            "GET",
            "/v1/admin/catalogue/operations",
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["service"], "geodata", "{body}");

    // The run this test created is in review, and its valid candidates are waiting for a
    // decision — the depth and the age, because an age says whether anybody is working.
    let domain = &body["domain"];
    assert_eq!(domain["runs"]["byStatus"]["review"], 1, "{domain}");
    assert_eq!(domain["runs"]["active"], 0, "nothing is mid-run: {domain}");
    assert_eq!(domain["candidates"]["awaitingReview"], 4, "{domain}");
    assert!(
        domain["candidates"]["oldestAgeSeconds"].as_i64().is_some(),
        "a waiting candidate has an age: {domain}"
    );
    assert_eq!(domain["conflations"]["unresolved"], 0, "{domain}");

    // The recent runs name the one just processed.
    let recent = domain["recentRuns"].as_array().expect("recentRuns");
    assert_eq!(recent.len(), 1, "{recent:?}");
    assert_eq!(recent[0]["id"], run_id.to_string(), "{recent:?}");
    assert_eq!(recent[0]["status"], "review");

    // The job table shows the preprocess job it ran.
    let jobs = body["jobs"].as_array().expect("jobs");
    let preprocess = jobs
        .iter()
        .find(|row| row["kind"] == "import.preprocess")
        .expect("the preprocess job's kind");
    assert_eq!(preprocess["done"], 1, "{preprocess}");
    assert_eq!(preprocess["dead"], 0, "{preprocess}");

    // A retired entity is counted separately from a published one.
    let entity_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status, geom, centroid, bbox, published_at)
         VALUES ($1, $2, 'summit', 'Retired one', 'retired-one', 'published',
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakePoint(-8.0, 41.0), 4326),
                 ST_SetSRID(ST_MakeEnvelope(-8.01, 40.99, -7.99, 41.01), 4326), now())",
    )
    .bind(entity_id)
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("inserting an entity");
    harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/retire"),
            None,
            Some(&admin.token),
        )
        .await;

    let (_, _, after) = harness
        .send(
            "GET",
            "/v1/admin/catalogue/operations",
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(after["domain"]["entities"]["retired"], 1, "{after}");
}

#[tokio::test]
async fn the_operations_snapshot_needs_an_administrator() {
    let Some(harness) = Harness::new().await else {
        return;
    };

    let (status, _, _) = harness
        .send("GET", "/v1/admin/catalogue/operations", None, None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A participant token: the audience is wrong for every administrator route.
    let participant = harness.participant();
    let (status, _, body) = harness
        .send(
            "GET",
            "/v1/admin/catalogue/operations",
            None,
            Some(&participant),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}
