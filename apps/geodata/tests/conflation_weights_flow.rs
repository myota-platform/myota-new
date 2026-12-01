//! Conflation weights: resolution, the admin surface, and what they do to a score.
//!
//! The issue that asked for this (X18) named the acceptance criterion precisely: two places
//! scored under different configurations must produce different scores, or the document must
//! say the weights are platform-wide. These tests assert the first — a category's weights
//! change the number a candidate is recorded with, and the recorded `reason` says which row
//! answered so a score stays explainable after a retune.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use myota_geodata::processing::{self, Weights, WeightsFrom};
use serde_json::json;
use support::{fixture, sha256_hex, Harness};
use uuid::Uuid;

/// One table, one process: every test in this file writes `conflation_weight`, and the
/// admin list returns all of it. Rust runs test functions in parallel threads, so they take
/// a lock and start from an empty table rather than asserting against each other's rows.
///
/// An **async** mutex, not `std::sync::Mutex`: the guard is held across `await` points, and
/// a blocking guard held across one is how a single-threaded runtime deadlocks — the reason
/// `clippy::await_holding_lock` refuses it.
static WEIGHTS_TABLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serialise() -> tokio::sync::MutexGuard<'static, ()> {
    WEIGHTS_TABLE.lock().await
}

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
    Uuid::parse_str(completed["snapshotId"].as_str().expect("a snapshot")).unwrap()
}

async fn start_run(
    harness: &Harness,
    token: &str,
    source_id: Uuid,
    snapshot: Uuid,
    programme: Uuid,
) -> Uuid {
    let (status, _, run) = harness
        .send(
            "POST",
            "/v1/imports",
            Some(
                json!({ "sourceId": source_id, "programmeId": programme, "snapshotId": snapshot }),
            ),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    Uuid::parse_str(run["id"].as_str().expect("a run id")).unwrap()
}

async fn drain(harness: &Harness) {
    let worker = harness.worker();
    for _ in 0..8 {
        if !worker.run_once().await {
            break;
        }
    }
}

/// Empties the one table these tests share.
async fn clear_weights(harness: &Harness) {
    sqlx::query("DELETE FROM conflation_weight")
        .execute(&harness.pool)
        .await
        .expect("clearing the weights");
}

/// An existing published summit, `metres_east` of the fixture's first feature.
async fn existing_summit(harness: &Harness, programme: Uuid, metres_east: f64) -> Uuid {
    let id = Uuid::new_v4();
    // 0.01° of longitude at 41°N is about 840 m; the fixture's first feature is at (-8.0, 41.0).
    let longitude = -8.0 + metres_east / 84_000.0;
    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status, geom, centroid, bbox, published_at)
         VALUES ($1, $2, 'summit', 'Summit 0', $3, 'published',
                 ST_SetSRID(ST_MakePoint($4, 41.0), 4326),
                 ST_SetSRID(ST_MakePoint($4, 41.0), 4326),
                 ST_SetSRID(ST_MakeEnvelope($4 - 0.01, 40.99, $4 + 0.01, 41.01), 4326), now())",
    )
    .bind(id)
    .bind(programme)
    .bind(format!("summit-0-{id}"))
    .bind(longitude)
    .execute(&harness.pool)
    .await
    .expect("inserting the existing entity");
    id
}

fn weights(name: f64, distance: f64, kind: f64) -> Weights {
    Weights {
        name,
        distance,
        kind,
    }
}

// ── resolution ────────────────────────────────────────────────────────────────

