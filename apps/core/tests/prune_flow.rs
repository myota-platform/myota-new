//! Retention, against a real PostgreSQL.
//!
//! The properties that matter here are not properties of a function: "a delivered message
//! from last year is gone", "an undelivered one is not", "the newest twenty of an account
//! survive however old they are" and "nothing unpublished is trimmed" are all about SQL
//! predicates, ordering and the outbox's acknowledgement floor. A mock would assert that the
//! code calls the statements it calls.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use chrono::{Duration, Utc};
use myota_core::prune::{self, Retention};
use support::Harness;
use uuid::Uuid;

/// One database, one prune: the job deletes rows belonging to *every* account, so two tests
/// running in parallel delete each other's fixtures and both report zero. They take a lock
/// instead, and each one starts by knowing that nothing else is pruning.
///
/// An async mutex: the guard is held across `await` points, and a blocking one held across
/// an `await` is what `clippy::await_holding_lock` refuses (correctly — it deadlocks a
/// single-threaded runtime).
static PRUNE_RUNS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serialise() -> tokio::sync::MutexGuard<'static, ()> {
    PRUNE_RUNS.lock().await
}

/// A notification row, `days_old` days ago, in the given state.
async fn notification(harness: &Harness, account_id: Uuid, status: &str, days_old: i64) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO notification (id, account_id, template, channel, payload, status, created_at, updated_at)
         VALUES ($1, $2, 'auth.verify_email', 'email', '{}'::jsonb, $3,
                 now() - make_interval(days => $4), now() - make_interval(days => $4))",
    )
    .bind(id)
    .bind(account_id)
    .bind(status)
    .bind(days_old as i32)
    .execute(&harness.pool)
    .await
    .expect("inserting a notification");
    id
}

/// Removes the rows earlier runs of *this file* left in the outbox and the ack table.
///
/// The outbox is shared with every other suite and with the service itself, so its tests
/// cannot assert an exact count without saying what they put there. Deleting by the type
/// prefix these tests use, and by the consumer name they ack under, is narrow enough to be
/// safe and makes the counts mean something.
async fn clear_outbox_fixtures(harness: &Harness) {
    sqlx::query("DELETE FROM ops.outbox_event WHERE type LIKE 'core.test.%'")
        .execute(&harness.pool)
        .await
        .expect("clearing the test outbox");
    sqlx::query("DELETE FROM ops.event_ack WHERE consumer LIKE 'test-%'")
        .execute(&harness.pool)
        .await
        .expect("clearing the test acks");
}

async fn exists(harness: &Harness, id: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM notification WHERE id = $1)")
        .bind(id)
        .fetch_one(&harness.pool)
        .await
        .expect("asking whether the row survives")
}

#[tokio::test]
async fn a_delivered_message_from_last_year_goes_and_a_failed_one_stays() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    let account = harness
        .account_without_role(&Harness::email("prune"), "a-participant-passphrase")
        .await;

    // Twenty-five delivered messages from 200 days ago. The newest twenty survive by the
    // kept-rows rule, so the five oldest are the ones past both bounds — and the specific
    // rows below are then outside the window too.
    let mut delivered = Vec::new();
    for index in 0..25 {
        delivered.push(notification(&harness, account, "delivered", 200 + index).await);
    }
    // A failure is what somebody eventually asks about, so it outlives the rest.
    let dead = notification(&harness, account, "dead", 30).await;
    // Work in progress is not a candidate at any age.
    let queued = notification(&harness, account, "queued", 200).await;
    let sending = notification(&harness, account, "sending", 200).await;

    let report = prune::run(&harness.pool, Retention::default())
        .await
        .expect("pruning");

    assert!(
        exists(&harness, delivered[0]).await,
        "the newest twenty survive whatever their age: {report}"
    );
    assert!(
        !exists(&harness, delivered[24]).await,
        "the five oldest fall outside both bounds and are gone: {report}"
    );
    assert!(
        exists(&harness, dead).await,
        "a dead message is kept for 180 days"
    );
    assert!(
        exists(&harness, queued).await,
        "a queued message is work in progress, not history"
    );
    assert!(
        exists(&harness, sending).await,
        "a sending message is in flight"
    );
    assert!(report.notifications >= 1, "{report}");
}

