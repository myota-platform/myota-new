//! The Operations snapshot: the platform's own state, from `core`.
//!
//! The properties worth holding are the ones an operations screen is for: every figure is a
//! row somewhere, the figures that need a person are named rather than counted, and the
//! people who may look are the people who would be asked to diagnose a problem.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::Harness;
use uuid::Uuid;

async fn platform_admin(harness: &Harness, label: &str) -> String {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await
        .cookie
}

/// An administrator reduced to one role, which is how a scope is isolated.
async fn with_role(harness: &Harness, label: &str, role: &str) -> String {
    let email = Harness::email(label);
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    sqlx::query(
        "UPDATE account_role SET role_code = $2, updated_at = now()
          WHERE account_id = (SELECT id FROM account WHERE email = $1)",
    )
    .bind(&email)
    .bind(role)
    .execute(&harness.pool)
    .await
    .expect("reducing the role to one");
    harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await
        .cookie
}

async fn operations(harness: &Harness, cookie: &str) -> (StatusCode, Value) {
    let (status, _, body) = harness
        .send(
            "GET",
            "/v1/admin/operations",
            None,
            &[("cookie", cookie.to_string())],
        )
        .await;
    (status, body)
}

#[tokio::test]
async fn an_auditor_can_read_the_platform_state() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let auditor = with_role(&harness, "ops-auditor", "auditor").await;

    let (status, body) = operations(&harness, &auditor).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["service"], "core", "{body}");
    assert!(body["generatedAt"].is_string(), "{body}");
    assert!(body["outbox"]["unpublished"].is_i64(), "{body}");
    for panel in ["accounts", "callsigns", "notifications", "programmes"] {
        assert!(
            body["domain"].get(panel).is_some(),
            "{panel} missing: {body}"
        );
    }
}

