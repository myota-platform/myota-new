-- Whether the transaction that inserted an outbox row is certainly settled.
--
-- ## The problem this closes
--
-- `seq` is a `bigserial`, and a sequence is advanced at INSERT time, not at COMMIT time, so
-- two concurrent transactions can commit out of sequence order: A takes seq 1 and stays open,
-- B takes seq 2 and commits. A relay reading at that moment sees only seq 2, publishes it, and
-- advances the partition's high-water mark past 1. When A commits, seq 1 becomes visible below
-- the mark and is never published — a consumer that had advanced its cursor never sees it.
--
-- The relay publishes in ascending seq order, so the only thing it needs in order to be
-- correct is a rule for "no transaction that could still produce a lower seq is open". That is
-- exactly `row.xmin < pg_snapshot_xmin(pg_current_snapshot())`: a row whose inserting
-- transaction is older than the oldest transaction still in progress has certainly committed
-- (a row that is visible at all was committed by *somebody*; the snapshot check adds the
-- guarantee that no still-running transaction can slip a lower seq in behind it).
--
-- ## Why this is a function, and why the arithmetic is this shape
--
-- `xmin` is a 32-bit `xid` that wraps; `pg_snapshot_xmin` returns the 64-bit `xid8`, which does
-- not, so the two cannot be compared directly. The row's id is promoted into the reference's
-- epoch:
--
--     ((ref & ~0xFFFFFFFF) | row_xmin) < ref
--
-- The assumption is that the row's transaction belongs to the same epoch as the reference —
-- true for every transaction this cluster will see. A transaction old enough to belong to an
-- *earlier* epoch is at least 2^32 transactions old, and `VACUUM` freezes rows well before
-- that (`vacuum_freeze_max_age` defaults to 200 million, an order of magnitude below 2^31), at
-- which point `xmin` becomes `FrozenTransactionId`. The frozen branch below catches that case
-- and answers `true` — it is settled by definition, because `VACUUM` may only replace the
-- inserting id once the row is visible to every snapshot.
--
-- A first version of this function chose the epoch by comparing the low halves and subtracting
-- 2^32 when the row's id was numerically *above* the reference's. That inverted the ordering
-- and declared an in-progress transaction settled; `libs/ops/rust/tests/settled.rs` failed with
-- "a later seq was published while an older transaction was still open" — which is what the
-- test exists for.
--
-- ## Cost
--
-- One function call per candidate row inside the relay's `picked` CTE, bounded by the batch
-- limit and served by the `(partition, seq)` index.
--
-- Transaction ids are **cluster-wide**, not per-database: a long transaction open in any
-- database of the same PostgreSQL server appears in every other database's snapshot, so it
-- delays publication in all of them. Each service here has its own PostgreSQL instance
-- (`myota-core-postgres`, `myota-geo-postgres`, …), so the effect does not cross services in
-- deployment; it does cross databases inside the development and test servers, which is why
-- the two tests in `libs/ops/rust/tests/settled.rs` run one at a time.
CREATE OR REPLACE FUNCTION ops.transaction_settled(row_xmin xid, snapshot pg_snapshot)
RETURNS boolean
LANGUAGE sql
STABLE
PARALLEL SAFE
AS $$
    SELECT CASE
        -- Frozen or invalid: `VACUUM` replaced the inserting transaction id, which it can only
        -- do once the row is visible to every snapshot.
        WHEN $1 = '0'::xid OR $1 = '2'::xid THEN true
        ELSE ((pg_snapshot_xmin($2)::text::bigint & ~4294967295) | $1::text::bigint)
             < pg_snapshot_xmin($2)::text::bigint
    END
$$;

COMMENT ON FUNCTION ops.transaction_settled(xid, pg_snapshot) IS
    'Whether the transaction that inserted a row is certainly settled — older than the oldest transaction still in progress. The relay uses it so a long transaction cannot be overtaken by a later seq that commits first.';
