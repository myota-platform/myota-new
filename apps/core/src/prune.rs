//! Retention: the tables that would otherwise grow for as long as the system runs.
//!
//! Every table here is append-only by design — a notification is a fact, a token that was
//! spent is a fact — and none of them is read after a while. Without a prune the two things
//! that grow without bound are the ones every request touches: `notification` (one `jsonb`
//! payload per message) and `ops.outbox_event` (one envelope per event, and the relay is the
//! only reader).
//!
//! Three rules shape the SQL below.
//!
//! **Batches, not one statement.** A prune that deletes a million rows in one transaction
//! holds locks on a table the API is writing to and makes the next sign-in wait for it. Each
//! pass deletes at most `batch` rows and the loop repeats; a pass that has work to do is
//! visible in the log, so a prune that is falling behind is visible rather than silent.
//!
//! **The newest rows of an account survive.** "Ninety days" alone would erase the message a
//! participant received yesterday on a quiet account that has five messages a year, because
//! *old* is not the same as *done with*. The last [`Retention::notification_keep_rows`] are
//! kept whatever their age, so the console can always show the recent history of any account.
//!
//! **Only what is finished is deleted.** `queued` and `sending` rows are work in progress;
//! deleting one is losing a message that was never sent. `dead` rows are the ones an operator
//! reads to understand a delivery failure, so they outlive the rest by a factor of two.
//!
//! The outbox is trimmed through `myota_ops`, not here: the library already implements the
//! rule that makes it safe — published only, and never past a live consumer's acknowledged
//! floor. Writing that predicate a second time is how the two copies disagree.

use sqlx::PgPool;

/// How much is kept, and how hard the prune works in one run.
///
/// Every field has a default that is right for this system; the environment variables exist
/// so an operator can tighten retention in an environment with a small disk rather than
/// editing a constant and redeploying.
#[derive(Debug, Clone, Copy)]
pub struct Retention {
    /// Delete a `delivered` or `suppressed` notification older than this.
    pub notification_days: i64,
    /// Keep this many of an account's most recent notifications regardless of age.
    pub notification_keep_rows: i64,
    /// Delete a `dead` notification older than this. Twice the above, by default: a failed
    /// delivery is what somebody eventually asks about.
    pub dead_days: i64,
    /// Delete a verification token that was used, or expired this long ago.
    pub token_grace_days: i64,
    /// Delete a rate-limit counter whose window opened longer ago than this. Generous
    /// relative to the fifteen-minute window, because the window length lives in the API's
    /// configuration and a counter deleted while live would hand out a fresh allowance.
    pub rate_limit_closed_seconds: i64,
    /// Delete a published outbox event older than this.
    pub outbox_days: i64,
    /// Keep this many of the newest events whatever their age, so a consumer that starts
    /// today has history to read even when the retention window is short.
    pub outbox_keep_recent: i64,
    /// Delete at most this many rows per statement.
    pub batch: i64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            notification_days: 90,
            notification_keep_rows: 20,
            dead_days: 180,
            token_grace_days: 7,
            rate_limit_closed_seconds: 60 * 60,
            outbox_days: 7,
            outbox_keep_recent: 1000,
            batch: 1000,
        }
    }
}

/// What one run deleted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Notification rows, with their delivery attempts by cascade.
    pub notifications: u64,
    /// Spent or long-expired verification tokens.
    pub verification_tokens: u64,
    /// Closed rate-limit windows.
    pub rate_limits: u64,
    /// Published outbox events past the ack floor.
    pub outbox_events: u64,
}

impl Report {
    /// Whether this run deleted anything.
    #[must_use]
    pub fn deleted_anything(&self) -> bool {
        self.notifications + self.verification_tokens + self.rate_limits + self.outbox_events > 0
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "notifications={} tokens={} rate-limits={} events={}",
            self.notifications, self.verification_tokens, self.rate_limits, self.outbox_events
        )
    }
}

/// How many statements one table's prune may run before it stops and reports.
///
/// A cap, not a policy: a prune that has to run for hours is telling an operator that
/// retention is too long or the batch too small, and stopping with a count says so. Without
/// one, a mistake in a predicate that deletes nothing would loop until the CronJob's deadline.
const MAX_BATCHES_PER_TABLE: u64 = 100;

