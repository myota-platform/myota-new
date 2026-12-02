//! Import schedules and snapshots (A19), end to end.
//!
//! The properties worth holding:
//!
//!   * a schedule created through the API is **picked up by the tick** — driven directly, not by
//!     waiting — and produces exactly one job per slot;
//!   * a slot already fired is not fired again by a second tick;
//!   * deleting a schedule stops it without touching the runs it produced;
//!   * a cron the worker cannot parse is refused with **the parser's own message**, and a local
//!     source cannot be scheduled at all;
//!   * snapshots list newest first and page.
//!
//! **They need a database with PostGIS.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use chrono::{Datelike, Duration, Utc};
use serde_json::json;
use support::Harness;
use uuid::Uuid;

/// The next 03:00 UTC after `now`.
fn next_three_am(now: chrono::DateTime<Utc>) -> chrono::DateTime<Utc> {
    use chrono::TimeZone;
    let today = Utc
        .with_ymd_and_hms(now.year(), now.month(), now.day(), 3, 0, 0)
        .single()
        .expect("a valid instant");
    if today > now {
        today
    } else {
        today + Duration::days(1)
    }
}

/// Creates a source with a format, the way the console does.
async fn source(harness: &Harness, format: &str) -> Uuid {
    let admin = harness.admin();
    let (status, _, created) = harness
        .send(
            "POST",
            "/v1/admin/sources",
            Some(json!({
                "name": format!("Source {format} {}", Uuid::new_v4()),
                "adapter": "GOVERNMENT_GIS",
                "defaultFormat": format,
                "licence": "CC-BY-4.0",
                "attribution": "The test fixture",
            })),
            Some(&admin.token),
        )
        .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "{status}: {created}"
    );
    Uuid::parse_str(created["id"].as_str().expect("a source id")).unwrap()
}