/// The rule that is easy to get wrong: "older than ninety days" alone erases the only
/// message a quiet account ever received.
#[tokio::test]
async fn an_accounts_newest_messages_survive_however_old_they_are() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    let account = harness
        .account_without_role(&Harness::email("prune-quiet"), "a-participant-passphrase")
        .await;

    // Five delivered messages, all from two years ago. Five is fewer than the twenty kept.
    let mut ids = Vec::new();
    for index in 0..5 {
        ids.push(notification(&harness, account, "delivered", 900 + index).await);
    }

    prune::run(&harness.pool, Retention::default())
        .await
        .expect("pruning");

    for id in &ids {
        assert!(
            exists(&harness, *id).await,
            "an account with fewer than twenty messages keeps all of them"
        );
    }

    // And the twenty-first oldest is the one that goes: with twenty-five rows, the five
    // oldest are outside the window and past the age bound.
    // Twenty newer ones, so the five above fall outside the kept window.
    for index in 0..20 {
        notification(&harness, account, "delivered", 800 + index).await;
    }
    prune::run(&harness.pool, Retention::default())
        .await
        .expect("pruning");

    let mut gone = 0;
    for id in &ids {
        if !exists(&harness, *id).await {
            gone += 1;
        }
    }
    assert_eq!(gone, 5, "the five oldest are now outside the newest twenty");
}

#[tokio::test]
async fn spent_tokens_and_closed_rate_limit_windows_are_removed() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    let account = harness
        .account_without_role(&Harness::email("prune-token"), "a-participant-passphrase")
        .await;

    let run = Uuid::new_v4().simple().to_string();
    let insert = |hash: String, used: bool, expired_days: i64| {
        let pool = harness.pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO verification_token
                     (token_hash, account_id, purpose, email, expires_at, used_at)
                 VALUES ($1, $2, 'verify_email', 'someone@example.org',
                         now() - make_interval(days => $3), $4)",
            )
            .bind(&hash)
            .bind(account)
            .bind(expired_days as i32)
            .bind(used.then(|| Utc::now() - Duration::days(1)))
            .execute(&pool)
            .await
            .expect("inserting a token");
        }
    };

    let spent = format!("spent-{run}");
    let long_expired = format!("expired-long-ago-{run}");
    let still_valid = format!("still-valid-{run}");
    // Expired yesterday: inside the seven-day grace, so the person may still click it.
    let expired_yesterday = format!("expired-yesterday-{run}");
    insert(spent.clone(), true, 1).await;
    insert(long_expired.clone(), false, 30).await;
    insert(still_valid.clone(), false, -1).await;
    insert(expired_yesterday.clone(), false, 1).await;

    let closed_key = format!("closed-long-ago-{run}");
    let live_key = format!("live-now-{run}");
    sqlx::query(
        "INSERT INTO login_rate_limit (key_hash, window_started_at)
         VALUES ($1, now() - interval '2 hours'), ($2, now())",
    )
    .bind(&closed_key)
    .bind(&live_key)
    .execute(&harness.pool)
    .await
    .expect("inserting rate limits");

    let report = prune::run(&harness.pool, Retention::default())
        .await
        .expect("pruning");

    let survived = |hash: &str| {
        let hash = hash.to_string();
        let pool = harness.pool.clone();
        async move {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM verification_token WHERE token_hash = $1)",
            )
            .bind(hash)
            .fetch_one(&pool)
            .await
            .expect("asking whether the token survives")
        }
    };
    assert!(!survived(&spent).await, "a spent token is gone: {report}");
    assert!(
        !survived(&long_expired).await,
        "an expired one is gone: {report}"
    );
    assert!(survived(&still_valid).await, "a valid token is kept");
    assert!(
        survived(&expired_yesterday).await,
        "inside the grace window, so the link still works"
    );

    let live: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM login_rate_limit WHERE key_hash = $1)")
            .bind(&live_key)
            .fetch_one(&harness.pool)
            .await
            .expect("asking whether the live window survives");
    let closed: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM login_rate_limit WHERE key_hash = $1)")
            .bind(&closed_key)
            .fetch_one(&harness.pool)
            .await
            .expect("asking whether the closed window survives");
    assert!(live, "a live window is kept");
    assert!(!closed, "a closed one is gone: {report}");
    // The report's totals are **global** — the prune is, by definition — and the database is
    // shared with every other suite, so the numbers are at least this test's four and two. An
    // exact assertion here once passed for weeks and then failed because another suite had left
    // fifteen tokens behind; the rows above are what this test owns, and they are asserted
    // exactly.
    assert!(
        report.verification_tokens >= 2,
        "this test's two spent tokens are counted: {report}"
    );
    assert!(
        report.rate_limits >= 1,
        "this test's closed window is counted: {report}"
    );
}

