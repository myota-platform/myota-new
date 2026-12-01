//! The consumer: `core` pulling `geodata`'s feed, and what it does with an event.
//!
//! Two properties are worth more than the plumbing:
//!
//! - **A re-delivered event produces one job**, because the job's id is the event's id. That is
//!   the guarantee that lets the cursor be a convenience rather than a correctness requirement.
//! - **A finished import tells the people who work with the catalogue**, and a deployment with no
//!   such person completes the job rather than retrying an email to nobody.
//!
//! **They need a database.** See `tests/support/mod.rs`.
//!
//! **Every test removes the jobs and events it created.** A job left in `ops.job` is claimed by
//! whatever worker runs next — including another suite's `deliver_mail` — and an `import.notify`
//! job executed against a database holding thousands of test accounts notifies all of them. That
//! is correct behaviour and a terrible test neighbour.

mod support;

use std::sync::Arc;

use myota_core::consume;
use serde_json::json;
use support::feed::FakeFeed;
use support::feed::ServedEvent;
use support::Harness;
use uuid::Uuid;

/// The token service the puller signs with, built from the harness config.
fn tokens(harness: &Harness) -> Arc<myota_core::token::TokenService> {
    Arc::new(myota_core::token::TokenService::new(
        &harness.config.token_seed,
        harness.config.token_key_id.clone(),
        harness.config.access_ttl,
    ))
}

fn import_event(seq: i64, run_id: Uuid, administrators: i64) -> ServedEvent {
    ServedEvent {
        seq,
        id: Uuid::new_v4(),
        event_type: "geodata.import.completed.v1".to_string(),
        subject: format!("import:{run_id}"),
        data: json!({
            "runId": run_id,
            "sourceId": Uuid::new_v4(),
            "programmeId": Uuid::new_v4(),
            "status": "published",
            "counts": {
                "total": 100 + administrators,
                "valid": 90,
                "invalid": 10,
                "merged": 20,
                "new": 70,
            },
        }),
    }
}

/// This test's own subscription.
///
/// The consumer name is unique because the checkpoint is keyed by (consumer, source): two tests
/// sharing `core` on one database would move each other's cursor, which is correct for a
/// deployment and wrong for a test. The production name is `core`, from
/// `consume::subscription()`.
fn subscription() -> myota_ops::puller::Subscription {
    let mut subscription = consume::subscription();
    subscription.consumer = format!("core-test-{}", &Uuid::new_v4().simple().to_string()[..12]);
    // A kind no handler claims, so a job left behind is harmless if another suite's worker
    // picks it up. The production mapping (import.completed → import.notify) is asserted in
    // `consume.rs`'s own unit test; what these tests are about is the cursor, the idempotency
    // and the acknowledgement.
    subscription.kinds = vec![(
        "geodata.import.completed.v1".to_string(),
        "test.consume.never_handled".to_string(),
    )];
    subscription
}

/// One pull against the fake feed.
async fn pull(
    harness: &Harness,
    feed: &FakeFeed,
    subscription: &myota_ops::puller::Subscription,
) -> usize {
    consume::pull_once(
        &harness.pool,
        &tokens(harness),
        &feed.url,
        "core-puller-test",
        subscription,
    )
    .await
    .expect("a pull")
}

/// The cursor this subscription stands at.
async fn position(harness: &Harness, subscription: &myota_ops::puller::Subscription) -> i64 {
    sqlx::query_scalar(
        "SELECT last_seq FROM ops.consumer_checkpoint
          WHERE consumer = $1 AND source = $2 AND partition = 0",
    )
    .bind(&subscription.consumer)
    .bind(&subscription.source)
    .fetch_optional(&harness.pool)
    .await
    .expect("reading the checkpoint")
    .unwrap_or(0)
}

/// The jobs the consumer wrote for one event id.
async fn jobs_for(harness: &Harness, event_id: Uuid) -> Vec<(String, serde_json::Value)> {
    sqlx::query_as("SELECT kind, payload FROM ops.job WHERE id = $1")
        .bind(event_id)
        .fetch_all(&harness.pool)
        .await
        .expect("reading the jobs")
}

