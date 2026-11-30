# ADR-0014 — Programme rules are a composed catalogue, not free-form JSON

**Status:** accepted · 2026-11-30
**Provenance:** directed — chunk A11's brief asks for a composable rule set derived from
POTA and similar programmes; the rule vocabulary, the shape and the validation points are
chosen here.

## Context

A programme's policy was `programme_policy_draft.rules`, a `jsonb` object typed into a
textarea. Nothing validated it beyond "is it an object". Three failures followed:

1. **A rule nobody validates is a comment.** `{ "minimumQsoDistanceKm": 0 }` and
   `{ "min_distance": 0 }` were both accepted, and neither is read by any code. A reviewer
   approving JSON is approving prose.
2. **A typo is invisible.** `{ "duplicateWindowDay": 1 }` publishes, and the duplicate
   window is silently infinite — the opposite of what the author meant.
3. **The same rule is spelled differently in every programme.** This is the defect A9
   removed for categories: `core` and `geodata` join on a code, so the code had to be
   defined once. A policy has the same problem one level up.

The reference programmes — POTA, SOTA, WWFF — publish few, named, parameterised rules: a
minimum contact count, a time window, a repeat-contact window, an activation zone, band and
mode restrictions. The platform hosts "POTA and similar programmes", so those rules have to
exist as **things** that can be composed, validated and eventually evaluated.

## Decision

**A policy is an ordered list of rule ids from a closed catalogue, each with typed
parameters.**

```json
{
  "items": [
    { "rule": "activation.minimum_qsos", "params": { "count": 10 } },
    { "rule": "activation.utc_day_window" },
    { "rule": "qso.duplicate_window_days", "params": { "days": 1 } }
  ]
}
```

- **The catalogue is code**, in `apps/core/src/programme_rules.rs`: id, group, label,
  description, provenance, typed parameter specifications with defaults and ranges, and
  exclusions. Adding a rule is a change with a test in one commit — the same reasoning as
  the role catalogue, and the opposite of a row somebody inserts.
- **It is served** at `GET /v1/admin/programme-rules`, so the console's composer carries no
  rule names, bounds or band lists of its own.
- **A policy needs at least one rule.** A programme with no rules accepts every activation,
  which makes its awards mean nothing.
- **A rule appears once**, and two rules the catalogue marks as contradictory cannot both
  be set — `activation.utc_day_window` with `activation.max_duration_hours`, and
  `activation.one_entity_at_a_time` with `activation.multi_entity_allowed`. The pair is
  refused, not silently resolved.
- **Validation runs where a policy is written and where it is frozen**: draft creation,
  correction, submission and publication. The second pair matters because a draft row can
  outlive a change to the catalogue; publishing is the last moment before the rules become
  immutable history.
- **Published versions are not migrated.** A version published before this decision keeps
  whatever shape it was published with, because it is the basis an award was evaluated
  under. The console renders such a version as raw JSON and says why.

## Alternatives

- **Keep free-form JSON and validate against a JSON Schema.** Moves the problem: a schema
  can require `min_distance` to be a number, not to mean anything. It also leaves the
  vocabulary open, so two programmes still spell one rule two ways.
- **Store the catalogue in a table.** Configuration a deployment can drift from the code
  that enforces it; a rule row with no behaviour is exactly the failure this decision is
  about. The role catalogue was decided the same way.
- **A per-programme free-text "notes" field beside the composition.** Attractive and
  rejected: a note is where an unenforceable rule goes to be mistaken for a rule. Prose
  about a programme belongs in its content pages, which are versioned separately.
- **Validate only on write.** Cheaper, and leaves every existing draft able to become an
  immutable version that nothing can evaluate. Rejected once the cost of the extra check —
  one function call — was clear.

## Consequences

- A rule can only be added by a code change. That is the point: the catalogue is the set of
  rules the platform can actually enforce or score.
- The scoring group is recorded and rendered but not yet consumed — award evaluation is P6.
  Each scoring rule's description says so, so nobody has to discover it.
- Parameter values are still typed (a number, a ticked band), which is correct: §18's
  "never typed" rule is about keys, and a number is a value.
- The composer must be fed by the endpoint, so the catalogue read is on the admin's critical
  path for authoring. It is a read of static data, cached by nothing and cheap.

**Cost.** Adding a rule now needs a Rust change, a contract example, a console test and a
deploy, where a JSON convention needed nothing — and that is the trade being taken: the
cheap version is the one that accepted two spellings of one rule and enforced neither. The
policy editor also stops being a textarea somebody can paste into, which will be felt by
anyone who has a working policy in a file; the composer starts from the catalogue defaults
and a pasted object is refused with the shape it wants.

## Verification

- `apps/core/src/programme_rules.rs` unit tests: the catalogue is unique, every rule
  validates with its own defaults, every exclusion names a rule that exists, and each
  refusal class (unknown rule, duplicate, exclusion, unknown parameter, out-of-range value,
  fractional integer, unknown band, empty list, unknown top-level key) has a test.
- `apps/core/tests/programmes_flow.rs`: a composed policy goes draft → submit → approve →
  publish and the public read returns the composition; a draft written before the catalogue
  is refused at submit and stays a draft.
- `web/admin`: `programmeRules.test.js` and `RuleComposer.test.js` hold what a composer may
  offer, what the request body is, and how a stored policy reads.
- `make verify` includes all of it.
