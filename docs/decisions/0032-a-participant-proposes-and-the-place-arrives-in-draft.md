# ADR-0032 — A participant proposes; a place accepted from a proposal arrives in `draft`

**Status:** accepted · 2026-12-02
**Provenance:** directed — A17 (#59) specifies the flow ("a participant suggesting a place, and an
administrator accepting or rejecting it"). Two things had to be decided while building it: the
table the brief assumed existed did not, and the brief's "publish on acceptance if the programme's
policy says so" has no rule to read.

## Context

Proposals were described as "a table, a state machine in the schema, and no API at all". Half of
that was true. `entity.status` includes `in_review` and `entity_review` records decisions, which is
the state machine; but there was **no `proposal` table** anywhere in
`deploy/myota/db/geo/010_baseline.sql`. So this chunk created it rather than serving it, which is a
larger change than the issue's wording implies and is worth recording.

Two facts shaped the design:

1. **`entity_provenance` could only describe an import.** `snapshot_id` was `NOT NULL` and the
   primary key was `(entity_id, snapshot_id, source_feature_id)`. A place that arrives from a
   proposal — or from an administrator typing it (A18) — read the bytes of no file, so naming a
   snapshot for it would be a false statement in the one table whose purpose is attribution.
2. **There is no "publish on acceptance" rule.** The rule catalogue (`apps/core/src/programme_rules.rs`)
   is `activation.*`, `qso.*` and `scoring.*`; nothing says when a place becomes visible. The issue
   said "read the programme rule rather than hard-coding one", and the honest reading is that no
   rule exists to read.

## Decision

**A proposal is a request for review; approving one is the transaction that applies it; and a place
created from a proposal arrives `draft`, because publishing is a separate operation.**

- **The state machine is in the SCHEMA**, not the service. A `correction` names its entity and a
  `new_entity` names its programme, name and geometry — each exactly when its kind says so — and a
  decided proposal always has a decider while an `open` one has neither. `withdrawn` is a decision
  the submitter made, so it has a time and no decider. A state the database cannot express is a
  state the service will eventually write.
- **Approval and its effect are one transaction.** An approved proposal whose entity was never
  created, and an entity created by an open proposal, are both impossible. The row is read
  `FOR UPDATE`, so two reviewers clicking at once means one applies and one gets a `409`.
- **A correction applies `revision + 1` and writes `entity_review`.** A correction is a change like
  any other: an editor holding the old revision must be told to re-read.
- **`entity_provenance` grows `kind` and loses the `NOT NULL` on `snapshot_id`.** `import` names
  the snapshot and the feature; `proposal` names the proposal; `manual` names neither. A `CHECK`
  ties each kind to the columns it must carry, and two partial unique indexes restore what the old
  primary key guaranteed (one import row per entity/snapshot/feature, and one row per
  entity/proposal). The key moves to a surrogate `id`, because a primary key cannot hold a NULL.
- **A place accepted from a proposal is `draft`, not `published`.** The alternative — inventing a
  `geodata.publish_on_accept` rule — was rejected: it would add a second source of truth for
  visibility, change the rule catalogue the console composes against, and make every previously
  published policy silently mean "draft" wherever the rule is absent.
- **A participant's view is their own, and another participant's proposal is a `404`.** The
  audience is asserted in the service as well as at the gateway, for `/v1/proposals` (participant
  only) and `/v1/admin/proposals` (administrator, and `geodata.review` asked of `core` per
  programme, so a reviewer narrowed to one programme cannot decide another's).
- **Duplicate open proposals are refused** by two partial unique indexes. One open correction per
  participant per entity, one open place per participant per programme and name.

## Alternatives

- **A synthetic `source_snapshot` row for proposal provenance.** It would keep `NOT NULL` and the
  old key, at the cost of a snapshot that names a file that was never read. Rejected: the table
  exists to answer "where did this come from", and "nowhere, a person proposed it" is a real
  answer.
- **`entity_provenance.proposal_id` without a `kind` column.** Then an import row and a proposal
  row are distinguished by which columns happen to be null, and nothing stops both being set.
  Rejected; the `CHECK` is the mechanism.
- **Approving straight to `published`.** It is what a participant hopes for, and it would make an
  approval an irreversible publication — with no review step between "the reviewer clicked yes"
  and "the place is live", which is precisely the distinction `draft` protects.
- **Letting an administrator propose.** Convenient, and it makes self-approval one click away: the
  route would create a proposal the same account may then approve. Administrators have their own
  authoring path (A18), where the write is audited as an administrator's act rather than laundered
  through the participant queue.

## Consequences

- A participant can add a place to the catalogue for the first time, and the attribution says so.
- `entity_provenance` can now describe all three origins, which A18 uses unchanged.
- The review queue is a real queue: ordered oldest-first so nothing is forgotten, defaulting to
  `open`, and refusing the second open proposal rather than showing it twice.

**Cost.** A place accepted from a proposal is not visible to participants until an administrator
publishes it — a second decision, and until A18 lands, one without a route. That is a gap this ADR
accepts knowingly: the alternative is a publication nobody reviewed, and A18 is next.

**Cost.** The `proposal` table lives in `myota_geo`, not `core`, so the participant's identity is an
opaque uuid here (`submitted_by`). A reviewer sees an account id, not an email; joining the two is
the console's job through `core`, the same way every other cross-service read works.

## Verification

- `apps/geodata/tests/proposals_flow.rs` — eight tests: a proposal creates no entity and the
  approval does, with `kind='proposal'` provenance and a `draft` status; one participant cannot read
  or withdraw another's (`404` both ways); a decided proposal cannot be withdrawn while a rejected
  place can be proposed again; a second open proposal for the same place is `409`; a polygon
  proposed for a point-only programme is refused by name; a participant cannot decide and an
  administrator cannot propose; a correction moves the geometry, bumps `revision` and writes an
  `entity_review`; approving twice is `409` with one entity.
- `tools/check_db_schema.py --apply` — the three baselines apply twice, and `040_proposals.sql` is
  idempotent (the `DO` block guards the primary-key swap, and the `NOT NULL` drops come after it:
  Postgres refuses to drop `NOT NULL` from a column inside a key).
- `tools/check_contract_routes.py` — the seven operations leave `tools/contract_route_gaps.txt`.