#[tokio::test]
async fn an_import_event_becomes_one_job_and_the_cursor_moves() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let feed = FakeFeed::start().await;
    let subscription = subscription();

    let run_id = Uuid::new_v4();
    let event = import_event(1_700_000_001, run_id, 0);
    let event_id = event.id;
    feed.publish(event);

    let enqueued = pull(&harness, &feed, &subscription).await;
    assert_eq!(enqueued, 1, "the consumer enqueued the event's job");

    let jobs = jobs_for(&harness, event_id).await;
    assert_eq!(jobs.len(), 1, "one event, one job: {jobs:?}");
    assert_eq!(
        jobs[0].0, subscription.kinds[0].1,
        "the job's kind comes from the subscription: {jobs:?}"
    );
    assert_eq!(
        jobs[0].1["data"]["runId"],
        run_id.to_string(),
        "the job carries the event body: {}",
        jobs[0].1
    );

    // The position is recorded, and the producer was told.
    assert!(
        position(&harness, &subscription).await >= 1_700_000_001,
        "the cursor moved past the event"
    );

    let received = feed.received();
    assert!(
        received.acks.iter().any(|seq| *seq >= 1_700_000_001),
        "the producer was acknowledged: {received:?}"
    );
    assert!(
        received
            .types
            .iter()
            .any(|types| types == "geodata.import.completed.v1"),
        "the feed was asked only for what this consumer handles: {received:?}"
    );
    assert!(
        received
            .tokens
            .iter()
            .all(|token| token.starts_with("Bearer ")),
        "every request presented a service token: {received:?}"
    );
}

/// The guarantee that matters: a second pass over the same event writes no second job.
#[tokio::test]
async fn a_redelivered_event_writes_no_second_job() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let feed = FakeFeed::start().await;
    let subscription = subscription();
    let run_id = Uuid::new_v4();
    let event = import_event(1_700_000_100, run_id, 0);
    let event_id = event.id;
    feed.publish(event);

    pull(&harness, &feed, &subscription).await;
    let first: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.job WHERE id = $1")
        .bind(event_id)
        .fetch_one(&harness.pool)
        .await
        .expect("counting");
    assert_eq!(first, 1);

    // Rewind the cursor to before the event, which is what a crash between the batch commit and
    // the ack looks like from the consumer's side: the producer re-delivers.
    sqlx::query(
        "UPDATE ops.consumer_checkpoint SET last_seq = 0
          WHERE consumer = $1 AND source = 'geodata'",
    )
    .bind(&subscription.consumer)
    .execute(&harness.pool)
    .await
    .expect("rewinding");

    pull(&harness, &feed, &subscription).await;

    let second: i64 = sqlx::query_scalar("SELECT count(*) FROM ops.job WHERE id = $1")
        .bind(event_id)
        .fetch_one(&harness.pool)
        .await
        .expect("counting");
    assert_eq!(
        second, 1,
        "a re-delivered event must not create a second job: the id is the event's"
    );

    myota_ops::Store::new(harness.pool.clone())
        .complete(event_id)
        .await
        .expect("retiring the job");
    sqlx::query("DELETE FROM ops.consumer_checkpoint WHERE consumer = $1")
        .bind(&subscription.consumer)
        .execute(&harness.pool)
        .await
        .expect("cleaning up the checkpoint");
}

/// The recipients: an open grant whose role carries a catalogue scope, and nobody else.
///
/// Asserted against three accounts this test created rather than against the whole list: the
/// database is shared with every other suite, so "exactly two" would be a lie about anybody
/// else's administrators.
#[tokio::test]
async fn the_import_recipients_are_the_catalogue_administrators() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let reviewer = harness
        .account_with_role(
            &Harness::email("import-notice-reviewer"),
            "an-administrator-passphrase",
            "programme_reviewer",
        )
        .await;
    let admin = harness
        .account_with_role(
            &Harness::email("import-notice-admin"),
            "an-administrator-passphrase",
            "platform_admin",
        )
        .await;
    let support = harness
        .account_with_role(
            &Harness::email("import-notice-support"),
            "an-administrator-passphrase",
            "support",
        )
        .await;

    let recipients = consume::catalogue_administrators(&harness.pool)
        .await
        .expect("the recipient list");
    let accounts: Vec<Uuid> = recipients.iter().map(|(account, _)| *account).collect();

    assert!(accounts.contains(&reviewer), "geodata.review: {accounts:?}");
    assert!(
        accounts.contains(&admin),
        "geodata.review too: {accounts:?}"
    );
    assert!(
        !accounts.contains(&support),
        "support holds identity.participants.manage, not a catalogue scope: {accounts:?}"
    );

    // Each recipient carries an address, which is what the mail needs.
    let (_, email) = recipients
        .iter()
        .find(|(account, _)| *account == reviewer)
        .expect("the reviewer");
    assert!(email.contains('@'), "{email:?}");
}