/// The outbox is trimmed only below a consumer's acknowledged floor — with nothing acked,
/// nothing is safe, and a prune that deleted anyway would discard events no relay has
/// delivered.
#[tokio::test]
async fn outbox_events_are_trimmed_only_below_an_acknowledged_cursor() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_outbox_fixtures(&harness).await;

    // Three published events from eight days ago, and a recent one so the "newest" bound
    // leaves the old three eligible on age.
    let mut seqs = Vec::new();
    for index in 0..3 {
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO ops.outbox_event (id, type, subject, partition, payload, created_at, published_at)
             VALUES ($1, 'core.test.prune.v1', $2, 0, '{}'::jsonb,
                     now() - interval '8 days', now() - interval '8 days')
             RETURNING seq",
        )
        .bind(Uuid::new_v4())
        .bind(format!("prune:{index}"))
        .fetch_one(&harness.pool)
        .await
        .expect("inserting an event");
        seqs.push(seq);
    }
    // A recent one, so `max(seq)` is above everything the trim could delete.
    sqlx::query(
        "INSERT INTO ops.outbox_event (id, type, subject, partition, payload)
         VALUES ($1, 'core.test.prune.v1', 'prune:recent', 0, '{}'::jsonb)",
    )
    .bind(Uuid::new_v4())
    .execute(&harness.pool)
    .await
    .expect("inserting the recent event");

    // The library keeps the newest events whatever their age, so a four-row test lowers that
    // bound; production keeps a thousand, and the age rule is what does the work there.
    let retention = Retention {
        outbox_keep_recent: 0,
        ..Retention::default()
    };

    // No consumer has acked: the floor is zero and nothing may be trimmed.
    let report = prune::run(&harness.pool, retention).await.expect("pruning");
    assert_eq!(
        report.outbox_events, 0,
        "nothing is trimmed while no consumer has acknowledged a position"
    );

    // A consumer acks the third event, meaning it has processed it: the two below its
    // position are history, and the acknowledged one itself is kept because the floor is
    // "below this seq".
    myota_ops::Store::new(harness.pool.clone())
        .ack_events("test-consumer", "/core", seqs[2])
        .await
        .expect("acking");

    let report = prune::run(&harness.pool, retention).await.expect("pruning");
    assert_eq!(report.outbox_events, 2, "{report}");

    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.outbox_event WHERE type = 'core.test.prune.v1'",
    )
    .fetch_one(&harness.pool)
    .await
    .expect("counting");
    assert_eq!(
        left, 2,
        "the acknowledged event is at the floor, not below it, and the recent one is above \
         the newest bound — the two deleted are the ones strictly below both"
    );
}

/// An unpublished event is never trimmed, whatever its age: the relay has not delivered it.
#[tokio::test]
async fn an_unpublished_event_is_never_trimmed() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    clear_outbox_fixtures(&harness).await;

    let old_unpublished: i64 = sqlx::query_scalar(
        "INSERT INTO ops.outbox_event (id, type, subject, partition, payload, created_at)
         VALUES ($1, 'core.test.unpublished.v1', 'prune:unpublished', 0, '{}'::jsonb,
                 now() - interval '30 days')
         RETURNING seq",
    )
    .bind(Uuid::new_v4())
    .fetch_one(&harness.pool)
    .await
    .expect("inserting an unpublished event");

    myota_ops::Store::new(harness.pool.clone())
        .ack_events("test-consumer", "/core", old_unpublished + 1)
        .await
        .expect("acking past it");

    let report = prune::run(
        &harness.pool,
        Retention {
            outbox_keep_recent: 0,
            ..Retention::default()
        },
    )
    .await
    .expect("pruning");

    let survives: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM ops.outbox_event WHERE seq = $1)")
            .bind(old_unpublished)
            .fetch_one(&harness.pool)
            .await
            .expect("asking whether it survives");
    assert!(
        survives,
        "an event the relay has not published is not history: {report}"
    );
}

/// A prune that finds nothing to do is not an error, and reports zero.
#[tokio::test]
async fn a_second_pass_deletes_nothing() {
    let _serial = serialise().await;
    let Some(harness) = Harness::new().await else {
        return;
    };
    let account = harness
        .account_without_role(&Harness::email("prune-twice"), "a-participant-passphrase")
        .await;
    for index in 0..25 {
        notification(&harness, account, "delivered", 200 + index).await;
    }

    let first = prune::run(&harness.pool, Retention::default())
        .await
        .expect("pruning");
    let second = prune::run(&harness.pool, Retention::default())
        .await
        .expect("pruning again");

    assert!(first.deleted_anything(), "{first}");
    assert!(!second.deleted_anything(), "the second pass: {second}");
}
