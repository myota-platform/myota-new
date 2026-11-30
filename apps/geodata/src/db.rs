//! ## Prepared statements and the pooler
//!
//! pgBouncer in transaction mode hands one server connection to different clients between
//! transactions, and sqlx prepares every statement under a name. The chart sets
//! `MAX_PREPARED_STATEMENTS` on the pooler so those names are tracked per client
//! connection; `tools/check_deploy.py` fails the build if it is missing. The full story is
//! in `core`'s `db.rs`, where the collision first cost a deploy — the arrangement is the
//! same here, and this file deliberately does not restate the reasoning twice.

use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;

/// How long a replica waits for a connection before reporting unhealthy.
///
/// Short, because the pooler either has capacity or does not: a request waiting
/// thirty seconds for a connection has already failed the caller's patience, and a
/// fast failure lets the replica shed load instead of queueing it.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// Connections held per replica.
///
/// The connection budget in AGENTS.md rule 17 is `POOL_CLIENT_CONN=500` across all
/// replicas and poolers; four replicas at ten connections is a fraction of it, and
/// the pooler is what makes the number safe to be generous with.
const MAX_CONNECTIONS: u32 = 10;

/// Builds the pool.
///
/// # Errors
///
/// Returns the connection error when the database cannot be reached at startup. A
/// replica that cannot reach its database must not start: it would pass its
/// liveness probe and fail every request.
pub async fn connect(database_url: &str) -> Result<PgPool, sqlx::Error> {
    let options: PgConnectOptions = database_url
        .parse::<PgConnectOptions>()?
        // The application name shows up in `pg_stat_activity`, which is how an
        // operator tells a pooler session from a migration's.
        .application_name("myota-geodata");

    PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .connect_with(options)
        .await
}

/// Checks that the database answers, for `/readyz`.
///
/// A single `SELECT 1` rather than a version check: the migration Job owns the
/// schema, and a replica that refuses to serve because the schema moved under it
/// is the behaviour `ops::migrate::verify_schema` provides where it belongs.
pub async fn ping(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(pool)
        .await
        .map(|_| ())
}
