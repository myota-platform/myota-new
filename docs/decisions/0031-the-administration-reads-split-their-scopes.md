# ADR-0031 — The administration reads split their scopes, and redrive cannot reset the ceiling

**Status:** accepted · 2026-12-02
**Provenance:** directed — A16 (#58) states the split ("`identity.admins.manage` for the
management ones and `audit.read` for the read-only ones — check the contract's declared security per
operation rather than guessing"). The redrive semantics and the first use of
`ops.idempotency_record` are decided here, because the issue names the behaviour but not its
consequences.

## Context

Nine operations the contract declared and `core` did not serve: the notification ledger, the
suppression list, an administrator's own sessions, and one account's audit trail. Each is a table
with a writer and no reader.

Three facts shaped the implementation:

1. **The tables hold somebody's mail and the platform's history.** `notification.payload` carries
   the recipient's address and the variables of the message; `security_event` carries every refused
   grant and every lockout. Neither is configuration, and neither is a support administrator's
   business by default.
2. **`notification.attempts` is a ceiling, not a statistic.** It is bounded at 8 by a `CHECK`, and
   the worker treats 8 as terminal. It is the only thing standing between a relay that refuses a
   message and an infinite retry loop.
3. **`ops.idempotency_record` existed and was used by nothing.** The contract declares
   `Idempotency-Key` on eleven `core` operations and no handler read it, so "a double-click sends
   two emails" was true everywhere it mattered.

## Decision

**Reading is `audit.read`; changing who receives mail is `identity.admins.manage`; and a redrive
queues a job without touching the ceiling.**

- **The ledger and the suppression list are readable with `audit.read`** (`platform_admin`,
  `auditor`). They are readable *because* they contain mail and history: an operator who is told
  "the email never arrived" needs the message and its attempts, and that is exactly the diagnostic
  role `audit.read` already exists for.
- **Suppressing and releasing an address need `identity.admins.manage`.** Suppression stops all
  mail to a person; that is an act on an account rather than a read of the platform. The split is
  asserted in both directions: an auditor reads the list and cannot change it; support can do
  neither.
- **A redrive writes a new `ops.job` and leaves `attempts` alone.** Resetting the count would make
  redrive a way to retry forever, and the failure it produces — a loop against a relay that already
  refused the message — is worse than the dead notification the operator started from. The
  worker's own ceiling therefore still applies to the redriven attempt.
- **A `delivered` notification is refused (`409`), and so is one still queued or sending.** The
  message went, or is going; a second copy is the thing the idempotency key below exists to prevent.
- **A redrive requires `Idempotency-Key`, and the key is scoped to the operation, not the
  resource.** The stored record is `(scope='notifications.redrive', key)`; the request hash covers
  the notification id and the actor. So: a replay of the same request answers `202` and queues
  nothing; the same key aimed at a **different** notification is `422
  about:blank#idempotency-key-reused`; a replay that arrives while the first is still running is
  `409`, because there is no stored answer yet.
- **The placeholder row is written before the work.** Two concurrent submissions therefore cannot
  both execute: `INSERT … ON CONFLICT DO NOTHING` is the claim, and the loser falls through to the
  read. That is why `status = 0` is the marker for "in flight" rather than a nullable column.
- **An administrator lists and revokes their own sessions with no administrative scope.**
  `GET/DELETE /v1/admin/auth/sessions[/{id}]` is the caller's own, and the handler asserts the
  session's audience is `admin` itself — the gateway refuses a participant session on
  `/v1/admin/**`, and that is a different process. Revoking somebody else's stays where it was:
  `…/identity/admins/{accountId}/sessions/{id}`, behind `identity.admins.manage`.
- **The audit read is `audit.read`, and an account with no administrator role is `404`.** Reading
  history is what an auditor is for; a role that may manage administrators should not thereby gain
  every other administrator's sign-in history. The `404` keeps the endpoint from answering "does
  this id exist" with a distinction between empty and absent.

## Alternatives

- **One scope for the whole notification surface.** Simpler, and wrong: it would let whoever may
  silence an address also read everyone's mail, and vice versa. Rejected.
- **`identity.admins.manage` for the audit read too.** It is the scope the console's Admins section
  already requires, so it would have been one fewer check — but it makes "can grant roles" and "can
  read every sign-in attempt" the same permission. That is the escalation shape ADR-0024 exists to
  shrink. Rejected.
- **A redrive that resets `attempts`.** What an operator naturally expects from the word "retry",
  and it removes the only bound on the loop. Rejected; the honest repair for an exhausted
  notification is to fix the relay or the address, and a redrive exists for the case where it *was*
  fixed.
- **A redrive with no idempotency key.** The contract requires one and the reason is concrete: this
  is the one endpoint whose duplicate is an email in somebody's inbox. Implemented rather than
  waived.
- **Implementing `Idempotency-Key` on all eleven operations in the same change.** Tempting, and it
  would be the right cleanup — but it is ten more endpoints' worth of review for one that needs it,
  and a half-implemented primitive used by one caller is easier to extend than eleven untested
  call sites. The other ten keep their declared parameter and stay on the gap list's radar.

## Consequences

- An operator can answer "did the email go, and what did the relay say" without SQL, and can
  suppress an address that keeps bouncing.
- The audit table has a reader, so "every refused grant is recorded" is now a statement somebody can
  check rather than one the schema implies.
- `ops.idempotency_record` is exercised for the first time, and its semantics are stated in
  `apps/core/src/idempotency.rs` rather than inferred from the table's comments.

**Cost.** The `409`-while-in-flight answer means a caller that fires the same request twice
concurrently gets one `202` and one `409` rather than two `202`s. That is correct — the second
submission performed nothing — but a client that treats `409` as "retry with a new key" would
redrive a second time. The detail sentence says to retry with the same key, and the contract's
`409` example is the redrive case, so the documented reading is available.

**Cost.** The `audit.read` split means a support administrator cannot see the ledger, so a support
person diagnosing "the email never arrived" has to ask an auditor or a platform administrator. That
is the intended trade — the ledger carries message payloads, including verification links that are
live for 24 hours — and it is the same trade the operations snapshot already makes for its queue
figures.

**Cost, if a future endpoint forgets the key.** The key is per-operation in the record's `scope`
column, so an endpoint that uses `notifications.redrive` for a different purpose would collide with
this one's keys. The scope string is part of the operation's identity and must be unique per
operation, exactly as the route is.

## Verification

- `apps/core/tests/admin_reads_flow.rs` — seven tests: a suppressed address reads as suppressed to
  the delivery predicate the worker calls, and a released one does not; a redrive queues exactly one
  job, keeps `attempts` at 8, answers a replay from the stored record, refuses the same key on
  another notification with `422`, and refuses a request with no key; a delivered notification is a
  `409`; the ledger and one notification carry their attempts newest-last; an administrator lists
  their own sessions, cannot revoke a stranger's, can revoke their own, and the revoked session's
  token is refused on the next request; the audit read answers for one account and `404`s a
  participant; an auditor reads the ledger and cannot suppress, and support can do neither.
- `tools/check_contract_routes.py` — the nine operations leave `tools/contract_route_gaps.txt`.
- `apps/core/src/idempotency.rs`'s own unit tests cover the key's length rule and that the hash
  separates two actors.
