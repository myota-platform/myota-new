# Inter-service messaging

**There is no message broker.** Integration between services is a durable event
log stored in Postgres, read by consumers through an internal HTTP feed, plus a
job table for work that needs competing consumers.

This replaces NATS JetStream. The reasoning is in
[ADR-0004](../decisions/0004-drop-message-broker.md); this document is the
specification.

## Why the broker was removed

The old system used JetStream as a work queue: streams, durable consumers,
`max_deliver`, `ack_wait`, lease recovery sweeps, and five restart-recovery test
suites that existed only to prove the broker would not lose or duplicate work.
Measured: about 250 JetStream references across 24 files, plus a stateful server,
a persistent volume, and a category of failure that had to be reasoned about
separately from the domain.

But the system already had a durable log: the transactional outbox. The broker
was a second durable log in front of the first, and the outbox row was not marked
published until the broker accepted it. Every guarantee the system actually
relied on — durability until acknowledged, at-least-once delivery, per-subject
ordering, bounded redelivery — was either already provided by the outbox or can be
provided by a cursor over it.

## The obvious objection

*"You removed a broker and replaced it with a hand-written event feed. Isn't that
a broker you now maintain?"*

Partly fair, and worth answering directly.

The feed is not a new log. It is a **read endpoint over a log that already
exists** — `ops.outbox_event`, written in the domain transaction, which every
service already had on day one. The components are:

| Piece | Size | Already existed? |
| --- | --- | --- |
| `GET /internal/events?after=` | ~100 lines | no — new |
| Puller + cursor advance + job insert | ~200 lines | replaces ~250 lines of JetStream glue |
| Job claim (`SKIP LOCKED`) | ~20 lines | replaces consumer-group semantics |
| Ack/trim bounds | ~40 lines | no — new, and the cost of owning retention |

So it is roughly the same amount of code, with no server, no PVC, no stream
lifecycle, and one fewer distributed system to reason about. That is the trade.

**No Redis, and no pub/sub library either.** The word "pub/sub" covers three
different contracts, and only the third is usable here:

| Tier | Delivery | Survives a restart | One worker per message | Usable |
| --- | --- | --- | --- | --- |
| In-process (channels, event emitters) | synchronous | n/a — same process | n/a | no: invisible across replicas |
| Fire-and-forget (Redis Pub/Sub, `LISTEN`/`NOTIFY`) | at-most-once | no | no — all subscribers get everything | no |
| Persistent log (Streams, JetStream, Kafka) | at-least-once | yes | yes | yes |

The middle tier is the one people mean by "simple". It loses every message
published while a worker restarts, and it cannot spread work across replicas
because every subscriber receives every message. Both are disqualifying.

