//! X5: a long-running transaction cannot be overtaken by a later `seq` that commits first.
//!
//! ## The race, and why this test is the acceptance criterion
//!
//! `seq` is a `bigserial`, advanced at INSERT time rather than COMMIT time. So transaction A
//! can take seq 1, stay open while transaction B takes seq 2 and commits, and only then commit
//! itself. A relay reading in that window would publish seq 2 and advance the partition's
//! high-water mark past 1; when A committed, seq 1 would become visible *below* the mark and
//! never be published.
//!
//! Provoking that needs two sessions and a held transaction, which is why the rule lives in
//! `ops.transaction_settled` and this file holds a connection open rather than mocking one. A
//! test that only asserted "the newer row is published" would pass against the unfixed relay.
//!
//! Needs a PostgreSQL in `OPS_TEST_DATABASE_URL`, like the conformance suite; without it each
//! test reports why it did nothing and passes.

use std::str::FromStr;

use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool};
use sqlx::Connection;
use uuid::Uuid;

use myota_ops::{partition_default, Event};

/// Transaction ids are **cluster-wide**, not per-database: a transaction held open in one
/// database is in every other database's snapshot on the same server. So while the race test
/// holds its transaction, the "publishes at once" test in the same binary would legitimately
/// see its event blocked — correct behaviour, useless as a test. These two run one at a time.
static SERVER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn test_database_url() -> Option<String> {
    std::env::var("OPS_TEST_DATABASE_URL")
        .ok()
        .filter(|value| !value.is_empty())
}

async fn fresh_pool() -> PgPool {
    let admin_url = test_database_url().expect("checked by the caller");
    let mut admin = PgConnection::connect(&admin_url)
        .await
        .expect("connecting to the test server");

    let name = format!("ops_settled_{}", &Uuid::new_v4().to_string()[..8]);
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .expect("creating a test database");
    let _ = admin.close().await;

    let options = PgConnectOptions::from_str(&admin_url)
        .expect("parsing the test DSN")
        .database(&name);
    let pool = PgPool::connect_with(options)
        .await
        .expect("connecting to the test database");

    myota_ops::migrate(&pool)
        .await
        .expect("migrating the test database");
    pool
}

/// One subject for every event, so they hash to one partition: this is about ordering within a
/// partition, and a spread across partitions would hide the race.
const SUBJECT: &str = "subject:settled";

fn event(label: &str) -> Event {
    Event::new(
        "test.settled.v1",
        SUBJECT,
        serde_json::json!({ "label": label }),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_transaction_blocks_publication_until_it_commits() {
    if test_database_url().is_none() {
        eprintln!("skipping: OPS_TEST_DATABASE_URL is not set");
        return;
    }

    let _server = SERVER.lock().await;

    let pool = fresh_pool().await;
    let store = myota_ops::Store::new(pool.clone());

    // A writes the *earlier* event and holds the transaction open — a slow import batch.
    let mut slow = pool.acquire().await.expect("a second connection");
    let mut transaction = slow.begin().await.expect("begin");
    let first = myota_ops::enqueue(&mut transaction, &event("first"))
        .await
        .expect("enqueueing in the open transaction");

    // B writes the *later* event and commits immediately.
    let second = {
        let mut connection = pool.acquire().await.expect("a connection");
        myota_ops::enqueue(&mut connection, &event("second"))
            .await
            .expect("enqueueing after the open transaction")
    };
    assert!(
        second.seq > first.seq,
        "the sequence is allocated in insert order: {} then {}",
        first.seq,
        second.seq
    );

    let partition = partition_default(SUBJECT);

    // The relay runs while A is still open. It must publish nothing: publishing B would move
    // the high-water mark past A's seq, and A's event would then never be published.
    let blocked = store
        .publish_partition(partition as i16, 100)
        .await
        .expect("a relay pass while the transaction is open");
    assert!(
        blocked.published.is_empty(),
        "a later seq was published while an older transaction was still open: {:?}",
        blocked
            .published
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<_>>()
    );

    // A commits, and only now does anything become publishable — in seq order, oldest first.
    transaction.commit().await.expect("commit");

    let batch = store
        .publish_partition(partition as i16, 100)
        .await
        .expect("a relay pass after the commit");
    let published: Vec<i64> = batch.published.iter().map(|entry| entry.seq).collect();
    assert_eq!(
        published,
        vec![first.seq, second.seq],
        "both events, in seq order, once the long transaction settled"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_committed_normally_is_published_at_once() {
    // The predicate must not turn every write into a delay: with no long transaction open, a
    // committed event is settled on the next pass, which is the behaviour the feed depends on.
    if test_database_url().is_none() {
        eprintln!("skipping: OPS_TEST_DATABASE_URL is not set");
        return;
    }

    let _server = SERVER.lock().await;

    let pool = fresh_pool().await;
    let store = myota_ops::Store::new(pool.clone());

    let enqueued = {
        let mut connection = pool.acquire().await.expect("a connection");
        myota_ops::enqueue(&mut connection, &event("prompt"))
            .await
            .expect("enqueue")
    };
    let partition = partition_default(SUBJECT);

    let batch = store
        .publish_partition(partition as i16, 100)
        .await
        .expect("a relay pass");
    assert_eq!(
        batch
            .published
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<_>>(),
        vec![enqueued.seq],
        "a normally committed event publishes on the first pass"
    );
}