#[tokio::test]
async fn a_schedule_created_through_the_api_is_fired_by_the_tick_once_per_slot() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source_id = source(&harness, "wfs_geojson").await;
    let programme = Uuid::new_v4();

    let (status, _, schedule) = harness
        .send(
            "POST",
            &format!("/v1/admin/sources/{source_id}/schedules"),
            Some(json!({ "cron": "0 3 * * *", "programmeId": programme })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    assert_eq!(schedule["cron"], "0 3 * * *");
    assert_eq!(schedule["enabled"], true);
    assert!(schedule["lastRunAt"].is_null());

    // The tick, driven directly with an instant just past the next 03:00 UTC. Waiting for it
    // would make this test take a day, and the tick takes `now` as an argument precisely so it
    // does not have to.
    let now = next_three_am(Utc::now()) + Duration::seconds(1);
    let first = myota_geodata::schedules::tick(&harness.pool, now)
        .await
        .expect("the tick");
    assert_eq!(first.considered, 1, "one enabled schedule");
    assert_eq!(first.fired, 1, "one slot due");

    let jobs: Vec<(String, Option<chrono::DateTime<Utc>>)> =
        sqlx::query_as("SELECT kind, scheduled_for FROM ops.job WHERE kind = 'import.refresh'")
            .fetch_all(&harness.pool)
            .await
            .expect("the job");
    assert_eq!(jobs.len(), 1, "one job for one slot");
    assert_eq!(jobs[0].0, "import.refresh");
    assert!(jobs[0].1.is_some(), "the slot is recorded on the job");

    // A second tick at the same instant: the slot is taken, so nothing fires.
    let second = myota_geodata::schedules::tick(&harness.pool, now)
        .await
        .expect("the second tick");
    assert_eq!(second.fired, 0, "a slot fires once");

    // And `last_run_at` moved, so the console can show when it last ran.
    let (_, _, listed) = harness
        .send(
            "GET",
            &format!("/v1/admin/sources/{source_id}/schedules"),
            None,
            Some(&admin.token),
        )
        .await;
    assert!(listed["items"][0]["lastRunAt"].is_string(), "{listed}");
}

#[tokio::test]
async fn deleting_a_schedule_stops_it_and_leaves_its_runs_alone() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source_id = source(&harness, "arcgis").await;
    let programme = Uuid::new_v4();

    let (status, _, schedule) = harness
        .send(
            "POST",
            &format!("/v1/admin/sources/{source_id}/schedules"),
            Some(json!({ "cron": "0 3 * * *", "programmeId": programme })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("an id").to_string();

    myota_geodata::schedules::tick(&harness.pool, Utc::now() + Duration::days(2))
        .await
        .expect("the tick");
    let before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ops.job WHERE kind = 'import.refresh'")
            .fetch_one(&harness.pool)
            .await
            .expect("counting jobs");
    assert_eq!(before, 1, "the schedule fired once");

    let (status, _, _) = harness
        .send(
            "DELETE",
            &format!("/v1/admin/sources/{source_id}/schedules/{schedule_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let after = myota_geodata::schedules::tick(&harness.pool, Utc::now() + Duration::days(20))
        .await
        .expect("the tick after deletion");
    assert_eq!(after.considered, 0, "the schedule is gone");
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ops.job WHERE kind = 'import.refresh'")
            .fetch_one(&harness.pool)
            .await
            .expect("counting jobs");
    assert_eq!(
        jobs, before,
        "deleting the schedule fires nothing and removes nothing"
    );
}

#[tokio::test]
async fn a_local_source_cannot_be_scheduled_and_a_bad_cron_is_refused_by_the_parser() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let local = source(&harness, "geojson").await;
    let remote = source(&harness, "wfs_geojson").await;
    let programme = Uuid::new_v4();

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/sources/{local}/schedules"),
            Some(json!({ "cron": "0 3 * * *", "programmeId": programme })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or("")
            .contains("uploaded file"),
        "the refusal says why: {problem}"
    );

    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/sources/{remote}/schedules"),
            Some(json!({ "cron": "0 3 * *", "programmeId": programme })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or("")
            .contains("4 field(s)"),
        "the parser's own message, not a hand-written one: {problem}"
    );

    // A schedule without a programme would fire runs nobody could categorise.
    let (status, _, problem) = harness
        .send(
            "POST",
            &format!("/v1/admin/sources/{remote}/schedules"),
            Some(json!({ "cron": "0 3 * * *" })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
}

#[tokio::test]
async fn a_disabled_schedule_does_not_fire_and_patching_it_resumes() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source_id = source(&harness, "wfs_geojson").await;

    let (_, _, schedule) = harness
        .send(
            "POST",
            &format!("/v1/admin/sources/{source_id}/schedules"),
            Some(json!({
                "cron": "0 3 * * *",
                "programmeId": Uuid::new_v4(),
                "enabled": false,
            })),
            Some(&admin.token),
        )
        .await;
    let schedule_id = schedule["id"].as_str().expect("an id").to_string();

    let ticked = myota_geodata::schedules::tick(&harness.pool, Utc::now() + Duration::days(2))
        .await
        .expect("the tick");
    assert_eq!(ticked.fired, 0, "a disabled schedule fires nothing");

    let (status, _, patched) = harness
        .send(
            "PATCH",
            &format!("/v1/admin/sources/{source_id}/schedules/{schedule_id}"),
            Some(json!({ "enabled": true, "cron": "30 4 * * *" })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["enabled"], true);
    assert_eq!(patched["cron"], "30 4 * * *");

    let ticked = myota_geodata::schedules::tick(&harness.pool, Utc::now() + Duration::days(2))
        .await
        .expect("the tick");
    assert_eq!(ticked.fired, 1, "enabling it lets it fire");
}

#[tokio::test]
async fn snapshots_list_newest_first_and_page() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source_id = source(&harness, "geojson").await;

    let mut ids = Vec::new();
    for index in 0..3 {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO source_snapshot (id, source_id, checksum, object_key, feature_count, retrieved_at, created_at)
             VALUES ($1, $2, $3, $4, $5, now() - ($6 || ' hours')::interval, now() - ($6 || ' hours')::interval)",
        )
        .bind(id)
        .bind(source_id)
        .bind(format!("{index:064x}"))
        .bind(format!("imports/{id}/source"))
        .bind(100 + index)
        .bind(index.to_string())
        .execute(&harness.pool)
        .await
        .expect("a snapshot");
        ids.push(id.to_string());
    }

    let (status, _, page) = harness
        .send(
            "GET",
            &format!("/v1/admin/sources/{source_id}/snapshots?limit=2"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "a page of two");
    assert_eq!(items[0]["id"], ids[0], "newest first");
    assert_eq!(
        items[0]["featureCount"], 100,
        "the newest snapshot's own count"
    );
    assert!(page["nextCursor"].is_string(), "more to come: {page}");

    let cursor = page["nextCursor"].as_str().unwrap();
    let (status, _, second) = harness
        .send(
            "GET",
            &format!("/v1/admin/sources/{source_id}/snapshots?limit=2&cursor={cursor}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let items = second["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], ids[2], "the oldest, last");

    // A source that does not exist is a 404 rather than an empty page.
    let (status, _, _) = harness
        .send(
            "GET",
            &format!("/v1/admin/sources/{}/snapshots", Uuid::new_v4()),
            None,
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
