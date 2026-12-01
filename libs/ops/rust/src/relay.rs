//! The relay: publishes outbox events, one partition at a time, under a lease.
//!
//! ## Why a relay at all, when there is no broker
//!
//! ADR-0004 removed the broker: the outbox row *is* the log, and consumers pull it over
//! HTTP. So "publishing" is not a network operation — it is setting `published_at`,
//! which makes an event visible on the feed.
//!
//! That sounds like a column, but it fixes a real ordering problem. A `bigserial` is
//! allocated at INSERT time, not at COMMIT time, so two concurrent transactions can
//! commit out of sequence order: A takes seq 1, B takes seq 2, and B commits first. A
//! consumer reading the feed at that moment sees seq 2 and not seq 1; if it advanced its
//! cursor, seq 1 would be lost silently.
//!
//! The relay publishes in ascending seq order under a lease, so a feed reader that stops
//! at the first gap is correct: a gap below the high-water mark is a trimmed row (already
//! acked), and a gap above it is simply not published yet.
//!
//! ## The long transaction, closed
//!
//! If A holds seq 1 uncommitted while B commits seq 2, the naive relay sees only seq 2 and
//! publishes it — and when A commits, seq 1 is below the mark and never published. The pick
//! now requires `ops.transaction_settled(xmin, pg_current_snapshot())`: a row is published
//! only once its inserting transaction is older than the oldest transaction still in progress,
//! so no still-running transaction can slip a lower seq in behind the high-water mark
//! (migration 002; the epoch arithmetic lives there with its reasoning).
//!
//! The cost is a delay, not a correctness trade: while one long transaction is open, a
//! partition publishes nothing rather than publishing past it. That is the right direction —
//! a pause is recoverable, a skipped event is not.
//!
//! ## Concurrency
//!
//! A partition lease gives one relay per partition, so ordering holds when several
//! replicas run. The `published_at IS NULL` predicate in the update is a second,
//! independent guard: even if two relays raced on one partition, a row is published once.

use chrono::{DateTime, Utc};
use sqlx::Row;

use crate::{store::Store, Enqueued, Result, PARTITIONS};

/// A claimed partition and how long the claim is good for.
#[derive(Debug, Clone)]
pub struct PartitionLease {
    pub partition: i16,
    pub owner: String,
    pub expires_at: DateTime<Utc>,
    /// The highest seq already published for this partition.
    pub last_seq: i64,
}

/// The result of one publish pass.
#[derive(Debug, Clone, Default)]
pub struct RelayBatch {
    /// The events made visible by this pass, in seq order.
    pub published: Vec<Enqueued>,
    pub partition: i16,
    /// Whether the partition had more unpublished rows than the batch allowed.
    pub more: bool,
}