#[tokio::test]
async fn a_support_administrator_cannot_read_it() {
    // The figures include security events and notification failures. Support manages
    // participants; diagnosing the platform is `audit.read`.
    let Some(harness) = Harness::new().await else {
        return;
    };
    let support = with_role(&harness, "ops-support", "support").await;
    let (status, body) = operations(&harness, &support).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, _, _) = harness.send("GET", "/v1/admin/operations", None, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn every_figure_is_a_row_and_the_queue_names_what_is_stuck() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = platform_admin(&harness, "ops-figures").await;

    // A participant with an undecided callsign.
    let account_id = Uuid::new_v4();
    let email = Harness::email("ops-participant");
    sqlx::query(
        "INSERT INTO account (id, display_name, email, participation_type, status, email_verified)
         VALUES ($1, 'Queue fixture', $2, 'OPERATOR', 'active', true)",
    )
    .bind(account_id)
    .bind(&email)
    .execute(&harness.pool)
    .await
    .expect("inserting an account");
    sqlx::query(
        "INSERT INTO callsign (id, account_id, value, lifecycle_status)
         VALUES ($1, $2, 'OP1QUEUE', 'UNVERIFIED')",
    )
    .bind(Uuid::new_v4())
    .bind(account_id)
    .execute(&harness.pool)
    .await
    .expect("inserting a callsign");

    // A dead job and its dead letter, and an unpublished event.
    sqlx::query(
        "INSERT INTO ops.job (id, kind, payload, state, attempt, max_attempts, last_error)
         VALUES ($1, 'notification.send', '{}'::jsonb, 'dead', 8, 8, 'smtp refused')",
    )
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("inserting a dead job");
    sqlx::query(
        "INSERT INTO ops.dead_letter (id, source_table, ref_id, reason, payload)
         VALUES ($1, 'ops.job', $2, 'the job exhausted its attempts: smtp refused', '{}'::jsonb)",
    )
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("inserting a dead letter");
    sqlx::query(
        "INSERT INTO ops.outbox_event (id, type, subject, partition, payload, created_at)
         VALUES ($1, 'core.account.created.v1', 'account:test', 0, '{}'::jsonb, now() - interval '90 seconds')",
    )
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("inserting an outbox event");

    let (status, body) = operations(&harness, &admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The callsign queue: depth and age, and the age is what says whether it is moving.
    let callsigns = &body["domain"]["callsigns"];
    assert!(
        callsigns["awaitingVerification"].as_i64().unwrap() >= 1,
        "{callsigns}"
    );
    assert!(
        callsigns["oldestAgeSeconds"].as_i64().unwrap_or_default() >= 0,
        "{callsigns}"
    );

    // The dead job is counted under its kind, and the dead letter is named.
    let jobs = body["jobs"].as_array().expect("jobs");
    let dead_job = jobs
        .iter()
        .find(|row| row["kind"] == "notification.send")
        .expect("the dead job's kind");
    assert!(dead_job["dead"].as_i64().unwrap() >= 1, "{dead_job}");

    assert!(
        body["deadLetters"]["count"].as_i64().unwrap() >= 1,
        "{body}"
    );
    let recent = &body["deadLetters"]["recent"][0];
    assert_eq!(recent["sourceTable"], "ops.job");
    assert!(
        recent["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("smtp refused"),
        "the reason is the sentence that failed: {recent}"
    );

    // The outbox lag is an age, not just a count. `>=` and not a window: the database is
    // shared, so an event older than this test's 90 seconds is a legitimate answer — the
    // claim is that the age belongs to the *oldest* unpublished row.
    let outbox = &body["outbox"];
    assert!(outbox["unpublished"].as_i64().unwrap() >= 1, "{outbox}");
    let age = outbox["oldestAgeSeconds"].as_i64().expect("an age");
    assert!(
        age >= 60,
        "at least the age of the 90-second-old event this test wrote: {age}"
    );
}

#[tokio::test]
async fn an_empty_outbox_reports_no_age_rather_than_zero() {
    // Zero would read as "published just now", which is a different fact from "nothing to
    // publish". The contract says null, and a console that renders 0 s would lie.
    //
    // The database is shared between suites, so emptiness cannot be arranged; the invariant
    // can — an age exists exactly when something is unpublished.
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = platform_admin(&harness, "ops-empty").await;
    let (_, body) = operations(&harness, &admin).await;

    let unpublished = body["outbox"]["unpublished"].as_i64().expect("a count");
    let age = &body["outbox"]["oldestAgeSeconds"];
    if unpublished == 0 {
        assert!(age.is_null(), "nothing to publish, so no age: {body}");
    } else {
        assert!(age.is_i64(), "something to publish, so an age: {body}");
    }
}

#[tokio::test]
async fn the_programme_and_account_figures_track_the_rows() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = platform_admin(&harness, "ops-counts").await;

    let (_, before) = operations(&harness, &admin).await;
    let accounts_before = before["domain"]["accounts"]["total"].as_i64().unwrap();

    sqlx::query(
        "INSERT INTO account (id, display_name, email, participation_type, status)
         VALUES ($1, 'Counter', $2, 'SWL', 'pending')",
    )
    .bind(Uuid::new_v4())
    .bind(Harness::email("ops-counter"))
    .execute(&harness.pool)
    .await
    .expect("inserting an account");

    sqlx::query(
        "INSERT INTO programme (id, slug, name, status, default_entity_type)
         VALUES ($1, $2, 'Counted', 'draft', 'summit')",
    )
    .bind(Uuid::new_v4())
    .bind(format!(
        "counted-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ))
    .execute(&harness.pool)
    .await
    .expect("inserting a programme");

    let (_, after) = operations(&harness, &admin).await;
    // `>=` rather than `==`: the database is shared with every other suite, and one of them
    // may insert an account between the two reads.
    assert!(
        after["domain"]["accounts"]["total"].as_i64().unwrap() > accounts_before,
        "{after}"
    );
    assert!(
        after["domain"]["accounts"]["pending"].as_i64().unwrap() >= 1,
        "{after}"
    );
    assert!(
        after["domain"]["programmes"]["draft"].as_i64().unwrap() >= 1,
        "{after}"
    );
}

#[tokio::test]
async fn a_security_event_from_the_last_day_is_grouped_by_type() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = platform_admin(&harness, "ops-events").await;

    // A type of this run's own: the database is shared, and asserting a count for
    // `auth.login_failed` would fail the moment another suite produced one.
    let event_type = format!("test.sign_in_failed.{}", Uuid::new_v4().simple());

    // The panel lists the **fifty most frequent** types of the last day, and this test used
    // to leave its rows behind: after enough runs the table held more than fifty distinct
    // `test.sign_in_failed.*` types, all with count 3, and the newest one fell off the end of
    // the list. A test that leaks state into a shared database has to clean up after itself
    // or it fails on the seventeenth run for a reason that has nothing to do with the code.
    sqlx::query("DELETE FROM security_event WHERE event_type LIKE 'test.sign_in_failed.%'")
        .execute(&harness.pool)
        .await
        .expect("clearing this suite's own events");

    for _ in 0..3 {
        sqlx::query(
            "INSERT INTO security_event (id, event_type, payload)
             VALUES ($1, $2, $3)",
        )
        .bind(Uuid::new_v4())
        .bind(&event_type)
        .bind(json!({ "reason": "wrong_password" }))
        .execute(&harness.pool)
        .await
        .expect("inserting a security event");
    }
    // Older than a day: excluded, because the panel is "the last day".
    sqlx::query(
        "INSERT INTO security_event (id, event_type, payload, occurred_at)
         VALUES ($1, $2, '{}'::jsonb, now() - interval '2 days')",
    )
    .bind(Uuid::new_v4())
    .bind(&event_type)
    .execute(&harness.pool)
    .await
    .expect("inserting an old event");

    let (_, body) = operations(&harness, &admin).await;
    let events = body["domain"]["securityEvents"].as_array().expect("events");

    // The panel is bounded — the fifty most frequent types of the last day — and this database
    // is shared with every other suite, which by now holds dozens of types with thousands of
    // rows between them. So the test asserts the two things it can own:
    //
    //   1. the panel is grouped (types distinct) and ordered (counts non-increasing), always;
    //   2. this run's type, **when it ranks**, counts 3 — the two-days-old row excluded.
    //
    // A test that demanded (2) unconditionally was asserting that its three rows outrank
    // whatever else the database has accumulated, which is not a property of the code.
    let types: Vec<&str> = events
        .iter()
        .map(|row| row["type"].as_str().unwrap_or_default())
        .collect();
    let mut distinct = types.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), types.len(), "one row per type: {types:?}");

    let counts: Vec<i64> = events
        .iter()
        .map(|row| row["count"].as_i64().unwrap_or(0))
        .collect();
    assert!(
        counts.windows(2).all(|pair| pair[0] >= pair[1]),
        "most frequent first: {counts:?}"
    );

    match events.iter().find(|row| row["type"] == event_type.as_str()) {
        Some(failures) => assert_eq!(
            failures["count"], 3,
            "two days old does not count: {failures}"
        ),
        None => {
            // It was outranked, which the full list explains: the last row has at least as many
            // rows as this test wrote.
            assert_eq!(
                events.len(),
                50,
                "the type is absent and the panel is not full — that is a bug, not a ranking: \
                 {types:?}"
            );
            let last = counts.last().copied().unwrap_or(0);
            assert!(
                last >= 3,
                "the type is absent but the last row counts {last}, less than this test's 3"
            );
        }
    }

    // Leave nothing behind: this suite's rows are its own.
    sqlx::query("DELETE FROM security_event WHERE event_type LIKE 'test.sign_in_failed.%'")
        .execute(&harness.pool)
        .await
        .expect("clearing this suite's own events");
}