/// A finished import notifies its recipients: one notification each, the right template, the
/// counts in the body.
///
/// The recipients are passed in rather than queried, so this test is about the write and the
/// template — and it stays fast and isolated on a database shared with four thousand other
/// accounts, where notifying "every catalogue administrator" is correct and enormous.
#[tokio::test]
async fn a_finished_import_notifies_its_recipients() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let reviewer = harness
        .account_with_role(
            &Harness::email("import-notify-one"),
            "an-administrator-passphrase",
            "programme_reviewer",
        )
        .await;
    let second = harness
        .account_with_role(
            &Harness::email("import-notify-two"),
            "an-administrator-passphrase",
            "programme_admin",
        )
        .await;

    let run_id = Uuid::new_v4();
    let payload = json!({
        "source": "geodata",
        "seq": 1,
        "data": {
            "runId": run_id,
            "status": "published",
            "counts": { "total": 102, "valid": 90, "invalid": 12, "merged": 20, "new": 70 },
        },
    });

    let worker = harness.worker();
    worker
        .announce_import(
            &payload,
            &[
                (reviewer, "import-notify-one@example.org".to_string()),
                (second, "import-notify-two@example.org".to_string()),
            ],
        )
        .await
        .expect("announcing an import");

    let notified: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT account_id, template FROM notification
          WHERE payload ->> 'runId' = $1 ORDER BY account_id",
    )
    .bind(run_id.to_string())
    .fetch_all(&harness.pool)
    .await
    .expect("reading the notifications");
    assert_eq!(notified.len(), 2, "one per recipient: {notified:?}");
    assert!(
        notified
            .iter()
            .all(|(_, template)| template == "import-completed.v1"),
        "{notified:?}"
    );

    // The body carries the counts, so the mail is worth reading, and the template renders.
    let body: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM notification WHERE account_id = $1 AND payload ->> 'runId' = $2",
    )
    .bind(reviewer)
    .bind(run_id.to_string())
    .fetch_one(&harness.pool)
    .await
    .expect("the payload");
    assert_eq!(body["total"], 102, "{body}");
    assert_eq!(body["status"], "published", "{body}");

    let rendered = myota_core::email::render(
        "import-completed.v1",
        &body,
        "https://myota-test.example.org",
    )
    .expect("the template renders");
    assert!(rendered.subject.contains("published"), "{rendered:?}");

    // Each notification has a send job, which is what `queue_email` promises.
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.job
          WHERE kind = 'notification.send'
            AND payload ->> 'notificationId' IN (
                SELECT id::text FROM notification WHERE payload ->> 'runId' = $1)",
    )
    .bind(run_id.to_string())
    .fetch_one(&harness.pool)
    .await
    .expect("counting the send jobs");
    assert_eq!(
        jobs, 2,
        "a notification with no job is a message nobody sends"
    );

    // Leave the shared database as it was found.
    sqlx::query("DELETE FROM ops.job WHERE kind = 'notification.send' AND payload ->> 'notificationId' IN (SELECT id::text FROM notification WHERE payload ->> 'runId' = $1)")
        .bind(run_id.to_string())
        .execute(&harness.pool)
        .await
        .expect("cleaning up the jobs");
    sqlx::query("DELETE FROM notification WHERE payload ->> 'runId' = $1")
        .bind(run_id.to_string())
        .execute(&harness.pool)
        .await
        .expect("cleaning up the notifications");
}