impl Store {
    /// Takes the lease on one free partition.
    ///
    /// `None` when every partition is leased to someone else — the normal steady state
    /// with [`PARTITIONS`] replicas running, not an error.
    pub async fn claim_partition(&self) -> Result<Option<PartitionLease>> {
        self.ensure_partition_rows().await?;

        // Ordered by `updated_at` — least recently worked, not lowest number. Ordering by
        // `partition` would make every relay claim partition 0, release it, and claim it again,
        // so the higher partitions would starve.
        //
        // The comment lives **here** and not in the SQL string: a `--` comment inside a Rust
        // string literal that continues across lines swallows every line after it (the `\`
        // joins them onto one SQL line), so the statement arrived at PostgreSQL truncated and
        // failed with "syntax error at end of input". Nothing caught it because the conformance
        // suite drives `relay_drain`, which uses a different query, and no service had ever run
        // `relay_once` in earnest — which is exactly what X21 was filed about.
        let row = sqlx::query(
            "UPDATE ops.outbox_partition \
             SET lease_owner = $1, lease_until = $2, updated_at = now() \
             WHERE partition = ( \
                 SELECT partition FROM ops.outbox_partition \
                 WHERE lease_until IS NULL OR lease_until < now() \
                 ORDER BY updated_at, partition \
                 FOR UPDATE SKIP LOCKED \
                 LIMIT 1) \
             RETURNING partition, lease_owner, lease_until, last_seq",
        )
        .bind(&self.owner)
        .bind(self.lease_deadline())
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|row| PartitionLease {
            // `ops.outbox_partition.partition` is `integer`, not `smallint`: decoding it as
            // `i16` fails at runtime with "not compatible with SQL type INT4", and did — this
            // query had never reached a database before X21 deployed a relay. The cast matches
            // what `publish_partition` and `read_events` already do in the other direction.
            partition: row.get::<i32, _>("partition") as i16,
            owner: row.get::<String, _>("lease_owner"),
            expires_at: row.get::<DateTime<Utc>, _>("lease_until"),
            last_seq: row.get::<i64, _>("last_seq"),
        }))
    }

    async fn ensure_partition_rows(&self) -> Result<()> {
        sqlx::query(
            "INSERT INTO ops.outbox_partition (partition) \
             SELECT generate_series(0, $1 - 1) ON CONFLICT (partition) DO NOTHING",
        )
        .bind(i32::from(PARTITIONS))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Publishes up to `limit` unpublished events for one partition, in seq order, and
    /// advances the partition's high-water mark.
    pub async fn publish_partition(&self, partition: i16, limit: i64) -> Result<RelayBatch> {
        let limit = if limit <= 0 { 100 } else { limit };

        // A CTE rather than a bare UPDATE: `UPDATE … RETURNING` has no ORDER BY, and the
        // picking step needs `FOR UPDATE SKIP LOCKED` so two relays that somehow hold one
        // partition still take disjoint rows. The `published_at IS NULL` predicate is
        // repeated in the update so a row another relay published between the pick and the
        // write is skipped rather than published twice.
        let rows = sqlx::query(
            "WITH picked AS ( \
                 SELECT seq FROM ops.outbox_event \
                 WHERE partition = $1 AND published_at IS NULL \
                 /* X5: never publish past a transaction that could still commit a lower seq. */ \
                 AND ops.transaction_settled(xmin, pg_current_snapshot()) \
                 ORDER BY seq LIMIT $2 \
                 FOR UPDATE SKIP LOCKED \
             ), updated AS ( \
                 UPDATE ops.outbox_event AS e SET published_at = now() \
                 FROM picked \
                 WHERE e.seq = picked.seq AND e.published_at IS NULL \
                 RETURNING e.seq, e.id, e.type, e.subject, e.partition, e.payload, e.created_at \
             ) \
             SELECT seq, id, type, subject, partition, payload, created_at \
             FROM updated ORDER BY seq",
        )
        .bind(i32::from(partition))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        let mut batch = RelayBatch {
            partition,
            ..RelayBatch::default()
        };
        for row in rows {
            batch.published.push(Enqueued {
                seq: row.get("seq"),
                partition: row.get::<i32, _>("partition") as i16,
                event: crate::Event {
                    id: row.get("id"),
                    event_type: row.get("type"),
                    subject: row.get("subject"),
                    payload: row.get("payload"),
                    time: Some(row.get("created_at")),
                },
            });
        }

        let Some(last) = batch.published.last() else {
            return Ok(batch);
        };
        let last_seq = last.seq;

        // GREATEST rather than assignment: a relay that publishes an older row after a
        // newer one must not move the mark back and make a consumer re-read.
        sqlx::query(
            "UPDATE ops.outbox_partition \
             SET last_seq = GREATEST(last_seq, $2), updated_at = now() WHERE partition = $1",
        )
        .bind(i32::from(partition))
        .bind(last_seq)
        .execute(&self.pool)
        .await?;

        let (more,): (bool,) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM ops.outbox_event \
             WHERE partition = $1 AND published_at IS NULL AND seq > $2)",
        )
        .bind(i32::from(partition))
        .bind(last_seq)
        .fetch_one(&self.pool)
        .await?;
        batch.more = more;
        Ok(batch)
    }

    /// Gives up a lease early. Not required — leases expire — but it makes the partition
    /// available to another replica immediately.
    pub async fn release_partition(&self, partition: i16) -> Result<()> {
        sqlx::query(
            "UPDATE ops.outbox_partition \
             SET lease_owner = NULL, lease_until = NULL, updated_at = now() \
             WHERE partition = $1 AND lease_owner = $2",
        )
        .bind(i32::from(partition))
        .bind(&self.owner)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Claims one partition and publishes one batch, returning how many events became
    /// visible (0 when no partition was free).
    pub async fn relay_once(&self, limit: i64) -> Result<usize> {
        let Some(lease) = self.claim_partition().await? else {
            return Ok(0);
        };
        let batch = self.publish_partition(lease.partition, limit).await;
        let _ = self.release_partition(lease.partition).await;
        Ok(batch?.published.len())
    }

    /// Publishes everything currently unpublished, then returns.
    ///
    /// Walks every partition rather than using `claim_partition`, because a single claim
    /// can return a partition with no work while another still has rows — and stopping
    /// there would make the drain silently incomplete.
    pub async fn relay_drain(&self, limit: i64) -> Result<usize> {
        let mut total = 0;
        loop {
            let mut progressed = false;
            for partition in 0..PARTITIONS as i16 {
                let published = self.drain_partition(partition, limit).await?;
                if published > 0 {
                    progressed = true;
                    total += published;
                }
            }
            if !progressed {
                return Ok(total);
            }
        }
    }

    async fn drain_partition(&self, partition: i16, limit: i64) -> Result<usize> {
        self.ensure_partition_rows().await?;

        let claimed = sqlx::query(
            "UPDATE ops.outbox_partition \
             SET lease_owner = $1, lease_until = $2, updated_at = now() \
             WHERE partition = $3 AND (lease_until IS NULL OR lease_until < now()) \
             RETURNING partition",
        )
        .bind(&self.owner)
        .bind(self.lease_deadline())
        .bind(i32::from(partition))
        .fetch_optional(&self.pool)
        .await?;

        if claimed.is_none() {
            return Ok(0);
        }

        let batch = self.publish_partition(partition, limit).await;
        let _ = self.release_partition(partition).await;
        Ok(batch?.published.len())
    }
}
