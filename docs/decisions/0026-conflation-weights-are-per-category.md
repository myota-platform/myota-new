# ADR-0026 — Conflation weights are per category, with a per-programme override

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user chose option **C** while working X18 (#42): per category,
platform-wide default, rather than per programme (A) or documented constants (B).

## Context

`geodata` scores a proposed duplicate as `0.5·name + 0.4·distance + 0.1·type`, and every
`conflation_candidate.reason` recorded those numbers so a score was reproducible. The design
document said the weights belong to the **programme's policy**, with the justification that
"same name" means different things for a lighthouse and a mountain range.

Three routes were on the table, and the first two are the ones the issue named:

1. **Per programme, from the published policy.** Needs `geodata` to hold a projection of
   `core`'s policy versions. But `core`'s policy catalogue is a **closed vocabulary of award
   rules** — `activation.minimum_qsos`, `qso.duplicate_window_days`, and a rule catalogue
   validates the ids and their parameters. A conflation weight is not an award rule; core
   would have to accept an opaque blob it cannot check, which is the opposite of what the
   catalogue is for. And delivery means either putting the weight in an event payload that
   every consumer receives, or a synchronous read of `core` on the import path.
2. **Platform-wide constants, documented.** Loses the distinction the design named, and the
   design's justification is sound.
3. **Per category, with a per-programme override.** Chosen.

The reason 3 is not a compromise: the sentence that motivated the issue is about the **kind of
place** — a lighthouse's name is not a mountain's — not about the programme. Two programmes
that both accept `summit` want the same summit weights. The programme axis is the rare case,
which is why it is an override rather than the primary key.

## Decision

**`conflation_weight` holds `(programme_id NULL, category_code)` → three weights, resolved
most-specific-first, and it lives in `myota_geo`.**

- **Resolution**: a row for this programme and category, then a row for the category applying
  to every programme, then the built-in constants. One query, `ORDER BY (programme_id IS NULL)
  ASC LIMIT 1` — "most specific first" is a sort order, not three round trips.
- **The weights must sum to 1.** The score is a weighted average and `CONFLATION_THRESHOLD`
  was chosen against a score in `[0, 1]`; weights summing to 1.4 would let every candidate
  clear the threshold and turn the review queue into a rubber stamp — silently, because the
  scores would still look like scores. Enforced by a `CHECK` in the table and by a `400` in
  the endpoint, because a constraint violation is a 500 and this is a caller's mistake.
- **Every `reason` records `weightsFrom`** — `programmeCategory`, `category` or `default`.
  A score has to stay explainable after a retune; recording the numbers without recording
  where they came from answers "what does 0.62 mean" and not "why is this 0.62 now".
- **The weights live in `geodata`, not `core`.** They are a property of this algorithm, keyed
  by a concept (`category_code`) that already crosses the boundary as an opaque code. Core
  keeps owning the catalogue; geodata owns the tuning. A weight in core would be a rule core
  cannot validate.
- **Three operations, not a table**: `GET`, `PUT` and `DELETE` under
  `/v1/admin/conflation-weights`, behind the administrator surface. A configuration table
  with no writer is the defect X13 closed three of — a control that reads as a control and
  does nothing.

## Alternatives

- **Per programme, from the policy** (option 1). Rejected: it puts a geodata concept in
  core's award-rule vocabulary, and delivery needs either a bigger event payload for every
  consumer or a new synchronous call on the import path.
- **Constants, documented** (option 2). Rejected: the lighthouse-versus-mountain argument is
  correct, and a constant says it is not.
- **Weights on `category` in `core`, delivered by an event.** Rejected: same objection as
  option 1, one table further away.
- **A free-form formula** (`expression: "0.5*name + 0.4*dist"`). Rejected: it is an
  evaluator, a sandbox and a new failure mode, for three numbers.
- **Validate the sum in the handler only, not the table.** Rejected: the constraint is what
  makes a `psql` session subject to the same rule as the API.

## Consequences

Gains:

- The distinction the design named is expressible: a lighthouse can weight category agreement
  and a summit distance, without a new service dependency.
- A weight set is a row with an `updated_at`, so "when did the review queue get noisier" has
  an answer.
- The recorded `weightsFrom` makes a retune explainable rather than mysterious.

**Cost**

- **Per programme requires a row per programme.** Two programmes that want different summit
  weights need two rows, not one policy. That is the price of the simpler delivery path, and
  it is a row, not a code change.
- **The catalogue is checked against a five-minute cache.** A weight for a category that was
  retired moments ago is accepted if the cache has not expired. The window is bounded by the
  same TTL as every other category validation, and a weight for a retired category simply
  never applies.
- **`NULLS NOT DISTINCT` needs PostgreSQL 15 or later.** The cluster and CI are on 16; an
  older server would refuse the index rather than silently allowing two "every programme"
  rows, which is the right failure.
- **A retune does not rescore existing candidates.** The score and the weights that produced
  it are frozen in the row, which is the point — but it means an operator who retunes and
  expects the review queue to re-sort will be disappointed. Rescoring is a re-run.

## Verification

- `apps/geodata/tests/conflation_weights_flow.rs`:
  - `the_most_specific_weight_row_answers` — default → category → programme override, and a
    different programme still gets the category default.
  - `a_categorys_weights_change_the_score_a_candidate_is_recorded_with` — the issue's
    acceptance criterion: the same fixture against the same data scores `1.0` under
    name-only weights and less under distance-only, and `weightsFrom` names the row.
  - `an_unconfigured_category_records_the_built_in_weights`.
  - `weights_that_are_not_a_weighted_average_are_refused`, `a_weight_for_an_unknown_category_is_refused`,
    `an_administrator_can_set_read_and_remove_the_weights_for_a_category`, and
    `the_weights_surface_is_administrator_only`.
- Unit tests in `apps/geodata/src/http/weights.rs` for the three validation rules.
- `make verify` → `verify: ok`; `check_contract_routes.py` counts the three new operations as
  routed.

## References

- X18 (#42) — the issue this closes.
- `docs/architecture/geodata-imports.md` — the conflation section this amends.
- ADR-0014 — the policy rule catalogue whose closedness is the reason the weights are not in it.