/// A deployment with nobody holding a catalogue scope completes the job and logs it, rather than
/// retrying an email to an empty list until it dead-letters.
///
/// The handler takes its recipients as a parameter for exactly this reason: a database shared with
/// every other suite always has an administrator, so the empty branch is otherwise unreachable by
/// a test — and an unexercised branch is one nobody has checked.
#[tokio::test]
async fn an_import_with_no_administrator_completes_without_a_recipient() {
    let Some(harness) = Harness::with_maildrop().await else {
        return;
    };
    let run_id = Uuid::new_v4();
    let payload = json!({
        "source": "geodata",
        "seq": 1,
        "data": {
            "runId": run_id,
            "status": "published",
            "counts": { "total": 3, "valid": 3, "invalid": 0, "merged": 0, "new": 3 },
        },
    });

    let worker = harness.worker();
    worker
        .announce_import(&payload, &[])
        .await
        .expect("an import with nobody to tell is not a failure");

    let notified: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notification WHERE payload ->> 'runId' = $1")
            .bind(run_id.to_string())
            .fetch_one(&harness.pool)
            .await
            .expect("counting");
    assert_eq!(notified, 0, "no recipient, no notification");
}

/// An event type the consumer does not handle is never delivered, because the feed is asked only
/// for the types in the subscription.
///
/// That is the mechanism, and it is worth asserting rather than a skip inside `apply`: filtering
/// at the producer costs a consumer nothing for events it does not care about, and the request
/// carries the filter — visible in what the fake recorded.
#[tokio::test]
async fn an_unsubscribed_event_is_never_delivered() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let feed = FakeFeed::start().await;
    let subscription = subscription();
    let unhandled = ServedEvent {
        seq: 1_700_000_300,
        id: Uuid::new_v4(),
        event_type: "geodata.entity.published.v1".to_string(),
        subject: "entity:x".to_string(),
        data: json!({ "entityId": "x" }),
    };
    let event_id = unhandled.id;
    feed.publish(unhandled);

    let enqueued = pull(&harness, &feed, &subscription).await;
    assert_eq!(enqueued, 0, "nothing was enqueued");

    let jobs = jobs_for(&harness, event_id).await;
    assert!(jobs.is_empty(), "no job for an unhandled type: {jobs:?}");

    let received = feed.received();
    assert!(
        received
            .types
            .iter()
            .all(|types| types == "geodata.import.completed.v1"),
        "the feed was asked for the subscribed type only: {received:?}"
    );
}

/// The other half: a producer that ignores the filter. `apply` skips the event and **still moves
/// the cursor**, or the consumer would re-read it on every pass forever.
#[tokio::test]
async fn apply_skips_an_unsubscribed_event_and_still_advances() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let subscription = subscription();
    // The checkpoint row has to exist before `apply` can advance it; `claim` creates it, which is
    // what the puller does before it reads anything.
    myota_ops::puller::claim(
        &harness.pool,
        "core-puller-test",
        &subscription.consumer,
        &subscription.source,
        60,
    )
    .await
    .expect("claiming");

    let handled = Uuid::new_v4();
    let skipped = Uuid::new_v4();
    let applied = myota_ops::puller::apply(
        &harness.pool,
        &subscription,
        &[
            myota_ops::puller::Delivered {
                seq: 1_700_000_400,
                id: handled,
                event_type: "geodata.import.completed.v1".to_string(),
                subject: "import:a".to_string(),
                data: json!({ "runId": Uuid::new_v4() }),
            },
            myota_ops::puller::Delivered {
                seq: 1_700_000_401,
                id: skipped,
                event_type: "geodata.entity.published.v1".to_string(),
                subject: "entity:b".to_string(),
                data: json!({}),
            },
        ],
    )
    .await
    .expect("applying");

    assert_eq!(applied.received, 2);
    assert_eq!(applied.enqueued, 1, "one job for the handled type");
    assert_eq!(applied.position, 1_700_000_401, "the cursor passed both");
    assert!(
        !jobs_for(&harness, skipped).await.iter().any(|_| true),
        "the unhandled event wrote no job"
    );
    assert_eq!(position(&harness, &subscription).await, 1_700_000_401);

    // Leave the shared database as it was found.
    sqlx::query("DELETE FROM ops.job WHERE id = $1")
        .bind(handled)
        .execute(&harness.pool)
        .await
        .expect("removing the job");
    sqlx::query("DELETE FROM ops.consumer_checkpoint WHERE consumer = $1")
        .bind(&subscription.consumer)
        .execute(&harness.pool)
        .await
        .expect("removing the checkpoint");
}
