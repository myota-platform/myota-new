# ADR-0035 — A contact is corrected directly while open, by decision once closed

**Status:** accepted · 2026-12-02
**Provenance:** directed — A20 (#62) specifies the six operations and asks for one decision
(`award_request`'s administration surface, still open). This record covers what had to be decided
to build the QSO half: which route belongs to whom, where the record lives, and what a correction
does to a certificate.

## Context

A logged contact that is wrong is wrong forever, and awards are computed from the log (ADR-0018),
so a wrong contact changes who earned what — the one place where editing a row changes a public
result.

Three facts shaped the implementation:

1. **The contract and the issue disagree, and the contract wins.** The issue says `PATCH` and
   `DELETE` on a contact are "the administrator's direct path"; the contract assigns both to the
   **participant**, "while the activation is open", and reserves the decision path for after
   close. The contract is the published surface (AGENTS §1) and the deployed audience rule
   (`/v1/qsos/**` is a participant route), so the contract's split is what was built.
2. **`qso_correction` was built for exactly this and nothing wrote it.** Its columns are
   `changes`, `reason`, `status`, `reviewed_by`, `decided_at` — the shape of "what changed, why,
   and who said so".
3. **The scope the contract names did not exist.** `activity.review` was declared for the
   correction queue and carried by no role, so `core` would have refused every request to it. A
   scope a contract asks for and the vocabulary does not hold is a route nobody can call.

## Decision

**The activation's state decides the path; every accepted change writes `qso_correction`; and an
approval re-evaluates without revoking.**

- **Open activation → `PATCH` / `DELETE` by the participant.** The operator is at the radio and
  knows what they typed, and no award has been computed yet. A closed activation is a **`409`
  naming the correction route**, not a `403`: the caller is allowed to ask, and the answer is which
  door to use. The status is part of the `UPDATE`'s `WHERE`, not a check before it — a check
  followed by a write is a race with the close happening in another request.
- **Closed activation → `POST …/corrections`, then a decision.** The original value stays until a
  reviewer decides, so the record shows both what was claimed and what was changed. An open
  activation is refused here for the same reason in reverse: the direct edit is faster and leaves
  the same record.
- **`qso_correction` is the record for both paths.** A direct edit writes a row already `approved`,
  `changes` carrying **before and after**. A deletion writes a row whose `qso_id` is `NULL` — the
  foreign key now sets it on delete — and whose `changes` carries the row as it was: a record that
  dies with the thing it records is not a record. `040_qso_corrections.sql` is that change.
- **The decision and the change are one transaction**, with the correction row read
  `FOR UPDATE`. Two reviewers clicking at once means one applies it and the other is told it is
  already decided. An `award.evaluate` job is queued **in the same transaction**, because the
  recomputation is the point and not the row change.
- **A correction never revokes a certificate.** An approval re-evaluates, which flips
  `award_progress.satisfied` when the corrected log no longer meets the rule. A certificate already
  issued stands: withdrawing one a person holds is a separate decision with its own consequences —
  a public event, a notification, and a rule about the PDF already downloaded — and the issue
  explicitly leaves that rule to be stated rather than guessed. **Stated here: this chunk does not
  revoke.** If revocation is wanted, it is its own ADR with its own notification.
- **`activity.review` becomes real**, in `core`'s seed for `platform_admin` and `programme_admin` —
  the two roles that already hold `awards.manage`, because a corrected contact changes who earned
  what. Deliberately **not** `awards.manage`: defining an award and deciding what a participant's
  log says are different acts, and a future reviewer role should be able to hold the second alone.
  The seed is `ON CONFLICT DO UPDATE`, so re-applying the baseline is what updates existing
  databases; no separate migration is needed.

## Alternatives

- **Administrator `PATCH`/`DELETE` on a closed contact.** It is what the issue's prose describes,
  and it makes a change to a public result silent — no request, no reason, no second pair of eyes.
  Rejected in favour of the contract's split.
- **A second audit table beside `qso_correction`.** Two tables recording the same fact drift, and
  the reviewer already reads one of them. Rejected.
- **An outbox event per correction.** Events are the integration surface; no consumer wants a
  contact's typo, and emitting events nobody reads to serve as an audit log is the wrong use of a
  log that consumers depend on. `qso_correction` is durable and reviewed; that is the record.
- **Revoking an issuance when a correction drops the total.** Tempting, and it makes a certificate
  disappear from someone's account with no message. Rejected for now, with the rule stated above so
  that adding it later is a decision rather than a surprise.

## Consequences

- A participant can fix their own log while they are still operating, and the fix is recorded.
- After close, nothing changes without a reviewer's name on it, and the evaluation follows the
  change automatically.
- The correction queue is reachable: `activity.review` exists, is held by the two roles that should
  hold it, and the queue lists oldest first.

**Cost.** A participant who closes an activation by mistake and then spots a typo must ask for a
correction, which waits for a reviewer. That is the intended trade — the close is the moment the
log becomes evidence — and it is why the `409` from the direct path names the other route in its
detail.

**Cost, and a defect found while building this.** `POST /v1/activations/{id}/qsos` returned **500
for any contact sent without `clientQsoId`**: `client_qso_id` is nullable and `scanQSO` scanned it
into a `string`. Every contact the console sent carried a client id, so nothing caught it. Fixed
here, with the regression test that would have (`TestAContactWithoutAClientIdIsAccepted`).

## Verification

- `apps/activity/tests/corrections_test.go` — four tests: a direct edit applies while open, is
  recorded as `approved` with before and after, and is refused with a message naming the correction
  route once closed; a correction request is refused while open, is queued, is invisible to a
  reviewer without `activity.review`, cannot be rejected without a note, applies on approval with
  one evaluation job queued **beyond** the one `Close` queued, and cannot be decided twice; an
  approval that drops `distinct_callsigns` from two to one flips `award_progress.satisfied` to
  false while nothing is revoked; a deletion leaves a `qso_correction` row with a `NULL` `qso_id`
  and the deleted contact's own values.
- `apps/activity/tests/flow_test.go::TestAContactWithoutAClientIdIsAccepted` — the regression test
  for the nullable scan.
- `tools/check_db_schema.py --apply` — `040_qso_corrections.sql` applies twice, and the activity
  database still matches the data model.
- `tools/check_contract_routes.py` — the six QSO operations leave the gap list. The four
  `award-request` operations stay listed, because their decision is still the operator's.