/// The order: exact, then category-wide, then the built-in constants. Asserted against the
/// database rather than through an import, because it is a rule about rows.
#[tokio::test]
async fn the_most_specific_weight_row_answers() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_weights(&harness).await;
    let programme = Uuid::new_v4();

    // Nothing configured: the constants `processing.rs` holds.
    let (effective, from) = processing::weights_for(&harness.pool, programme, "summit")
        .await
        .expect("resolving");
    assert_eq!(effective, processing::DEFAULT_WEIGHTS);
    assert_eq!(from, WeightsFrom::Default);

    // A category-wide row applies to a programme that has none of its own.
    sqlx::query(
        "INSERT INTO conflation_weight (programme_id, category_code, weight_name, weight_distance, weight_type)
         VALUES (NULL, 'summit', 0.2, 0.2, 0.6)",
    )
    .execute(&harness.pool)
    .await
    .expect("a category default");
    let (effective, from) = processing::weights_for(&harness.pool, programme, "summit")
        .await
        .expect("resolving");
    assert_eq!(effective, weights(0.2, 0.2, 0.6));
    assert_eq!(from, WeightsFrom::Category);

    // And a programme's own row beats it.
    sqlx::query(
        "INSERT INTO conflation_weight (programme_id, category_code, weight_name, weight_distance, weight_type)
         VALUES ($1, 'summit', 0.3, 0.6, 0.1)",
    )
    .bind(programme)
    .execute(&harness.pool)
    .await
    .expect("a programme override");
    let (effective, from) = processing::weights_for(&harness.pool, programme, "summit")
        .await
        .expect("resolving");
    assert_eq!(effective, weights(0.3, 0.6, 0.1));
    assert_eq!(from, WeightsFrom::ProgrammeCategory);

    // Another programme still gets the category default, not this one's override.
    let (effective, from) = processing::weights_for(&harness.pool, Uuid::new_v4(), "summit")
        .await
        .expect("resolving");
    assert_eq!(effective, weights(0.2, 0.2, 0.6));
    assert_eq!(from, WeightsFrom::Category);

    // A category nobody configured is unaffected by rows for other categories.
    let (_, from) = processing::weights_for(&harness.pool, programme, "park")
        .await
        .expect("resolving");
    assert_eq!(from, WeightsFrom::Default);
}

// ── the effect on a score ────────────────────────────────────────────────────

/// The acceptance criterion: the same import against the same data scores differently once a
/// category's weights change, and the reason says which row did it.
#[tokio::test]
async fn a_categorys_weights_change_the_score_a_candidate_is_recorded_with() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_weights(&harness).await;
    let admin = harness.admin();
    let source = harness.source("geojson").await;

    // Two programmes, identical data, about 420 m apart from the existing summit so that
    // neither the distance component nor the name component saturates.
    let name_first = Uuid::new_v4();
    let distance_first = Uuid::new_v4();
    existing_summit(&harness, name_first, 420.0).await;
    existing_summit(&harness, distance_first, 420.0).await;

    sqlx::query(
        "INSERT INTO conflation_weight (programme_id, category_code, weight_name, weight_distance, weight_type)
         VALUES ($1, 'summit', 1.0, 0.0, 0.0), ($2, 'summit', 0.0, 1.0, 0.0)",
    )
    .bind(name_first)
    .bind(distance_first)
    .execute(&harness.pool)
    .await
    .expect("the two configurations");

    let mut scores = Vec::new();
    for programme in [name_first, distance_first] {
        let snapshot = upload(&harness, &admin.token, source, &fixture(1, false)).await;
        let run_id = start_run(&harness, &admin.token, source, snapshot, programme).await;
        drain(&harness).await;

        let (status, _, conflations) = harness
            .send(
                "GET",
                &format!("/v1/imports/{run_id}/conflations"),
                None,
                Some(&admin.token),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{conflations}");
        let rows = conflations["items"].as_array().expect("items");
        assert_eq!(rows.len(), 1, "a match is proposed: {conflations}");
        scores.push((
            rows[0]["score"].as_f64().expect("a score"),
            rows[0]["reason"].clone(),
        ));
    }

    let (name_score, name_reason) = &scores[0];
    let (distance_score, distance_reason) = &scores[1];

    // Name alone: the name is identical, so this is 1.0.
    assert!(
        (*name_score - 1.0).abs() < 0.001,
        "name-weighted score: {name_score} from {name_reason}"
    );
    // Distance alone: about 0.58, and strictly less than the name-weighted score.
    assert!(
        *distance_score < *name_score,
        "the same import scored {distance_score} and {name_score} under different weights"
    );
    assert!(
        distance_reason["weightsFrom"] == "programmeCategory",
        "the reason names the row that answered: {distance_reason}"
    );
    assert_eq!(
        distance_reason["weights"]["distance"].as_f64(),
        Some(1.0),
        "and carries the weights themselves: {distance_reason}"
    );
}

/// Nothing configured records the constants, so an old score is reproducible without a row.
#[tokio::test]
async fn an_unconfigured_category_records_the_built_in_weights() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_weights(&harness).await;
    let admin = harness.admin();
    let source = harness.source("geojson").await;
    let programme = Uuid::new_v4();
    existing_summit(&harness, programme, 200.0).await;

    let snapshot = upload(&harness, &admin.token, source, &fixture(1, false)).await;
    let run_id = start_run(&harness, &admin.token, source, snapshot, programme).await;
    drain(&harness).await;

    let (_, _, conflations) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/conflations"),
            None,
            Some(&admin.token),
        )
        .await;
    let reason = &conflations["items"][0]["reason"];
    assert_eq!(reason["weightsFrom"], "default", "{conflations}");
    assert_eq!(reason["weights"]["name"].as_f64(), Some(0.5), "{reason}");
    assert_eq!(
        reason["weights"]["distance"].as_f64(),
        Some(0.4),
        "{reason}"
    );
    assert_eq!(reason["weights"]["type"].as_f64(), Some(0.1), "{reason}");
}

