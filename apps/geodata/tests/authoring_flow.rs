//! Entity authoring, end to end: a place an administrator writes, corrects, publishes and
//! illustrates.
//!
//! The properties the issue names, each asserted through the real router and a real PostGIS:
//!
//!   * a stale `revision` is a `409` and never a silent overwrite;
//!   * publishing an entity that violates the programme's geometry policy is refused **with the
//!     reason**;
//!   * an attachment cannot be reserved by an account without `geodata.import`, so no presigned
//!     URL is ever minted for it;
//!   * history lists the creation and the correction, newest first.
//!
//! **They need a database with PostGIS.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::Harness;
use uuid::Uuid;

fn point(lon: f64, lat: f64) -> Value {
    json!({ "type": "Point", "coordinates": [lon, lat] })
}

fn polygon() -> Value {
    json!({
        "type": "Polygon",
        "coordinates": [[[-6.25, 43.0], [-6.05, 43.0], [-6.05, 43.15], [-6.25, 43.15], [-6.25, 43.0]]]
    })
}

/// An administrator held to exactly one scope.
///
/// The token's `scp` claim is a hint; the decision is `core`'s, so the account is registered
/// with that one scope and the fake answers per scope from it. Without this the test would be
/// asserting that a token claim was believed, which is the thing the design refuses to do.
fn only(harness: &Harness, scope: &str) -> String {
    let account_id = Uuid::new_v4();
    harness.core.grant(account_id, &[scope]);
    harness
        .core
        .token(account_id, Uuid::new_v4(), "admin", &[scope])
}

async fn create(
    harness: &Harness,
    token: &str,
    programme: Uuid,
    body: Value,
) -> (StatusCode, Value) {
    let mut payload = json!({
        "programmeId": programme,
        "entityTypeCode": "park",
        "name": "Parque de Prueba",
        "geometry": polygon(),
    });
    if let (Some(payload), Some(extra)) = (payload.as_object_mut(), body.as_object()) {
        for (key, value) in extra {
            payload.insert(key.clone(), value.clone());
        }
    }
    let (status, _, response) = harness
        .send("POST", "/v1/entities", Some(payload), Some(token))
        .await;
    (status, response)
}

