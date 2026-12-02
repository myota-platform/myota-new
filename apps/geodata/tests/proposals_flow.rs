//! Proposals, end to end: a participant suggests a place, an administrator decides it.
//!
//! The properties worth holding are the ones that make the feature trustworthy:
//!
//!   * a participant cannot see another participant's proposal, and cannot withdraw it;
//!   * approving a new place **creates** the entity, and its provenance names the proposal;
//!   * a decided proposal cannot be withdrawn — a withdrawn one keeps its row;
//!   * a rejected place can be proposed again, because rejection is a decision and not a ban;
//!   * a participant cannot decide their own proposal, and a reviewer without the scope
//!     cannot decide anybody's.
//!
//! **They need a database with PostGIS.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::Harness;
use uuid::Uuid;

/// A participant with a known account id, so the test can act as the same person twice.
fn participant(harness: &Harness, account_id: Uuid) -> String {
    harness
        .core
        .token(account_id, Uuid::new_v4(), "participant", &[])
}

/// A summit-shaped place in Asturias.
fn a_point(lon: f64, lat: f64) -> Value {
    json!({ "type": "Point", "coordinates": [lon, lat] })
}

async fn submit(harness: &Harness, token: &str, body: Value) -> (StatusCode, Value) {
    let (status, _, response) = harness
        .send("POST", "/v1/proposals", Some(body), Some(token))
        .await;
    (status, response)
}

