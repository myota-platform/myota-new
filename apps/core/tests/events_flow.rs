//! The event feed and the relay, against a real PostgreSQL.
//!
//! The library's conformance suite (`libs/ops/rust/tests/conformance.rs`) already proves that
//! `relay_drain` publishes in seq order and that `read_events` returns only published rows. What
//! these tests add is the part only this service can get wrong: the **HTTP surface** — who may
//! read it, what the envelope looks like, that the cursor and the type filter behave, and that a
//! consumer's position is monotonic.
//!
//! That surface is not decoration. The contract first declared `security: []` here, and an
//! unauthenticated feed would have handed the verification link inside
//! `core.notification.requested.v1` to anything that could reach the port.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::{bearer, Harness};
use uuid::Uuid;

/// Writes one event into the outbox, in its own transaction, and returns its type.
async fn write_event(harness: &Harness, event_type: &str, subject: &str, data: Value) -> Uuid {
    let mut transaction = harness.pool.begin().await.expect("a transaction");
    let id = myota_core::outbox::enqueue(&mut transaction, event_type, subject, data)
        .await
        .expect("enqueuing");
    transaction.commit().await.expect("committing");
    id
}

/// The service token, minted the way a peer would get one.
async fn service_token(harness: &Harness) -> String {
    let (status, _, body) = harness
        .send(
            "POST",
            "/internal/token",
            Some(
                json!({ "service": support::TEST_SERVICE, "secret": support::TEST_SERVICE_SECRET }),
            ),
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["accessToken"].as_str().expect("a token").to_string()
}

/// Drains the outbox until nothing more can be published, waiting out a transient block.
///
/// X5's rule is that an event is published only once its inserting transaction is older than
/// the oldest transaction still running — so while **another test's** transaction is open, a
/// drain publishes nothing. In production the relay ticks every second and the block clears on
/// its own; a test has to wait the same way rather than assert on the first pass.
/// Drains until this type has nothing unpublished left, or thirty seconds pass.
///
/// A drain returning zero is ambiguous: it means either "nothing left" or "blocked by an open
/// transaction". Only the *type* tells them apart, so the loop watches the type.
async fn drain_until_published(harness: &Harness, event_type: &str) {
    let store = myota_ops::Store::new(harness.pool.clone());
    for _ in 0..600 {
        let _ = store.relay_drain(500).await;
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ops.outbox_event
              WHERE type = $1 AND published_at IS NULL",
        )
        .bind(event_type)
        .fetch_one(&harness.pool)
        .await
        .expect("counting");
        if left == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{event_type} was still unpublished after thirty seconds");
}

async fn drain_until_quiet(harness: &Harness) -> usize {
    let store = myota_ops::Store::new(harness.pool.clone());
    let mut total = 0;
    // Up to 30 seconds: another *test binary* running against the same database can hold an
    // open transaction, and while it exists nothing is settled. `make test` runs the binaries in
    // parallel, so this is the common case, not an edge one.
    for _ in 0..600 {
        match store.relay_drain(500).await {
            Ok(0) => break,
            Ok(count) => total += count,
            Err(error) => panic!("a drain failed: {error}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    total
}

/// A type no other run of this file used.
///
/// The events table is shared with every other suite and with the service itself, so a test
/// that asserted on a fixed type would count another run's rows — the same defect that made
/// `a_security_event_from_the_last_day_is_grouped_by_type` fail on its seventeenth run.
fn unique_type(name: &str) -> String {
    format!(
        "core.test.{name}.{}.v1",
        &Uuid::new_v4().simple().to_string()[..10]
    )
}

async fn feed(harness: &Harness, token: &str, query: &str) -> (StatusCode, Value) {
    let (status, _, body) = harness
        .send(
            "GET",
            &format!("/internal/events{query}"),
            None,
            &[bearer(token)],
        )
        .await;
    (status, body)
}

#[tokio::test]
async fn the_feed_and_the_position_require_a_service_token() {
    let Some(harness) = Harness::new().await else {
        return;
    };

    // No credential.
    let (status, _, body) = harness.send("GET", "/internal/events", None, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // An administrator's session token: the right signature, the wrong audience.
    let email = Harness::email("feed-admin");
    let provisioned = harness
        .provision(&email, "an-administrator-passphrase")
        .await;
    let session = harness
        .sign_in(&email, "an-administrator-passphrase", &provisioned.secret)
        .await;
    let (status, _, body) = harness
        .send("GET", "/internal/events", None, &[bearer(&session.token)])
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a session token must not read the feed: {body}"
    );

    let token = service_token(&harness).await;
    let (status, body) = feed(&harness, &token, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, body) = harness
        .send(
            "POST",
            "/internal/events/ack",
            Some(json!({ "consumer": "x" })),
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn a_written_event_is_invisible_until_the_relay_publishes_it() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let token = service_token(&harness).await;
    let subject = format!("account:{}", Uuid::new_v4());
    let event_type = unique_type("feed");
    let id = write_event(
        &harness,
        &event_type,
        &subject,
        json!({ "accountId": subject.trim_start_matches("account:") }),
    )
    .await;

    // Nothing published: the feed is empty at a cursor of zero, and `nextSeq` stays there so a
    // consumer does not skip what the relay has not made visible.
    let (status, before) = feed(
        &harness,
        &token,
        &format!("?after=0&limit=100&types={event_type}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert_eq!(
        before["events"].as_array().map(Vec::len),
        Some(0),
        "an unpublished event must not be readable: {before}"
    );

    // A drain publishes it. `relay_once` claims **one** partition and publishes one batch from
    // it, which is why the relay loop ticks every second across sixteen partitions rather than
    // doing a full pass; asserting "one call publishes the event I wrote" would depend on which
    // partition the claim happened to take.
    drain_until_published(&harness, &event_type).await;

    let (status, after) = feed(
        &harness,
        &token,
        &format!("?after=0&limit=100&types={event_type}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{after}");
    let events = after["events"].as_array().expect("events");
    assert_eq!(events.len(), 1, "{after}");
    let event = &events[0];
    assert_eq!(event["id"], id.to_string(), "{event}");
    assert_eq!(event["type"], event_type.as_str());
    assert_eq!(event["subject"], subject.as_str());
    assert!(
        event["data"]["accountId"].is_string(),
        "the body is flattened beside the attributes: {event}"
    );
    assert!(
        event["seq"].as_i64().unwrap_or(0) > 0,
        "an envelope carries its seq: {event}"
    );
    assert!(after["more"] == false, "{after}");

    // A second pass publishes nothing: there is nothing left anywhere.
    let again = drain_until_quiet(&harness).await;
    assert_eq!(again, 0, "a second pass must publish nothing");
}

#[tokio::test]
async fn the_cursor_advances_and_a_type_filter_skips_the_rest() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let token = service_token(&harness).await;

    let one = unique_type("one");
    let two = unique_type("two");
    write_event(&harness, &one, "account:one", json!({ "n": 1 })).await;
    write_event(&harness, &two, "account:two", json!({ "n": 2 })).await;
    drain_until_quiet(&harness).await;

    // Both types, one row a page: the page is the first of the two and `more` says so.
    let (_, first) = feed(
        &harness,
        &token,
        &format!("?after=0&limit=1&types={one},{two}"),
    )
    .await;
    let page = first["events"].as_array().expect("events");
    assert_eq!(page.len(), 1, "the limit is the page size: {first}");
    assert!(
        first["more"] == true,
        "there is more past a one-row page: {first}"
    );
    let cursor = first["nextSeq"].as_i64().expect("a cursor");

    let (_, second) = feed(
        &harness,
        &token,
        &format!("?after={cursor}&limit=10&types={one},{two}"),
    )
    .await;
    let page = second["events"].as_array().expect("events");
    assert!(
        !page.iter().any(|event| event["n"] == 1),
        "the cursor must not re-deliver: {second}"
    );

    // The filter answers with one type and the cursor still advances past the others.
    let (_, filtered) = feed(&harness, &token, &format!("?after=0&limit=100&types={two}")).await;
    let page = filtered["events"].as_array().expect("events");
    assert_eq!(page.len(), 1, "{filtered}");
    assert_eq!(page[0]["type"], two.as_str());
}

#[tokio::test]
async fn a_consumers_position_is_recorded_and_a_lower_one_is_ignored() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let token = service_token(&harness).await;
    let consumer = format!("test-{}", &Uuid::new_v4().simple().to_string()[..8]);

    for (seq, expected) in [(50_i64, 50_i64), (10, 50)] {
        let (status, _, body) = harness
            .send(
                "POST",
                "/internal/events/ack",
                Some(json!({ "consumer": consumer, "source": "core", "seq": seq })),
                &[bearer(&token)],
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

        let recorded: i64 = sqlx::query_scalar(
            "SELECT last_acked_seq FROM ops.event_ack WHERE consumer = $1 AND source = 'core'",
        )
        .bind(&consumer)
        .fetch_one(&harness.pool)
        .await
        .expect("the recorded position");
        assert_eq!(
            recorded, expected,
            "an ack must never move the floor backwards"
        );
    }
}

/// X21's acceptance at the unit level: the relay publishes what is written, and idles after.
#[tokio::test]
async fn the_relay_publishes_and_then_idles() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let store = myota_ops::Store::new(harness.pool.clone());

    // Scoped to this test's own type: the outbox is shared with every other suite running
    // against the same database, so a global count races them.
    let event_type = unique_type("relay");
    write_event(&harness, &event_type, "account:relay", json!({})).await;

    let unpublished = |event_type: String, pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM ops.outbox_event
              WHERE type = $1 AND published_at IS NULL",
        )
        .bind(event_type)
        .fetch_one(&pool)
        .await
        .expect("counting")
    };

    assert_eq!(
        unpublished(event_type.clone(), harness.pool.clone()).await,
        1,
        "the event is waiting"
    );

    drain_until_published(&harness, &event_type).await;

    assert_eq!(
        unpublished(event_type.clone(), harness.pool.clone()).await,
        0,
        "the relay published this test's event"
    );

    let again = store.relay_once(100).await.expect("an idle pass");
    assert_eq!(again, 0, "an idle relay publishes nothing");
}

/// `/internal/introspect`: the whole picture a peer needs, and the same audience the routes use.
#[tokio::test]
async fn introspection_answers_scopes_and_audience_for_a_service() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let token = service_token(&harness).await;

    let email = Harness::email("introspect");
    let account_id = harness
        .account_with_role(&email, "an-administrator-passphrase", "programme_reviewer")
        .await;

    let (status, _, body) = harness
        .send(
            "POST",
            "/internal/introspect",
            Some(json!({ "accountId": account_id })),
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accountId"], account_id.to_string());
    assert_eq!(body["active"], true);
    assert_eq!(
        body["audience"], "admin",
        "an account whose grant carries a scope is an administrator: {body}"
    );
    assert!(
        body["scopes"]
            .as_array()
            .expect("scopes")
            .iter()
            .any(|scope| scope == "geodata.review"),
        "{body}"
    );

    // A participant: active, no scopes, the participant audience.
    let plain_email = Harness::email("introspect-plain");
    let plain = harness.participant(&plain_email).await;
    let (status, _, body) = harness
        .send(
            "POST",
            "/internal/introspect",
            Some(json!({ "accountId": plain })),
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["audience"], "participant", "{body}");
    assert_eq!(body["scopes"].as_array().map(Vec::len), Some(0), "{body}");

    // An unknown account is a 404, and no credential is a 401.
    let (status, _, _) = harness
        .send(
            "POST",
            "/internal/introspect",
            Some(json!({ "accountId": Uuid::new_v4() })),
            &[bearer(&token)],
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, _) = harness
        .send(
            "POST",
            "/internal/introspect",
            Some(json!({ "accountId": account_id })),
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