/// Why a prune could not finish.
#[derive(Debug, thiserror::Error)]
pub enum PruneError {
    /// A delete failed.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    /// The outbox trim failed, which is the library's own error type because the rule lives
    /// there.
    #[error(transparent)]
    Ops(#[from] myota_ops::OpsError),
}

/// Runs one prune pass. Returns what it deleted.
pub async fn run(pool: &PgPool, retention: Retention) -> Result<Report, PruneError> {
    let notifications = delete_in_batches(
        pool,
        "DELETE FROM notification
          WHERE id IN (
              SELECT id FROM (
                  SELECT id,
                         status,
                         created_at,
                         row_number() OVER (
                             PARTITION BY account_id ORDER BY created_at DESC, id DESC
                         ) AS recency
                    FROM notification
                   WHERE status IN ('delivered', 'suppressed', 'dead')
              ) ranked
               WHERE CASE
                         WHEN status = 'dead'
                             THEN created_at < now() - make_interval(days => $2::int)
                         ELSE created_at < now() - make_interval(days => $3::int)
                              AND recency > $4
                     END
               LIMIT $1
          )",
        retention.batch,
        &[
            Bind::Int(retention.dead_days),
            Bind::Int(retention.notification_days),
            Bind::Int(retention.notification_keep_rows),
        ],
    )
    .await?;

    let verification_tokens = delete_in_batches(
        pool,
        "DELETE FROM verification_token
          WHERE token_hash IN (
              SELECT token_hash
                FROM verification_token
               WHERE used_at IS NOT NULL
                  OR expires_at < now() - make_interval(days => $2::int)
               LIMIT $1
          )",
        retention.batch,
        &[Bind::Int(retention.token_grace_days)],
    )
    .await?;

    let rate_limits = delete_in_batches(
        pool,
        "DELETE FROM login_rate_limit
          WHERE key_hash IN (
              SELECT key_hash
                FROM login_rate_limit
               WHERE window_started_at < now() - make_interval(secs => $2::int)
               LIMIT $1
          )",
        retention.batch,
        &[Bind::Int(retention.rate_limit_closed_seconds)],
    )
    .await?;

    // Through the library, so the "published and below the ack floor" rule exists once.
    let store = myota_ops::Store::new(pool.clone());
    let outbox_events = store
        .trim(
            chrono::Duration::days(retention.outbox_days),
            retention.outbox_keep_recent,
        )
        .await?;

    if notifications + verification_tokens + rate_limits + outbox_events
        >= MAX_BATCHES_PER_TABLE * retention.batch as u64
    {
        tracing::warn!(
            "a prune pass hit the batch cap; retention is behind or a bound is too generous"
        );
    }

    Ok(Report {
        notifications,
        verification_tokens,
        rate_limits,
        outbox_events,
    })
}

/// A bound parameter, typed so the helper does not have to guess.
///
/// The statements above take only integers besides the batch, and `sqlx` cannot bind a
/// heterogeneous list without a type that says which. A small enum is cheaper than three
/// near-identical helpers.
enum Bind {
    Int(i64),
}

/// Runs `sql` until it deletes nothing, returning the total.
///
/// `$1` in every statement is the batch size; the remaining placeholders are `binds`, in
/// order. The result is the number deleted by this run, which is what the caller reports —
/// a prune nobody can see is a prune nobody can trust to have happened.
async fn delete_in_batches(
    pool: &PgPool,
    sql: &str,
    batch: i64,
    binds: &[Bind],
) -> Result<u64, sqlx::Error> {
    let mut total = 0u64;
    for _ in 0..MAX_BATCHES_PER_TABLE {
        let mut query = sqlx::query(sql).bind(batch);
        for bind in binds {
            match bind {
                Bind::Int(value) => query = query.bind(*value),
            }
        }
        let deleted = query.execute(pool).await?.rows_affected();
        total += deleted;
        if deleted < batch as u64 {
            break;
        }
    }
    Ok(total)
}