#[tokio::test]
async fn a_participant_proposes_a_place_and_an_administrator_creates_it() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let account = Uuid::new_v4();
    let token = participant(&harness, account);

    let (status, proposal) = submit(
        &harness,
        &token,
        json!({
            "kind": "new_entity",
            "programmeId": programme,
            "name": "Pico del Proposal",
            "geometry": a_point(-5.85, 43.38),
            "note": "A summit missing from the catalogue; the local club activates here.",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    assert_eq!(proposal["status"], "open");
    assert_eq!(proposal["kind"], "new_entity");
    // The submitter is the caller on their own route, so the field is not echoed back.
    assert!(proposal["submittedBy"].is_null(), "{proposal}");

    let proposal_id = Uuid::parse_str(proposal["id"].as_str().expect("an id")).unwrap();

    // Nothing in the catalogue changed: a proposal is a request, not a write.
    let entities: i64 = sqlx::query_scalar("SELECT count(*) FROM entity WHERE name = $1")
        .bind("Pico del Proposal")
        .fetch_one(&harness.pool)
        .await
        .expect("counting entities");
    assert_eq!(entities, 0, "a proposal must not create an entity");

    // The reviewer sees it in the queue, with the submitter named.
    let admin = harness.admin();
    let (status, _, queue) = harness
        .send(
            "GET",
            &format!("/v1/admin/proposals?programmeId={programme}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    let queued = queue["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == proposal_id.to_string())
        .unwrap_or_else(|| panic!("the proposal is in the queue: {queue}"));
    assert_eq!(queued["submittedBy"], account.to_string());

    let (status, _, approved) = harness
        .send(
            "POST",
            &format!("/v1/admin/proposals/{proposal_id}/approve"),
            Some(json!({ "note": "Confirmed against the 2024 survey." })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["status"], "approved");
    assert_eq!(
        approved["decisionNote"],
        "Confirmed against the 2024 survey."
    );

    // The entity exists, in draft, with provenance naming the proposal.
    let row: (String, String, String, String, i32) = sqlx::query_as(
        "SELECT e.status, e.entity_type_code, e.slug, p.kind, e.revision
           FROM entity e
           JOIN entity_provenance p ON p.entity_id = e.id
          WHERE p.proposal_id = $1",
    )
    .bind(proposal_id)
    .fetch_one(&harness.pool)
    .await
    .expect("the entity the approval created");
    assert_eq!(
        row.0, "draft",
        "an accepted place is draft until it is published"
    );
    assert_eq!(row.1, "summit", "the programme's default entity type");
    assert!(row.2.starts_with("pico-del-proposal-"), "slug: {}", row.2);
    assert_eq!(row.3, "proposal");

    // The participant sees the decision on their own read.
    let (status, _, mine) = harness
        .send(
            "GET",
            &format!("/v1/proposals/{proposal_id}"),
            None,
            Some(&token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["status"], "approved");
    assert_eq!(
        mine["note"],
        "A summit missing from the catalogue; the local club activates here."
    );
}

#[tokio::test]
async fn one_participant_cannot_see_or_withdraw_anothers_proposal() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let owner = participant(&harness, Uuid::new_v4());
    let stranger = participant(&harness, Uuid::new_v4());

    let (_, proposal) = submit(
        &harness,
        &owner,
        json!({
            "kind": "new_entity",
            "programmeId": programme,
            "name": "Pico Privado",
            "geometry": a_point(-5.86, 43.39),
            "note": "Not the stranger's business which summit this is.",
        }),
    )
    .await;
    let proposal_id = Uuid::parse_str(proposal["id"].as_str().expect("an id")).unwrap();

    // 404 rather than 403 for both: whether somebody else's proposal exists is a fact about
    // them, and this endpoint is not a way to learn it.
    let (status, _, problem) = harness
        .send(
            "GET",
            &format!("/v1/proposals/{proposal_id}"),
            None,
            Some(&stranger),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/proposals/{proposal_id}/withdraw"),
            None,
            Some(&stranger),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");

    // The owner can, and the row survives as the record of the withdrawal.
    let (status, _, withdrawn) = harness
        .send(
            "POST",
            &format!("/v1/proposals/{proposal_id}/withdraw"),
            None,
            Some(&owner),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{withdrawn}");
    assert_eq!(withdrawn["status"], "withdrawn");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM proposal WHERE id = $1")
        .bind(proposal_id)
        .fetch_one(&harness.pool)
        .await
        .expect("counting the proposal");
    assert_eq!(rows, 1, "a withdrawn proposal is history, not a deletion");
}

#[tokio::test]
async fn a_decided_proposal_cannot_be_withdrawn_and_a_rejected_place_can_be_proposed_again() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let account = Uuid::new_v4();
    let token = participant(&harness, account);
    let admin = harness.admin();

    let (_, proposal) = submit(
        &harness,
        &token,
        json!({
            "kind": "new_entity",
            "programmeId": programme,
            "name": "Pico Rechazado",
            "geometry": a_point(-5.87, 43.40),
            "note": "Believed to be a summit; the reviewer may know better.",
        }),
    )
    .await;
    let proposal_id = Uuid::parse_str(proposal["id"].as_str().expect("an id")).unwrap();

    // A rejection without a note is refused: "no" is not a reason.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/proposals/{proposal_id}/reject"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");

    let (status, _, rejected) = harness
        .send(
            "POST",
            &format!("/v1/admin/proposals/{proposal_id}/reject"),
            Some(json!({ "note": "This is a trig point, not a summit." })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["status"], "rejected");

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/proposals/{proposal_id}/withdraw"),
            None,
            Some(&token),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    // Rejection is a decision about one proposal, not a ban on the place.
    let (status, again) = submit(
        &harness,
        &token,
        json!({
            "kind": "new_entity",
            "programmeId": programme,
            "name": "Pico Rechazado",
            "geometry": a_point(-5.87, 43.40),
            "note": "Re-submitted with the evidence the reviewer asked for.",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{again}");
}

#[tokio::test]
async fn a_second_open_proposal_for_the_same_place_is_refused() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let token = participant(&harness, Uuid::new_v4());
    let body = json!({
        "kind": "new_entity",
        "programmeId": programme,
        "name": "Pico Duplicado",
        "geometry": a_point(-5.88, 43.41),
        "note": "The same place twice would fill the queue with duplicates.",
    });

    let (status, first) = submit(&harness, &token, body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let (status, second) = submit(&harness, &token, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{second}");
    assert!(
        second["detail"]
            .as_str()
            .unwrap_or("")
            .contains("already have a proposal open"),
        "{second}"
    );
}

#[tokio::test]
async fn a_proposal_for_a_geometry_the_programme_refuses_is_refused() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    // A programme whose summit category is a point: a polygon is somebody's park, not a summit.
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let token = participant(&harness, Uuid::new_v4());

    let (status, problem) = submit(
        &harness,
        &token,
        json!({
            "kind": "new_entity",
            "programmeId": programme,
            "name": "Parque Entero",
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[-5.9, 43.3], [-5.8, 43.3], [-5.8, 43.4], [-5.9, 43.4], [-5.9, 43.3]]]
            },
            "note": "An area proposed for a programme that accepts a point.",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or("")
            .contains("geometry.type_not_allowed"),
        "the refusal names the code: {problem}"
    );
}

#[tokio::test]
async fn a_participant_cannot_decide_and_an_administrator_cannot_propose() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let token = participant(&harness, Uuid::new_v4());
    let admin = harness.admin();

    // The participant's token on the review queue: the audience is what refuses it, before
    // the scope is even asked for.
    let (status, _, problem) = harness
        .send("GET", "/v1/admin/proposals", None, Some(&token))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");

    // An administrator does not propose: that is the participant's route, and accepting it
    // here would create a proposal an administrator could then approve for themselves.
    let (status, _, problem) = harness
        .send(
            "POST",
            "/v1/proposals",
            Some(json!({
                "kind": "new_entity",
                "programmeId": programme,
                "name": "Pico del Administrador",
                "geometry": a_point(-5.89, 43.42),
                "note": "An administrator trying the participant route.",
            })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
}

#[tokio::test]
async fn a_correction_is_applied_to_the_entity_and_leaves_a_review_row() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme("pota-test", programme);
    let account = Uuid::new_v4();
    let token = participant(&harness, account);
    let admin = harness.admin();

    // An entity to correct, created the way the importer would.
    let entity_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO entity (id, programme_id, entity_type_code, name, slug, status, geom, centroid)
         VALUES ($1, $2, 'summit', 'Pico Original', 'pico-original', 'published',
                 ST_SetSRID(ST_MakePoint(-5.80, 43.35), 4326),
                 ST_SetSRID(ST_MakePoint(-5.80, 43.35), 4326))",
    )
    .bind(entity_id)
    .bind(programme)
    .execute(&harness.pool)
    .await
    .expect("an entity");

    let (status, proposal) = submit(
        &harness,
        &token,
        json!({
            "kind": "correction",
            "entityId": entity_id,
            "geometry": a_point(-5.81, 43.36),
            "name": "Pico Corregido",
            "note": "The coordinate is 100 m east of the true summit.",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    let proposal_id = Uuid::parse_str(proposal["id"].as_str().expect("an id")).unwrap();
    assert_eq!(proposal["entityId"], entity_id.to_string());
    assert_eq!(proposal["entityName"], "Pico Original");

    let (status, _, approved) = harness
        .send(
            "POST",
            &format!("/v1/admin/proposals/{proposal_id}/approve"),
            Some(json!({})),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");

    let row: (String, i32, f64) =
        sqlx::query_as("SELECT name, revision, ST_X(geom)::float8 FROM entity WHERE id = $1")
            .bind(entity_id)
            .fetch_one(&harness.pool)
            .await
            .expect("the corrected entity");
    assert_eq!(row.0, "Pico Corregido");
    assert_eq!(row.1, 2, "a correction is a change like any other");
    assert!(
        (row.2 - -5.81).abs() < 1e-9,
        "the geometry moved: {}",
        row.2
    );

    let reviews: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM entity_review WHERE entity_id = $1 AND decision = 'approve'",
    )
    .bind(entity_id)
    .fetch_one(&harness.pool)
    .await
    .expect("counting reviews");
    assert_eq!(reviews, 1, "the decision is recorded against the entity");

    // No provenance row: a correction changes a place that already has an origin.
    let provenance: i64 =
        sqlx::query_scalar("SELECT count(*) FROM entity_provenance WHERE entity_id = $1")
            .bind(entity_id)
            .fetch_one(&harness.pool)
            .await
            .expect("counting provenance");
    assert_eq!(provenance, 0);
}

#[tokio::test]
async fn approving_twice_refuses_the_second_decision() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let programme = Uuid::new_v4();
    harness.core.register_programme_with(
        "pota-test",
        programme,
        Some("summit"),
        &[("summit", &["Point"][..])],
    );
    let token = participant(&harness, Uuid::new_v4());
    let admin = harness.admin();

    let (_, proposal) = submit(
        &harness,
        &token,
        json!({
            "kind": "new_entity",
            "programmeId": programme,
            "name": "Pico Una Vez",
            "geometry": a_point(-5.82, 43.37),
            "note": "Approved once; the second decision must be refused.",
        }),
    )
    .await;
    let proposal_id = Uuid::parse_str(proposal["id"].as_str().expect("an id")).unwrap();

    let (status, _, first) = harness
        .send(
            "POST",
            &format!("/v1/admin/proposals/{proposal_id}/approve"),
            Some(json!({})),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/proposals/{proposal_id}/reject"),
            Some(json!({ "note": "Changed my mind." })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    let entities: i64 =
        sqlx::query_scalar("SELECT count(*) FROM entity WHERE name = 'Pico Una Vez'")
            .fetch_one(&harness.pool)
            .await
            .expect("counting entities");
    assert_eq!(entities, 1, "one approval, one entity");
}
