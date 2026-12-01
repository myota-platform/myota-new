# ADR-0025 — A programme change is one event carrying a revision

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user chose option **A** while working X15 (#37): one
`core.programme.updated.v1` carrying the aggregate's revision, rather than two event types or
dropping the requirement.

## Context

`activity` evaluates awards against `core.programme_policy_version.rules`; `geodata` validates
entity categories against `core.programme_entity_type`. Both learn about a programme from
`core.programme.published.v1` and `core.programme.archived.v1` — events emitted when the
**programme** is published or archived.

Two transitions change those same inputs and emitted nothing:

- `POST /v1/admin/programmes/{id}/policy-drafts/{draftId}/publish` inserts an immutable policy
  version.
- `PUT /v1/admin/programmes/{id}/entity-types` replaces the accepted categories of a live
  programme.

Neither is a lifecycle change, so `published.v1` would be a lie for both. A consumer that had
cached the rules or the category list therefore had no way to learn it was stale — the exact
failure `core.role.changed.v1` exists to prevent for authorisation decisions.

Three options were on the table:

- **One `core.programme.updated.v1` carrying a `revision`**, which is what this ADR records.
- **Two events**, `core.programme.policy.published.v1` and
  `core.programme.entity-types.changed.v1`. More precise payloads, and two cursors for every
  consumer to reconcile about one thing it caches as a unit.
- **Drop the requirement** and have consumers re-read the programme on every evaluation. That
  makes every award evaluation a synchronous read of `core`, which the composition rules forbid.

## Decision

**One event, `core.programme.updated.v1`, carrying the aggregate's whole cached snapshot and a
`revision` that increases by exactly one per event.**

- **`programme.revision`** is the counter — `integer NOT NULL DEFAULT 1`, bumped by the same
  transaction that makes the change. It is on the API's `Programme` as well, so a console sees
  what a consumer sees.
- **The payload is a snapshot, not a delta**: `programmeId`, `slug`, `name`, `status`,
  `revision`, `entityTypeCodes`, `policyVersion`. A consumer's job is to replace what it holds;
  a delta applied to a stale base is worse than no event at all.
- **It fires on the two transitions that emitted nothing** — publishing a policy version, and
  replacing a programme's categories. Publishing a *programme* still emits `published.v1` and
  not this: the lifecycle transition already carries the categories, and a second event for one
  act would make every consumer process it twice.
- **The event is written in the caller's transaction**, and its `revision` is read back from
  the row rather than passed in. A consumer that saw revision *N+1* while the rows still
  described *N* would be internally consistent and wrong about the world.
- **The revision is per programme, not per consumer.** A consumer compares the event's revision
  with the one it holds; equal means a re-delivery, greater means a replacement.

## Alternatives

- **Two event types** (option B in the issue). Rejected: a consumer caches the programme, not
  its parts, so two cursors would have to be reconciled into one cache — and the reconciliation
  is where the bugs are. A payload that carries both parts removes the need for either cursor.
- **No event; synchronous re-read** (option C). Rejected: it makes award evaluation read `core`
  inside a transaction that `core` does not participate in, which the composition rules forbid.
- **A delta event** (`{"changed": "policy", "version": 3}`). Rejected: a consumer that missed one
  delta cannot recover, and the snapshot costs six fields.
- **Reusing `core.programme.published.v1` for these changes.** Rejected: "published" is a
  lifecycle fact. Emitting it for a policy change would make every consumer that gates
  submissions on it re-open a programme that never closed.
- **Bumping a revision without an event** (a polled ETag). Rejected: the consumers are not
  pollers, and an ETag would put the polling loop in each of them.

## Consequences

Gains:

- A cached rule set or category list can no longer go stale in silence.
- One counter, one event, one cache per consumer — no reconciliation.
- The revision is visible on `GET /v1/programmes/{slug}` and the admin list, so "why didn't the
  consumer pick this up" is a question with an answer in an API response.

**Cost**

- **Every consumer now receives an event for every policy publication**, including consumers
  that only care about categories. The payload is small and the alternative is two subscriptions
  each, so the waste is a few hundred bytes.
- **`programme.revision` is not bumped by every mutation.** `PATCH /v1/admin/programmes/{id}`
  changes the name and default category and does not bump it, because neither is in the payload.
  That is a rule to keep: **bump the revision when, and only when, the snapshot changes** — a
  counter that moves without a payload difference makes a consumer replace a cache with an
  identical one, and a payload field added without a bump makes it never replace it.
- **A consumer that is far behind cannot tell how many changes it missed**, only that it is
  behind. That is the right resolution for an event whose payload is a snapshot: the
  intermediate states were never useful.
- **`010_baseline.sql` gains an `ALTER TABLE`**, because a `CREATE TABLE IF NOT EXISTS` never
  reaches a database that already has the table. It is in the additive section with the other
  columns added since the baseline, and `check_db_schema.py` enforces that it sits after the
  `CREATE`.

## Verification

- `apps/core/tests/programmes_flow.rs`:
  - `publishing_a_policy_version_emits_a_programme_updated_event` — two publishes, two events,
    `policyVersion` 1 then 2, the snapshot complete, and the revisions `n+1` then `n+2` with the
    API reporting the same number.
  - `replacing_a_programmes_categories_emits_a_programme_updated_event` — and, in the same test,
    publishing a **programme** emits none of these, which is the boundary between the two events.
  - `a_policy_change_and_a_category_change_advance_one_counter` — the two transitions advance one
    counter, and the category event still carries the current policy version.
- `make verify` → `verify: ok`, with `check_events.py` validating the new schema against
  `messaging.md`, `index.json` and its own example.

## References

- X15 (#37) — the issue this closes.
- ADR-0004 — why the transport is the outbox and a puller rather than a broker.
- `docs/architecture/messaging.md` — the consumer table this event is now part of.
