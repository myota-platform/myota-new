# ADR-0033 — A place can be written, corrected and published by hand, and the write is audited

**Status:** accepted · 2026-12-02
**Provenance:** directed — A18 (#60) specifies the seven operations. Three things had to be
decided while building them: which scope an authoring write needs, what publication checks and
emits, and where an attachment's bytes live.

## Context

The importer is a bulk pipeline, not an editor. A wrong coordinate in a source file could only be
fixed by re-running the import with a corrected file or by editing the database — neither an
operation with an audit trail, and `entity_review` and `entity_provenance` existed to record
exactly these acts while being written by nothing but the importer.

Three facts shaped the implementation:

1. **Publication is an act, and it is the operation the importer stands in for.** `POST …/publish`
   sets `published_at` and publishes `geodata.entity.published.v1`, which is how `activity` learns
   a place can be activated. Without it, a hand-written place exists and nobody can activate it.
2. **A policy can be narrowed after a place was written.** The geometry policy is checked at
   creation *and* at publication, because publication is the moment a mismatch becomes visible.
3. **`content` is a different bucket from `imports`** — attachments live as long as their entity,
   imports expire in thirty days — and `geodata` had only an imports bucket configured.

## Decision

**Authoring writes need `geodata.import`; publication needs `geodata.review`; every act writes
`geodata_audit_event`; and an attachment's bytes go to the `content` bucket through a presigned
`PUT`.**

- **The scope split follows the act's risk.** Creating, editing, attaching and detaching write the
  catalogue's content, which is what importing is — `geodata.import`. Publishing makes a place
  visible to participants and to `activity`, which is the reviewer's decision — `geodata.review`.
  An account that may publish and not author is a reviewer; one that may author and not publish
  cannot put anything live.
- **`PATCH` requires `revision`, and a stale one is `409`.** The check happens twice: a read before
  the work, and `WHERE revision = …` on the update itself, so a concurrent edit between the two
  loses rather than being overwritten.
- **Every accepted edit writes `entity_review`.** The table a reviewer already reads is where an
  edit belongs; an audit row alone would be a second history beside the one the console shows.
- **Publication re-checks the geometry policy and refuses with the reason** (`409`, naming
  `geometry.type_not_allowed` and the types the category accepts). Republishing a published entity
  is a no-op that republishes **no** event, as the contract says: a second
  `geodata.entity.published.v1` would make `activity` re-cache a place that never changed.
- **An attachment is a row plus a presigned `PUT`, and the row comes first.** The key is
  `entities/<entityId>/<attachmentId>` — derived from ids, never from the client's filename.
  Deleting removes the row and then the object, best-effort: a row with no object is a broken link
  a participant meets, while an object with no row is garbage a sweep can find.
- **A draft's provenance is not public.** `GET …/provenance` is anonymous for a published place and
  `404` for a draft unless the caller holds `geodata.review` — an attribution claim is public, a
  work in progress is not.
- **`geodata` now writes two buckets.** `GEODATA_S3_BUCKET_CONTENT` is the second, optional, and
  its absence is a `503` naming the variable rather than a service that will not start.

## Alternatives

- **One scope for all seven operations.** Simpler, and it makes "may prepare a place" and "may
  publish it" the same permission — the escalation shape ADR-0024 exists to shrink. Rejected.
- **Publishing from the importer only.** Then a hand-written place could never be activated, and a
  correction to a published place could never go live. Rejected.
- **Attachment bytes through the service.** A 8 MiB body through an API replica, for every photo,
  against the rule that file bytes never traverse a replica (ADR-0021). Rejected.
- **A second credential for the content bucket.** The bucket name is configuration; the credential
  is per environment, not per bucket (ADR-0003 and the Silo policy). Rejected.

## Consequences

- A wrong import can be corrected through the API, with the actor and both versions recorded, and
  the correction does not need a re-import.
- Publication is now reachable for imported, proposed (A17) and hand-written places alike, so
  `entity.status = 'draft'` is a state with an exit rather than a dead end.
- The console can show an entity's history and provenance, which were previously SQL-only.

**Cost.** Two scopes on one resource means a console must ask `core` twice to decide which buttons
to offer — once per scope — where one would have done. That is the price of the split, and it is
the same price the Admins and Participants sections already pay.

**Cost.** `GEODATA_S3_BUCKET_CONTENT` is optional, so an environment can run geodata with imports
working and attachments refused. That is deliberate: an attachment needs a bucket, and a deployment
that forgot one should say so at the first upload rather than fail to start. The test environment
sets it; production sets it when the production bundle lands.

## Verification

- `apps/geodata/tests/authoring_flow.rs` — seven tests: a hand-written place is a `draft` with
  `kind = 'manual'` provenance and is absent from the public read; a stale `revision` is a `409`
  and the entity is unchanged; publishing a polygon under a point-only policy is refused naming
  `geometry.type_not_allowed`; publishing emits exactly one `geodata.entity.published.v1` and a
  second publish emits none; an attachment is refused (`403`, no URL) to a token holding only
  `geodata.review`, is minted against the content bucket for one holding `geodata.import`, and its
  row and object are removed together; history lists creation, correction and publication newest
  first with the actor named; provenance is `404` for a draft anonymously and `200` once published.
- `tools/check_contract_routes.py` — the seven operations leave `tools/contract_route_gaps.txt`.
- The harness's fake `core` now answers `/internal/authorize` **per scope** for a registered
  account, so a scope test asserts that the service asked and obeyed rather than that a token claim
  was believed.
