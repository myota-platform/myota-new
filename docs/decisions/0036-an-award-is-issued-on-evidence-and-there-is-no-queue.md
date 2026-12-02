# ADR-0036 — An award is issued on evidence, and there is no award-request administration surface

**Status:** accepted · 2026-12-02
**Provenance:** directed — the operator answered A20 (#62)'s open question in their own words:
*"I want awards to be issued without human gating, purely on activation evidence."* That is
option **A** of the two the issue presented: remove the four operations rather than implement
them.

## Context

`contracts/activity.openapi.yaml` used to declare four administrator operations over
`award_request`, all since removed — `GET /v1/admin/award-requests`, and `POST
…/{id}/approve`, `…/issue`, `…/reject`. None was ever routed, and
`tools/contract_route_gaps.txt` carried them with the
note *"ADR-0018 says approve and reject are unused because a satisfied request issues
immediately; the states still exist"*.

ADR-0018 already decided why: the conditions are a computation over the participant's own log,
`activity` issues the moment they are met, and *"approved" and "satisfied" are the same fact"*. The
code has one writer of `award_request`:

```sql
INSERT INTO award_request (id, award_id, account_id, status, note, decided_at, decision_note)
VALUES ($1, $2, $3, 'issued', $4, now(), 'conditions met')
```

So `requested`, `approved` and `rejected` were never written by anything, and a queue over them
would have been provably always empty — a screen whose `(0)` cannot be told apart from "nothing is
ever written".

One more mismatch surfaced while doing this: the **participant's** `POST /v1/awards/{awardId}/requests`
was documented as returning an `AwardRequest` with `status: requested` and the description "The
request, awaiting a decision". The handler returns the **issuance** — it has since P5. The contract
was describing the gate the code does not have.

## Decision

**There is no administration surface for award requests. An award is issued the moment its
conditions are satisfied, and the participant's claim returns the certificate.**

- **The four operations are removed from the contract**, not left declared-and-unrouted. A
  declared operation that no route serves is the same defect as a route that no contract
  declares, and the gap list is for work in progress, not for decisions that were made.
- **`award_request` stays, and stays the record.** The row is written already `issued`, with the
  participant's note and the moment the conditions were met. It answers "why does this person hold
  this certificate", which is worth keeping; it never waits for a person.
- **`requested`, `approved` and `rejected` remain in the table's `CHECK` and are documented as
  unreachable.** Narrowing the constraint would be a data migration on a table that has rows, for
  a comment's worth of meaning. The document says what nothing writes; the constraint is history.
- **The participant operation now says what it does**: `POST /v1/awards/{awardId}/requests` returns
  an `AwardIssuance` (`201`), described as *issued immediately when the conditions are met, and
  refused when they are not*. Its summary is "Claim an award" rather than "Request an award", and
  a second claim is a `409` because the account already holds it.
- **The shapes that existed only for the removed surface are gone.** `AwardRequest` and
  `AwardRequestPage` had no remaining reference once the queue left; a schema nothing serves is a
  type a generated client would implement and never receive. A test asserts that all four routes
  answer as routes that do not exist, with an administrator token holding every scope.
- **`award.evaluate` is the only path to an issuance**, and the only things that queue it are a
  closed activation and an approved QSO correction (ADR-0035). There is no third trigger and no
  human one.

## Alternatives

- **B — implement the four operations**, making `requested` reachable. Rejected by the operator:
  it puts a person between a participant and a certificate they have already earned, and makes a
  second answer to "did this person earn it" — the evaluator's and the reviewer's. The evidence is
  the activation log; a reviewer has nothing to add to arithmetic.
- **Leave the four operations declared and unrouted.** Then the published contract promises an
  administration surface that does not exist, generated clients grow methods that always `404`,
  and the gap list becomes a place decisions go to be forgotten. Rejected.
- **Keep `AwardRequest` in the contract for the participant's response.** It was already the wrong
  shape for that route — the handler returns an issuance — so keeping it would have preserved a
  lie in the name of compatibility with nobody.
- **Narrow the `status` CHECK to `issued`.** Correct in spirit and wrong in practice: an `ALTER`
  on a constraint over existing rows, for no behavioural gain. The CHECK is a record of what the
  design once allowed; the documentation is where the reachability is stated.

## Consequences

- An award arrives when it is earned, with no queue to drain and no reviewer to chase. A
  participant who reads the rules can predict exactly when the certificate appears.
- The contract, the code and the documentation now agree: one writer, one state, one shape.
- `activity` declares 32 operations with 9 gaps, all of them P-series participant work; nothing in
  the administrator surface is declared and unserved.

**Cost.** A programme that *wanted* a human gate — an award with a manual verification step, a
physical trophy — has nowhere to put it. That is a real future need and this record does not
pretend otherwise: adding it means a new state in `award_request`, a new operation, and a new ADR
that argues against this one. It is not a matter of adding a route.

**Cost.** `award_request.decision_note` now only ever holds the literal `'conditions met'` for new
rows. It is kept because the column is part of the record's history and because a future gate would
need it; a reader who finds it should know that no person wrote it.

## Verification

- `apps/activity/tests/awards_test.go::TestAnAwardIsIssuedWithNoHumanInThePath` — a satisfied award
  is issued on the participant's claim with no waiting status in the body; exactly one
  `award_request` row exists and it is `issued` (zero `requested`); and all four
  `/v1/admin/award-requests*` routes answer `404`/`405` **even for an administrator token holding
  `awards.manage`, `activity.review` and `audit.read`**.
- `tools/check_contract_routes.py` — `activity declared 32, missing 9, listed 9`, and none of the
  nine is an award-request operation.
- `tools/compose_contracts.py --check` and `tools/gen_core_contract.py --check --all` — the
  composed contract and the three served documents are regenerated and current, so
  `/openapi.json` on the deployed gateway and `/internal/openapi.json` on each service cannot
  describe the removed surface.
- `python3 tools/check_db_schema.py` — the data model still matches the three baselines; the
  `award_request` row now states which states are written.