// ── the administration surface ───────────────────────────────────────────────

#[tokio::test]
async fn an_administrator_can_set_read_and_remove_the_weights_for_a_category() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_weights(&harness).await;
    let admin = harness.admin();
    let programme = Uuid::new_v4();

    let (status, _, page) = harness
        .send(
            "GET",
            "/v1/admin/conflation-weights",
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["items"].as_array().expect("items").len(), 0);
    // The defaults travel with the list so an interface does not hard-code them.
    assert_eq!(page["defaults"]["name"].as_f64(), Some(0.5), "{page}");

    let (status, _, stored) = harness
        .send(
            "PUT",
            "/v1/admin/conflation-weights/summit",
            Some(json!({
                "programmeId": programme,
                "weights": { "name": 0.3, "distance": 0.6, "type": 0.1 },
            })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored["categoryCode"], "summit");
    assert_eq!(stored["programmeId"], programme.to_string());
    assert_eq!(stored["weights"]["distance"].as_f64(), Some(0.6));

    let (_, _, page) = harness
        .send(
            "GET",
            "/v1/admin/conflation-weights",
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(page["items"].as_array().expect("items").len(), 1, "{page}");

    // Removing it is a no-op the second time: the state the caller asked for is the state
    // after the call either way.
    for _ in 0..2 {
        let (status, _, _) = harness
            .send(
                "DELETE",
                &format!("/v1/admin/conflation-weights/summit?programmeId={programme}"),
                None,
                Some(&admin.token),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    let (_, _, page) = harness
        .send(
            "GET",
            "/v1/admin/conflation-weights",
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(page["items"].as_array().expect("items").len(), 0, "{page}");
}

/// Weights that do not sum to one are refused, because the threshold means nothing otherwise.
#[tokio::test]
async fn weights_that_are_not_a_weighted_average_are_refused() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_weights(&harness).await;
    let admin = harness.admin();

    let (status, _, problem) = harness
        .send(
            "PUT",
            "/v1/admin/conflation-weights/summit",
            Some(json!({ "weights": { "name": 0.9, "distance": 0.9, "type": 0.9 } })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("sum to 1"),
        "the refusal states the rule: {problem}"
    );

    // And nothing was written.
    let (_, _, page) = harness
        .send(
            "GET",
            "/v1/admin/conflation-weights",
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(page["items"].as_array().expect("items").len(), 0, "{page}");
}

/// A weight for a category the catalogue does not carry is a setting that never applies.
#[tokio::test]
async fn a_weight_for_an_unknown_category_is_refused() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_weights(&harness).await;
    let admin = harness.admin();

    let (status, _, problem) = harness
        .send(
            "PUT",
            "/v1/admin/conflation-weights/volcano",
            Some(json!({ "weights": { "name": 0.5, "distance": 0.4, "type": 0.1 } })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("volcano"),
        "the refusal names the code: {problem}"
    );
}

/// The surface is administrator-only, and a refusal from `core` is a refusal here.
///
/// **Which scope** is not asserted in this file, and cannot be: `geodata` does not hold the
/// scope list — it asks `core` and obeys. The stand-in in `support` answers with a single
/// allow switch, so a test here can assert that a "no" is a `403` and an absent credential is
/// a `401`; the rule "tuning the pipeline needs `geodata.import`" is `core`'s, and
/// `apps/core/tests/authority_flow.rs` is where scopes are tested.
#[tokio::test]
async fn the_weights_surface_is_administrator_only() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_weights(&harness).await;
    let admin = harness.admin();

    // No credential at all.
    let (status, _, _) = harness
        .send("GET", "/v1/admin/conflation-weights", None, None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // `core` refuses the decision.
    harness
        .core
        .allow
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let (status, _, problem) = harness
        .send(
            "PUT",
            "/v1/admin/conflation-weights/summit",
            Some(json!({ "weights": { "name": 0.5, "distance": 0.4, "type": 0.1 } })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
    harness
        .core
        .allow
        .store(true, std::sync::atomic::Ordering::SeqCst);

    // And nothing was written while it was refusing.
    let (_, _, page) = harness
        .send(
            "GET",
            "/v1/admin/conflation-weights",
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(page["items"].as_array().expect("items").len(), 0, "{page}");
}
