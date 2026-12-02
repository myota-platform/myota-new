# ADR-0034 — A schedule is a row and a tick, and only a remote source can be scheduled

**Status:** accepted · 2026-12-02
**Provenance:** directed — A19 (#61) specifies the five operations. Two things had to be decided
while building them: the premise that "the worker already reads schedules" was false, and a local
source has no bytes for a schedule to fetch.

## Context

`import_schedule` and `source_snapshot` existed as tables and were listed nowhere, so a schedule
could only be created by SQL — a feature present in the schema and not deployed.

The issue said *"the worker already reads schedules, so the endpoint is the missing half"*. It did
not: `grep import_schedule apps/geodata/src/` returned nothing. So this chunk added the reading half
as well, and that is the larger half.

Two constraints shaped it:

1. **A timer inside a replica is not a schedule.** It fires once per replica, resets on restart, and
   its silence is invisible. `ops.job` already carries `scheduled_for` with a partial unique index
   on `(kind, scheduled_for)` — built for exactly this, and until now unused.
2. **A file that arrives by upload cannot be refreshed.** There are no bytes for a timer to fetch. A
   schedule for a local source would fire a job that fails every night, which is worse than a
   schedule that cannot be created.

## Decision

**A schedule is a row with a cron expression; a tick in the worker turns a due slot into one
`import.refresh` job; and only a remote source can be scheduled.**

- **The tick claims a slot, not a row.** It inserts an `ops.job` with `scheduled_for = slot` and
  `ON CONFLICT DO NOTHING`, so two replicas ticking at the same moment produce one job, and a
  replica that was down fires the missed slot on its next tick instead of skipping the day.
- **The tick runs in the worker, at most once every thirty seconds per replica.** It is called from
  `run_once` and from the loop, so a test can drive it directly (`schedules::tick(&pool, now)`)
  rather than waiting — the issue asks for exactly that.
- **`last_run_at` moves when the slot is claimed, including by the replica that lost the race.**
  Otherwise the loser would retry the same slot on every tick.
- **The cron parser is ours, and its message is the API's refusal.** Five fields, UTC, `*`, `n`,
  `a-b`, `a-b/n`, `*/n` and comma lists. The contract says the refusal must carry the parser's own
  error, and two parsers eventually disagree — that disagreement would be a schedule the API
  accepted and the tick skipped.
- **Only `wfs_geojson` and `arcgis` can be scheduled.** The run the tick opens carries **no
  snapshot**, and the worker fetches a remote source once and records what it fetched (ADR-0027). A
  JSON, KML, GPX, shapefile or PBF source is refused at creation with a sentence saying a schedule
  needs bytes to fetch.
- **A schedule names a programme.** A run that cannot be categorised imports nothing a reviewer can
  accept.
- **`import.refresh` opens the run through `imports::create_run`**, which writes the
  `import.preprocess` job in the same transaction and refuses a local source itself — so the same
  rule holds in two places, and a row edited in SQL meets it again in the worker.
- **Deleting a schedule touches no run.** The history of what it fired is in `import_run`; removing
  the schedule removes the intent, not the record.

## Alternatives

- **A cron crate.** Faster to write, and its errors are `expected 5 fields` where the operator needs
  "you sent four". Rejected: the error text is the endpoint's whole user-facing behaviour.
- **A sidecar ticker Deployment.** A second workload whose only job is to call an endpoint, with its
  own readiness, its own image and its own way of being silently down. Rejected; the worker already
  runs on every replica and the slot index makes several of them safe.
- **`tokio::time::interval` inside the worker with no table insert.** Then a replica restart
  replays or skips a slot depending on timing, and two replicas fire twice. Rejected.
- **Allowing a local source with a "skip if no bytes" behaviour.** It would make a misconfigured
  schedule look healthy: the row exists, the tick fires, and nothing is imported.

## Consequences

- A provider's nightly refresh is now a row an operator can see, retime, disable and delete, and its
  firing is one job per slot across every replica.
- `import_schedule` is read by something, so the table is a feature rather than a schema.

**Cost.** The parser handles the subset real providers publish, not the extended syntax (`L`, `W`,
`#`, `?`, named months). A provider that published one of those would be refused with a message
naming the field — and adding it means adding it to the parser and its tests, which is the point.

**Cost found while testing this, and fixed with it.** Keyset cursors were encoded with
`to_rfc3339()`, which writes `+00:00` — and a `+` in a query string decodes to a space, so a client
that passed the cursor back verbatim received the **first page again**, silently. `encode_cursor`
now writes `Z`, and the proposals and history cursors go through it too. The property was there and
unexercised until a test paged past the first page.

## Verification

- `apps/geodata/src/schedules.rs` — five unit tests on the parser: a daily slot is strictly after
  the one just fired, steps and lists, cron's "either day field may match" rule, an expression that
  can never fire (`0 0 30 2 *`), and six malformed expressions each refused with its own reason.
- `apps/geodata/tests/schedules_flow.rs` — five tests: a schedule created through the API fires one
  job when the tick is driven past its slot, and a second tick at the same instant fires none;
  deleting a schedule stops the tick and removes no job; a local source and a four-field cron are
  both refused with their own messages, and a schedule without a programme too; a disabled schedule
  fires nothing until a `PATCH` enables it; snapshots list newest first and page with a cursor that
  round-trips.
- `tools/check_contract_routes.py` — `geodata declared 46, missing 0`.
