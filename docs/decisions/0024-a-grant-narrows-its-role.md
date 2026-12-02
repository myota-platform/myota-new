# ADR-0024 — A grant narrows its role; it cannot widen it

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user chose option **A** while working X13 (#35): honour
`account_role.scopes`, delete the narrowing that nothing reads, and file regional review as a
successor with named entry criteria.

## Context

`account_role` carried three columns that read as narrowing controls and did nothing:

- `scopes jsonb NOT NULL DEFAULT '{}'` — never read. `authority.rs` computed an account's scopes
  from `role_definition.scopes` and the grant's `programme_id` alone.
- `jurisdiction_code text` — never read, though it was stored, echoed back in responses and
  illustrated in the contract as `jurisdictionCode: ES-AN`.
- `entity_type_code text` — never read.

`approver_scope` was a fourth: a table keyed `(programme_id, entity_type_code, account_id)` with no
reader and no writer.

The issue's own framing was the reason this could not be closed by deleting all four: narrowing is
a real requirement from the legacy system, and deleting it silently decides that a partial grant
cannot exist. But leaving it was worse — an operator provisions against a control that does not
control anything, which is the same class of dishonesty X11 (#33) closed in the contract.

Two facts shaped the answer, both verified before deciding:

1. **The narrowing has to be per grant, not per account or per role.** The same role granted for
   one programme and for another is two grants; reading the narrowing as a property of the account
   would make "reviewer here, administrator there" inexpressible.
2. **`account_role.scopes` was typed `jsonb` with a default of `'{}'`** — an empty *object*, not
   an empty array — while `role_definition.scopes` next to it is `text[]`. Whatever the column
   meant, the shape said nothing was in it, and a cast to `text[]` would have had to guess.

Regional review (`jurisdiction_code`) could not be honoured in the same change, and for a reason
that is not effort: `entity` in `myota_geo` has **no jurisdiction column and no boundary data**, and
`/internal/authorize` carries neither a jurisdiction nor an entity type. Enforcing it means deciding
how an entity acquires a region, then threading a new field through two services and the contract.
That is a design, not a fix.

## Decision

**`account_role.scopes` narrows its role, and is enforced everywhere an account's scopes are read.
The other two columns and `approver_scope` are removed.**

- **A grant confers `grant.scopes` when it has any, and its role's scopes otherwise.** Empty means
  no narrowing, which is what almost every grant is. Union across open grants, then the programme
  filter — unchanged.
- **A narrowing can only name scopes the role carries.** A grant that named a scope outside its
  role would make the grant a source of permissions rather than a limit on them, so it is a `400`.
  The check is against the role, not against the actor: a scope the role does not have is refused
  even when the actor holds it.
- **The subset rule follows the narrowing.** `granted ⊆ actor_scopes` is evaluated against what the
  grant will actually confer, so granting a narrowed role requires the narrowed set rather than the
  whole role.
- **The predicate is one string**, `authority::CONFERRED_SCOPE_PREDICATE`, used by all three places
  that answer "what does this grant confer": `Authority::scopes` (the decision endpoint),
  `Authority::holds` (the route guard), and `auth::scopes_for` (the token's `scp` claim). This is
  not tidiness. The first draft missed `holds`, and a narrowed grant would have passed every route
  guard while failing every decision — the two disagreeing in the direction that grants.
- **`account_role.scopes` is `text[]`**, the same type as `role_definition.scopes`, because they
  are the same kind of value. `020_narrowing.sql` converts an existing database through a temporary
  column (`ALTER ... USING` cannot contain the subquery that reads a `jsonb` array into `text[]`),
  guarded on "the column is still `jsonb`" so the runner's apply-twice property holds.
- **`jurisdiction_code`, `entity_type_code` and `approver_scope` are gone** from the baseline, from
  the contract (`RoleGrant`, `RoleGrantRequest`), from the grant handler, from the audit payload,
  and from the database by `020_narrowing.sql`.
- **`jurisdiction` the table stays.** It is reference data, not a control: empty, unread, and the
  first thing the successor needs is a code to name. Deleting it would remove the shape without
  saving anything an empty table costs.

## Alternatives

- **Honour both axes now** (X13's option B). Rejected for this issue: `entity` has no jurisdiction,
  and the decision question cannot carry one. It is a design with its own first decision, not a
  column to switch on.
- **Drop `scopes` too and say authority is role-wide plus programme.** Rejected: it decides by
  omission that a partial grant cannot exist, which the issue named as the wrong way to settle it.
- **Keep `jurisdiction_code` stored and unenforced.** Rejected outright by the issue: that is the
  defect, not a mitigation for it.
- **Narrow at read time from `role_definition` without touching the schema.** Rejected: there would
  be nothing to narrow *by*; the narrowing is data about one grant.
- **Allow two open grants of one role for one programme with different narrowings.** Rejected: the
  union of the two is the only thing the evaluation can express, so the second grant would be
  redundant and its revocation would silently change the first. To change a narrowing, revoke and
  grant again; the conflict is explicit and named in the contract.

## Consequences

Gains:

- A grant can confer exactly what it says, which is what made the remaining three dead columns
  indefensible.
- One predicate, three call sites: the decision endpoint, the route guard and the token claim
  cannot disagree.
- `account_role` and `role_definition` now use one type for "a list of scopes", so comparing them
  needs no cast and no interpretation of an empty object.

**Cost**

- **A narrowing is settable from the console, and the one trap is closed there.** *Superseded
  within this ADR by A15 (#56):* the grant form used to send only `roleCode` and `programmeId`, so
  a partial grant needed the API. It now lists the role's scopes as a `<fieldset>` of checkboxes,
  **all ticked by default** — the default has to be the role in full, because a checklist that
  started empty would grant nothing and look successful. Two rules keep the form honest:
  it omits `scopes` entirely when the grant is unnarrowed (so an unnarrowed grant stays unnarrowed
  rather than carrying a list that happens to be complete today), and it **refuses to submit an
  all-unticked checklist**, because the API reads `scopes: []` as "the role in full" — an empty
  list would have granted every scope while looking like none. The grant list shows the narrowing
  (`programme_admin · only geodata.review`) so an operator can see why an account is refused
  something its role appears to confer.
- **A token's `scp` claim is the union across all programmes.** Narrowing is per grant and per
  programme, and a token carries one list, so a grant narrowed for programme A still contributes
  its scopes to a token that is then used against programme B. The decision endpoint narrows by
  programme on every call, and the route guard consults the database, so the token is an upper
  bound rather than an answer. This was already true of programme scope before this decision.
- **`020_narrowing.sql` cannot be rolled back by the chart.** A downgrade past it leaves the
  `text[]` column in place, which the older binary — expecting `jsonb` — would fail to write.
  Downgrades across a reshaping migration were already unsupported; this makes the boundary
  explicit.
- **Regional review is not available**, exactly as before, but now it is absent rather than
  silently ignored. X25 (#55) carries it with four entry criteria.

## Verification

- `apps/core/tests/authority_flow.rs`:
  - `a_narrowed_grant_confers_only_the_scopes_it_names` — `programme_admin` narrowed to
    `geodata.review` withholds `programmes.manage`, `geodata.import` and `awards.manage` from the
    scopes endpoint, from `/internal/authorize`, and from `Authority::holds`.
  - `the_same_role_granted_twice_with_different_narrowings_unions_per_programme` — the acceptance
    criterion the issue named: the same role, narrowed for one programme and full for another,
    answers differently per programme.
  - `a_grant_cannot_invent_a_scope_the_role_does_not_carry` — `programme_reviewer` with
    `programmes.manage` is a `400`, and no grant row is written.
  - `a_narrowed_grant_mints_a_token_with_only_the_narrowed_scopes` — an account whose only grant is
    narrowed receives a token whose `scp` claim is exactly `["geodata.review"]`.
- `tools/check_db_schema.py --check` → `OK: 53 table(s) across 3 database(s)`; `--apply` on a
  PostgreSQL → `myota_core: 5 migration(s) applied twice`.
- `make verify` → `verify: ok`.

## References

- X13 (#35) — the issue this closes.
- X25 (#55) — regional review, with the entry criteria this ADR names.
- A15 (#56) — the console control for narrowing, which this ADR names as a cost.
- ADR-0001 — why identity and programmes share one database; amended to drop the
  `approver_scope` example.