#[tokio::test]
async fn a_place_written_by_hand_is_a_draft_with_manual_provenance() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme("pota-test", programme);
    let admin = harness.admin();

    let (status, created) = create(&harness, &admin.token, programme, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["status"], "draft", "publication is a separate act");
    assert_eq!(created["revision"], 1);
    assert_eq!(created["entityTypeCode"], "park");
    assert!(created["slug"]
        .as_str()
        .unwrap_or("")
        .starts_with("parque-de-prueba-"));
    assert!(created["categories"]
        .as_array()
        .expect("categories")
        .iter()
        .any(|category| category["code"] == "park" && category["primary"] == true));

    let entity_id = Uuid::parse_str(created["id"].as_str().expect("an id")).unwrap();
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM entity_provenance WHERE entity_id = $1")
            .bind(entity_id)
            .fetch_all(&harness.pool)
            .await
            .expect("the provenance row");
    assert_eq!(
        kinds,
        vec!["manual".to_string()],
        "a person typed this, and no snapshot was read"
    );

    // A draft is not in the public catalogue: `read_entity` serves only published rows.
    let (status, _, _) = harness
        .send("GET", &format!("/v1/entities/{entity_id}"), None, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_stale_revision_is_a_conflict_and_never_an_overwrite() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme("pota-test", programme);
    let admin = harness.admin();

    let (status, created) = create(&harness, &admin.token, programme, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entity_id = Uuid::parse_str(created["id"].as_str().expect("an id")).unwrap();

    let (status, _, first) = harness
        .send(
            "PATCH",
            &format!("/v1/entities/{entity_id}"),
            Some(json!({ "revision": 1, "name": "Parque Corregido" })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["name"], "Parque Corregido");
    assert_eq!(first["revision"], 2);

    // The same revision again: somebody is holding a copy that is now stale.
    let (status, _, problem) = harness
        .send(
            "PATCH",
            &format!("/v1/entities/{entity_id}"),
            Some(json!({ "revision": 1, "name": "Otra Cosa" })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or("")
            .contains("revision"),
        "the refusal says what to do: {problem}"
    );

    let name: String = sqlx::query_scalar("SELECT name FROM entity WHERE id = $1")
        .bind(entity_id)
        .fetch_one(&harness.pool)
        .await
        .expect("the entity");
    assert_eq!(name, "Parque Corregido", "the stale edit changed nothing");
}

#[tokio::test]
async fn publishing_checks_the_geometry_policy_and_says_why() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    // A programme whose `summit` category is a point.
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let admin = harness.admin();

    // Created as a park (no stated policy, so the catalogue's default applies), then an edit
    // to a polygon after the programme is narrowed to points: the publish step is where the
    // mismatch becomes public, so that is where it is caught.
    let (status, created) = create(
        &harness,
        &admin.token,
        programme,
        json!({ "entityTypeCode": "summit", "geometry": point(-5.9, 43.3) }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let entity_id = Uuid::parse_str(created["id"].as_str().expect("an id")).unwrap();

    // Publish the point: allowed.
    let (status, _, published) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["status"], "published");

    // A second place of the same type, edited to a polygon through the API — which refuses it
    // at the edit because the policy already says point. The publish-time check is the one that
    // matters for a policy narrowed *after* the shape was accepted, so it is exercised by
    // narrowing the catalogue row underneath an existing entity.
    let (status, other) = create(
        &harness,
        &admin.token,
        programme,
        json!({ "entityTypeCode": "summit", "name": "Otro Pico", "geometry": point(-5.91, 43.31) }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{other}");
    let other_id = Uuid::parse_str(other["id"].as_str().expect("an id")).unwrap();
    sqlx::query(
        "UPDATE entity SET geom = ST_SetSRID(ST_GeomFromGeoJSON($2::text), 4326), centroid = ST_Centroid(ST_SetSRID(ST_GeomFromGeoJSON($2::text), 4326))
          WHERE id = $1",
    )
    .bind(other_id)
    .bind(polygon().to_string())
    .execute(&harness.pool)
    .await
    .expect("editing the row outside the API, as a migration or a bad script would");

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/entities/{other_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    let detail = problem["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("geometry.type_not_allowed"),
        "the refusal names the policy that refused it: {problem}"
    );
    assert!(detail.contains("Point"), "{problem}");
}

#[tokio::test]
async fn publishing_emits_the_event_activity_needs_and_republishing_does_not_repeat_it() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme("pota-test", programme);
    let admin = harness.admin();

    let (_, created) = create(&harness, &admin.token, programme, json!({})).await;
    let entity_id = Uuid::parse_str(created["id"].as_str().expect("an id")).unwrap();

    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.outbox_event WHERE type = 'geodata.entity.published.v1'
           AND payload->'data'->>'entityId' = $1",
    )
    .bind(entity_id.to_string())
    .fetch_one(&harness.pool)
    .await
    .expect("counting the events");
    assert_eq!(events, 1, "a published place is one event");

    // The contract says republishing is a no-op that republishes no event.
    let (status, _, _) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.outbox_event WHERE type = 'geodata.entity.published.v1'
           AND payload->'data'->>'entityId' = $1",
    )
    .bind(entity_id.to_string())
    .fetch_one(&harness.pool)
    .await
    .expect("counting the events");
    assert_eq!(events, 1, "a second publish changes nothing");
}

#[tokio::test]
async fn an_attachment_needs_the_import_scope_and_is_removed_with_its_object() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme("pota-test", programme);
    let admin = harness.admin();
    let reviewer_only = only(&harness, "geodata.review");

    let (_, created) = create(&harness, &admin.token, programme, json!({})).await;
    let entity_id = Uuid::parse_str(created["id"].as_str().expect("an id")).unwrap();
    let body = json!({
        "kind": "photo",
        "mediaType": "image/jpeg",
        "sizeBytes": 184320,
        "checksumSha256": "6b3a1c9e8f2d4b7a0c5e9d1f3a8b6c2e4d7f0a9b1c3e5d8f2a4b6c0e7d9f1a35",
    });

    // A reviewer may publish and may not reserve an attachment: no presigned URL is minted.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/attachments"),
            Some(body.clone()),
            Some(&reviewer_only),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
    assert!(
        !problem.to_string().contains("uploadUrl"),
        "a refusal must not carry a URL"
    );

    let (status, _, attachment) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/attachments"),
            Some(body),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{attachment}");
    let upload_url = attachment["uploadUrl"].as_str().expect("a presigned URL");
    assert!(
        upload_url.contains("myota-test-content"),
        "the bytes go to the content bucket, not the imports one: {upload_url}"
    );
    assert!(
        attachment["objectKey"]
            .as_str()
            .unwrap_or("")
            .starts_with(&format!("entities/{entity_id}/")),
        "the key is derived from ids, never from a filename: {attachment}"
    );

    let attachment_id = attachment["id"].as_str().expect("an id").to_string();
    let (status, _, _) = harness
        .send(
            "DELETE",
            &format!("/v1/entities/{entity_id}/attachments/{attachment_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM entity_attachment WHERE entity_id = $1")
            .bind(entity_id)
            .fetch_one(&harness.pool)
            .await
            .expect("counting attachments");
    assert_eq!(rows, 0, "the row goes with the object");
}

#[tokio::test]
async fn history_lists_the_creation_the_correction_and_the_publication() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme("pota-test", programme);
    let admin = harness.admin();

    let (_, created) = create(&harness, &admin.token, programme, json!({})).await;
    let entity_id = Uuid::parse_str(created["id"].as_str().expect("an id")).unwrap();
    let (_, _, _) = harness
        .send(
            "PATCH",
            &format!("/v1/entities/{entity_id}"),
            Some(json!({ "revision": 1, "name": "Parque Corregido" })),
            Some(&admin.token),
        )
        .await;
    let (_, _, _) = harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;

    let (status, _, history) = harness
        .send(
            "GET",
            &format!("/v1/entities/{entity_id}/history"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let actions: Vec<&str> = history["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["action"].as_str())
        .collect();
    assert_eq!(
        actions,
        ["entity.published", "entity.updated", "entity.created"],
        "newest first, and every act recorded: {history}"
    );
    let created_row = &history["items"][2];
    assert_eq!(created_row["actorId"], admin.account_id.to_string());
    assert_eq!(created_row["after"]["status"], "draft");

    // A participant cannot read it: history names actors.
    let (status, _, _) = harness
        .send(
            "GET",
            &format!("/v1/entities/{entity_id}/history"),
            None,
            Some(&harness.participant()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn provenance_is_public_for_a_published_place_and_hidden_for_a_draft() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme("pota-test", programme);
    let admin = harness.admin();

    let (_, created) = create(&harness, &admin.token, programme, json!({})).await;
    let entity_id = Uuid::parse_str(created["id"].as_str().expect("an id")).unwrap();

    let (status, _, _) = harness
        .send(
            "GET",
            &format!("/v1/entities/{entity_id}/provenance"),
            None,
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a draft's attribution is not public"
    );

    harness
        .send(
            "POST",
            &format!("/v1/entities/{entity_id}/publish"),
            None,
            Some(&admin.token),
        )
        .await;

    let (status, _, provenance) = harness
        .send(
            "GET",
            &format!("/v1/entities/{entity_id}/provenance"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{provenance}");
    assert_eq!(provenance["items"][0]["kind"], "manual");
    assert!(provenance["items"][0]["snapshotId"].is_null());
}