The outbox **is** the third tier. It is a persistent, ordered, replayable log with
acknowledged consumption, and it needs no server beyond Postgres. Redis Streams
would only become relevant if a trigger in
[ADR-0004](../decisions/0004-drop-message-broker.md#reconsideration-triggers)
fires — throughput, independent retention, or a non-Postgres producer — and even
then it is one candidate to evaluate rather than a predetermined answer.

If a *hint* is ever wanted so a puller notices new events faster than its 2 s
poll, Postgres `LISTEN`/`NOTIFY` is the cheapest option. It is deliberately not
used: the latency it would save is below the tolerance of every workflow here, and
it needs a session-level connection, which PgBouncer transaction pooling does not
provide.

## The model

Two mechanisms, both in Postgres, both owned by the service whose data they
describe.

### 1. Facts — the event log

Every service keeps its committed events in `ops.outbox_event`, written in the
same transaction as the domain change.

```
ops.outbox_event
  seq          bigserial    monotonic per producer database
  id           uuid         unique, the event id
  type         text         e.g. geodata.entity.published.v1
  subject      text         the aggregate, e.g. entity:8f3c…
  partition    int          hash(subject) % PARTITIONS
  payload      jsonb        CloudEvents-style envelope
  created_at   timestamptz
```

Each service exposes one internal endpoint:

```
GET /internal/events?after=<seq>&limit=<n>&types=a,b
→ 200 { "events": [ { "seq", "id", "type", "subject", "partition", "time", "data" } ],
        "nextSeq": 1234, "more": true }
```

`seq` is monotonic but **not contiguous**: rows are trimmed, so consumers must
treat it as a cursor, never as a count.

### 2. Work — the job table

Work that needs competing consumers does not need an event feed at all. It is a
row in `ops.job` in the owning database:

```
ops.job
  id            uuid
  kind          text      import.preprocess · import.publish · import.refresh
                          import.notify · notification.send · award.evaluate
  payload       jsonb
  state         queued | leased | done | dead
  attempt       int
  lease_until   timestamptz
  available_at  timestamptz
```

| Kind | Written by | Claimed by |
| --- | --- | --- |
| `import.preprocess` | `geodata` — upload complete, or a refresh | `geodata-worker` |
| `import.publish` | `geodata` — a review queue approved for promotion | `geodata-worker` |
| `import.refresh` | `geodata` — the schedule tick, one per due slot | `geodata-worker` |
| `import.notify` | `core` — `geodata.import.completed.v1`, pulled | `core-worker` |
| `notification.send` | `core` — the ledger, in the domain transaction | `core-worker` |
| `award.evaluate` | `activity` — a closed activation, or an approved correction | `activity-worker` |

Six kinds, one claim loop each. There is no `import.fetch`, `entity.enrich`,
`entity.delete` or `account.retention`: an earlier draft listed them and no code ever
wrote one. Deletion is a synchronous `POST /v1/entities/{id}/retire`, not a job.

Workers claim with `FOR UPDATE SKIP LOCKED`, which is exactly what JetStream's
durable pull consumer was doing, minus the server:

```sql
UPDATE ops.job SET state = 'leased', lease_until = now() + interval '300 seconds',
                   attempt = attempt + 1
WHERE id IN (
  SELECT id FROM ops.job
   WHERE state = 'queued' AND available_at <= now()
   ORDER BY available_at
   FOR UPDATE SKIP LOCKED
   LIMIT 20)
RETURNING *;
```

N replicas claim disjoint rows. No coordination beyond the database.

## Consumption

A consuming service runs a **puller** and N **processors**.

```
producer                          consumer
────────                          ────────
ops.outbox_event                  ops.consumer_checkpoint
       │                                  ▲
       │  GET /internal/events?after=…    │ advance
       └──────────────► puller ───────────┤
                            │             │
                            └──► ops.job ─┴──► processors (N)
```

The puller converts events into jobs, idempotently:

```sql
INSERT INTO ops.job (id, kind, payload)
VALUES ($1, $2, $3)
ON CONFLICT (id) DO NOTHING;   -- the event id is the job id
```

That single line is what replaces broker de-duplication. An event processed twice
is a no-op, because the job id *is* the event id.

### Cursor and leases

```
ops.consumer_checkpoint
  consumer      text        e.g. activity
  source        text        e.g. core
  partition     int         0..PARTITIONS-1
  last_seq      bigint      the last event applied for this partition
  lease_owner   text        replica that currently owns the partition
  lease_until   timestamptz
```

A puller claims a partition with `FOR UPDATE SKIP LOCKED`, pulls until caught up,
releases. With `PARTITIONS = 32`, up to 32 pullers run concurrently across all
consumer replicas, and ownership is dynamic: no ordinal, no rebalancing protocol,
no consumer group coordinator.

**Ordering.** `partition = hash(subject) % PARTITIONS`, so every event for one
aggregate lands on one partition and is applied in `seq` order. Cross-aggregate
ordering is not promised, and nothing in the design needs it.

**A long transaction cannot be overtaken.** `seq` is allocated at INSERT time, not at COMMIT
time, so transaction A can take a lower `seq` and commit after B takes a higher one. The relay
publishes a row only when its inserting transaction is certainly settled — older than the
oldest transaction still in progress:

```sql
AND ops.transaction_settled(xmin, pg_current_snapshot())
```

`xmin` is a 32-bit `xid` that wraps and `pg_snapshot_xmin` returns the 64-bit `xid8`, so the
comparison is not a plain integer compare: the function promotes the row's id into the
reference's epoch and treats a frozen row (`xmin` = 2, after `VACUUM`) as settled by
definition. The cost is a pause, not a correctness trade — while one long transaction is open,
that partition publishes nothing rather than publishing past it. The risk was tracked as X5
and closed by migration `002_settled_events`; `libs/ops/{rust,go}/tests/` hold the two-session
test that provokes the race and fails without the predicate.

**Consumer scaling.** Add replicas of the consumer service; each claims free
partitions. If all 32 partitions are leased, throughput is capped — raise
`PARTITIONS` in a migration, which is a bigger constant, not a redesign.

## Retention and the safe-trim problem

The producer trims `ops.outbox_event` so the log does not grow without bound. It
must not trim past a consumer's cursor, or that consumer silently loses events.

Consumers therefore push their position back:

```
POST /internal/events/ack   { "consumer": "activity", "seq": 91823 }
→ 204
```

The producer records the lowest acknowledged `seq` per consumer in
`ops.event_ack`, and trims with both bounds:

```sql
DELETE FROM ops.outbox_event
WHERE created_at < now() - interval '14 days'      -- hard ceiling
  AND seq < COALESCE((SELECT min(last_acked_seq) FROM ops.event_ack), 0)
                                                    -- never past a live consumer
  AND seq < (SELECT max(seq) FROM ops.outbox_event) - 1000;
```

Two independent safety rails:

- **Hard ceiling, 14 days.** Bounds storage even if a consumer is stuck or gone.
- **Ack floor.** Never trims past what a live consumer has confirmed.

If a consumer falls behind the hard ceiling, it has lost events. That is a
**detected condition, not a silent one**:

| Signal | Threshold | Action |
| --- | --- | --- |
| `event_lag_seconds{consumer,source}` | > 60 s | warn |
| `event_lag_seconds{consumer,source}` | > 1 h | page |
| `event_lag_seconds{consumer,source}` | > 24 h | resync required |
| `outbox_oldest_age_seconds` | > 12 days | page — trim is being held by a consumer |

Recovery from a lost consumer is a **full resync**: the consumer drops its cursor
and re-reads the producer's current state through the public API, not the event
log. It is slow and manual, which is the correct incentive to keep lag bounded.

```mermaid
sequenceDiagram
    autonumber
    participant Prod as core · producer
    participant Log as core · ops.outbox_event
    participant Pull as activity · puller
    participant Job as activity · ops.job
    participant H as activity · handler

    Prod->>Log: INSERT in the same transaction as the domain change
    Pull->>Log: GET /internal/events?after=seq
    Log-->>Pull: events[n] and nextSeq
    Pull->>Job: INSERT ... ON CONFLICT (id) DO NOTHING
    Note over Pull,Job: the job id is the event id,<br/>so a duplicate pull is a no-op
    Pull->>Pull: advance consumer_checkpoint in the same transaction
    Pull->>Log: POST /internal/events/ack

    H->>Job: claim FOR UPDATE SKIP LOCKED
    H->>H: apply, idempotent by event id
    H->>Job: state = done
```

## Delivery semantics, stated plainly

| Property | Guarantee | How |
| --- | --- | --- |
| Durability | committed before publish | outbox written in the domain transaction |
| Delivery | at-least-once | job insert is idempotent on event id |
| Duplicates | possible, harmless | job id = event id, `ON CONFLICT DO NOTHING` |
| Ordering | per aggregate | partition by subject hash |
| Fan-out | one cursor per consumer | each consumer has its own checkpoint rows |
| Backpressure | consumer-paced | consumers pull; the producer never pushes |
| Redelivery | bounded | `attempt` counter, then `state = 'dead'` |

## What this costs

The honest comparison with a broker.

**Gained**

- No NATS server, stream configuration, durable lifecycle, or PVC.
- One durable log (the outbox) instead of two that must agree.
- Consumers pace themselves; a slow consumer cannot fill a broker's memory.
- Backpressure is explicit: lag is a metric, not a queue depth.
- Scaling consumers is adding replicas and free partitions.

**Lost**

- **Producer availability is coupled to consumer progress.** If `core` is down, a
  consumer cannot fetch `core.*` events. It can still process jobs it already
  holds. In practice a producer outage means no new events exist, so the
  practical difference is small — but it is real and should be stated.
- **Ring-buffer semantics.** A consumer that falls behind the retention ceiling
  loses events and needs a resync. A broker's retention can be configured larger
  independently of the producer's database.
- **The puller has a ceiling.** One puller per (consumer, source, partition) can
  do roughly 10⁴ events/s; beyond that, raise `PARTITIONS`. A broker would scale
  this out of the box.

## When to reconsider

This design is correct for the current shape: three services, one node, event
volumes in the 10⁴–10⁵ per day range. Reconsider a broker if any of these become
true:

- event volume exceeds ~10⁶ per day sustained, or
- a consumer must survive multi-day outage without a resync, or
- services multiply past ~8 and the ack/trim bookkeeping becomes its own problem,
- or a non-Postgres producer (external system) must publish into the same stream.

If that happens, the seam is already in the right place: the puller's `GET
/internal/events` and the producer's outbox relay are the only two places that
know how events travel. Swapping in a broker is a change to
those two components, not to any domain code.

## Subjects and partitions

`partition` must be stable across the producer's lifetime and across replicas.
It is computed from `subject`, never from time or from a counter:

```
partition = fnv1a64(subject) % PARTITIONS
```

`subject` is always `<aggregate>:<id>`, e.g. `entity:8f3c…`, `activation:1b2d…`,
`account:44a1…`. Two events about the same aggregate are therefore always ordered
relative to each other.

## The relay, deployed

Every service with an outbox runs a `relay` mode as its own Deployment (`core-relay`,
`geodata-relay`, `activity-relay`), one replica each. What "publishing" means without a broker is
setting `published_at` in ascending `seq` order under a partition lease; a consumer's pull then
stops at the first gap correctly, because a gap below the high-water mark is a trimmed row and a
gap above it is simply not published yet.

The lease is what makes several replicas safe. `PARTITIONS` is 16 and one relay claims
round-robin, one pass a second, so one replica covers a database at this volume; scaling is
`replicas`, not a code change. `SIGTERM` stops between passes and drains once, so a deploy does
not leave a batch for the next replica to find.

Two defects in `claim_partition` were found only when X21 deployed a relay, because the function
had never run against a database: a `--` comment inside a Rust string that continued across lines
swallowed the rest of the statement, and the partition column was decoded as `i16` where the table
declares `integer`. Both are fixed, and both are the reason "the library is complete" is not the
same claim as "the relay works".

## The consumer, deployed

`core puller` is the platform's first consumer: it reads `geodata`'s feed and turns
`geodata.import.completed.v1` into `import.notify` jobs, which the existing worker executes by
notifying the accounts whose roles carry `geodata.review` or `geodata.import`
([X31](../decisions/README.md)).

The split is worth stating because it decides where things live:

| Concern | Where | Why |
| --- | --- | --- |
| Cursor, lease, event→job conversion | `libs/ops/rust/src/puller.rs` | the failure modes are duplicates and lost events; `libs/ops` has no HTTP client and both services link it |
| Fetch, token, acknowledgement | the service (`apps/core/src/consume.rs`) | each service has its own client, its own credentials and its own backoff |
| What to do with an event | `ops.job` + the worker | a reaction is work: retried, dead-lettered, visible in Operations |

**The job's id is the event's id**, with `ON CONFLICT (id) DO NOTHING`. That is what makes a
re-delivered event harmless — the cursor is a convenience, not the guarantee. A test rewinds the
cursor and asserts one job.

**The cursor's lease** (`ops.consumer_checkpoint`, partition 0) is what lets the Deployment have
more than one replica: one pulls, the others idle. Partition 0 names the single cursor because the
feed is one globally ordered stream; the column exists for a partitioned pull that does not exist
yet, and saying so is better than pretending.

## Reading the feed

`GET /internal/events?after=<seq>&limit=<n>&types=a.v1,b.v1` returns published rows past the
cursor; `POST /internal/events/ack` records how far a consumer has applied. **Both require the
sixty-second service token** ([ADR-0013](../decisions/0013-service-to-service-authorisation.md)).

The contract first declared `security: []` here, and that was wrong: an event payload is not
metadata — `core.notification.requested.v1` carries a verification link whose token confirms an
account, so an unauthenticated feed would have handed that to anything able to reach the port.
The scheme is now `serviceBearer`, pinned to `aud=service`, which a session token cannot satisfy.

## What the consumers subscribe to

Declared in code, not in a table — a consumer's interests are a property of its
logic, and a table would be a second place to keep in sync.

| Consumer | Source | Event types |
| --- | --- | --- |
| `activity` | `core` | `account.created`, `account.closed`, `programme.published`, `programme.updated`, `programme.archived` |
| `activity` | `geodata` | `entity.published`, `entity.retired` |
| `geodata` | `core` | `programme.published`, `programme.updated`, `programme.archived`, `account.closed` |
| `core` | `geodata` | `import.completed` (admin notification) |
| `core` | `activity` | `award.issued` (notification), `activation.closed` (optional) |
| `geodata` | `core` | `role.changed` — drops any cached authorisation decision for the listed sessions |
| `activity` | `core` | `role.changed` — the same |

`core.role.changed.v1` is the event that makes a cache safe to keep: it names the account
and its open session ids, so a consumer that asked `/internal/authorize` once can drop the
answer instead of waiting for its own TTL.

`core.programme.updated.v1` is the same idea for a programme's inputs. `programme.published`
says "this programme now accepts submissions"; `updated` says "the rules or the categories
you cached have changed" and carries the whole snapshot plus a `revision` that increases by
one per event, so a consumer replaces what it holds instead of merging a delta into a stale
base. It fires on the two transitions that used to emit nothing — publishing a policy
version and replacing a live programme's categories ([ADR-0025](../decisions/0025-a-programme-change-is-one-event-with-a-revision.md)).
Publishing a programme emits `published`, not `updated`: the lifecycle transition already
carries the categories, and a second event for the same act would make every consumer
process it twice.

Unsubscribed types are ignored by the puller and never become jobs.

That table is the specification of which events exist. `contracts/events/` holds one
JSON Schema per type, catalogued in `contracts/events/index.json`, and
`tools/check_events.py` fails when the two disagree — a type in the table with no
schema, or a schema for a type nobody declares. The envelope is a CloudEvents 1.0
subset: `specversion`, `id`, `source`, `type`, `subject`, `time`,
`datacontenttype`, `data`.

`core.notification.requested.v1` is the one type with more than one producer: any
service may raise it, and `core` is the only sender. Its `source` is therefore the
requesting service, not always `/core` — the type namespace names the domain owner,
not the publisher.
