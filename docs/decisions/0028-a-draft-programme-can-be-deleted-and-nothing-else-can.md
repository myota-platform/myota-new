# ADR-0028 — A draft programme can be deleted, and nothing else can

**Status:** accepted · 2026-12-02
**Provenance:** directed — the user chose option **B with A's documentation** while working X27
(#64): delete a programme that never left `draft`, and document that everything else is
archive-only.

## Context

`programme_policy_version_immutable` was a `BEFORE UPDATE OR DELETE` trigger that raised
unconditionally. It exists for a good reason — an award cites the rules it was evaluated under, so
editing a published version in place would rewrite the basis of a certificate somebody holds — but
it also blocked the `ON DELETE CASCADE` from `programme`, and the parent delete failed with it. A
programme that had published one policy version was therefore **permanent**, and there was no
documentation saying so.

That was found by doing it: cleaning up a probe programme on `myota-test` after verifying X15
failed with

```
ERROR:  programme_policy_version is immutable: publish a new version instead of editing …
CONTEXT:  PL/pgSQL function programme_policy_version_immutable() line 3 at RAISE
```

The only escape was `session_replication_role = replica`, which also disables foreign-key
enforcement — and did leave an orphaned `programme_policy_version` row behind.

Two facts shaped the decision:

1. **There is no delete endpoint for a programme at all.** So this was not a broken route; it was a
   missing decision. Reachable only from `psql`, discovered by an operator mid-cleanup.
2. **A draft is referenced by nothing.** `activity` refuses to start an activation unless the
   programme is `active`, the public list shows only `active` programmes, and a draft has never
   carried a **published** policy version — only drafts, which are mutable by design. So deleting
   one takes nothing that anybody can cite, in this database or another.

The option the issue listed first — fix the trigger so the cascade always works — was rejected: it
would make deletion possible for a programme with real history, which is the opposite of what the
trigger is for.

## Decision

**`DELETE /v1/admin/programmes/{programmeId}` deletes a programme that has never left `draft`. Every
other programme is permanent and is archived instead.**

- **The line is a column, not a judgement**: `status = 'draft' AND published_at IS NULL`, read with
  `SELECT … FOR UPDATE` **in the same transaction** as the delete. A concurrent `publish` either
  takes the lock first (and this is a `409`) or loses (and its own update finds nothing).
- **The refusal names the repair.** A `409` whose detail says the programme has been published, why
  that makes it permanent, and that `archive` is what stops new work and keeps the history.
- **Destructive, so it needs `fresh_until`** — a password and a code within five minutes — the same
  proof a role change requires.
- **No outbox event.** Consumers are told about `published` and `archived`; a programme that never
  reached either is one they never cached. The audit row
  (`programmes.programme_purged`) is the record.
- **The trigger keeps its guarantee and gains one named exemption.** It raises on every `UPDATE`,
  and on a `DELETE` unless the transaction has set `myota.purging_programme` to exactly that
  programme's id. `set_config(…, true)` is transaction-scoped, so the exemption cannot outlive the
  statement that needs it, cannot be widened to a second programme, and cannot apply to an
  `UPDATE`.

## Alternatives

- **Archive-only, with no delete at all** (option A). Rejected as the whole answer: a programme
  created by a typo should not be permanent, and the only way to remove one would remain the
  `session_replication_role` escape that breaks foreign keys.
- **Soft delete** (`deleted_at`, filtered everywhere). Rejected: every query that lists or joins
  programmes grows a predicate, and one that forgets it shows a deleted programme — a silent
  failure, where this one is a loud `409`.
- **Fix the trigger so the cascade always works** (option D). Rejected: it makes *every* programme
  deletable, including one whose rules an award was evaluated under.
- **Let the service delete the policy rows first with `ALTER TABLE … DISABLE TRIGGER`.** Rejected:
  disabling a trigger needs table ownership and takes the guarantee away for the whole session,
  including anything else that session does afterwards.
- **A boolean column `purgeable`** maintained by the service. Rejected: a second source of truth for
  a fact `status` and `published_at` already carry, and one that can drift.

## Consequences

Gains:

- A mistake is undoable without weakening the rule for programmes people actually used.
- The trigger's exemption is a single named programme for the length of one transaction, which is
  the smallest hole that lets the cascade run.
- The refusal teaches the operator the correct operation instead of dead-ending.

**Cost**

- **A `psql` session can set `myota.purging_programme` too.** That is true, and it is no weaker
  than the `session_replication_role = replica` it would otherwise reach for — with one important
  difference: it unlocks **one** programme's rows for **one** transaction, and it cannot touch an
  `UPDATE`. The eligibility rule (never published) is the service's, and it is checked under a row
  lock rather than assumed.
- **Deletion is not archived.** An archived programme can be inspected, cited and re-published; a
  deleted one cannot, and its slug is freed for a new programme. That is the point, and it is why
  the line is "never published" rather than "not currently active".
- **Cross-database references are opaque.** `activity` and `geodata` hold `programme_id` with no
  foreign key across databases (ADR-0001), so this service cannot prove nothing references the
  programme. It relies on the `active` precondition in `activity`, which is checked there on every
  activation — a rule this ADR depends on and states rather than inherits silently.

## Verification

- `apps/core/tests/programmes_flow.rs`:
  - `a_draft_programme_can_be_deleted` — 204, the row is gone, its categories went with it, one
    `programmes.programme_purged` audit row, and a second call is a 404.
  - `a_published_programme_cannot_be_deleted_and_is_told_to_archive` — 409 whose detail contains
    "Archive it", and the programme is still `active` afterwards.
  - `a_policy_version_still_cannot_be_deleted_without_the_purge_setting` — an ordinary `DELETE` is
    still refused by the trigger, and an exemption naming a **different** programme does not unlock
    this one. This is the test that would catch an exemption that quietly became a blanket
    permission.
  - `deleting_a_programme_requires_fresh_authentication` — 403 without `fresh_until`, and nothing
    changed.
- `make verify` → `verify: ok`, with `tools/check_db_schema.py --apply` running the baseline and
  `030_purge_draft.sql` twice against a real PostgreSQL.

## References

- X27 (#64) — the issue this closes.
- ADR-0001 — the opaque cross-database references this ADR depends on.
- ADR-0025 — the `revision` counter, which a purge does not bump: there is no consumer to tell.
