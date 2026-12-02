# ADR-0018 — An award is computed from the log; a certificate is a record in object storage

**Status:** accepted · 2026-11-27
**Provenance:** proposed — chosen while implementing chunk P6 (issue #21). The brief asks for
"definitions by an administrator, progress computed for each participant, issued when
satisfied", and leaves three things open: what a rule may say, who approves an award, and what
an issuance actually is. They are decided here.

## Context

Three shapes were possible, and the legacy system had tried a fourth.

1. **A rule table.** Each condition normalised into rows — the legacy system's four tables
   describing one rule. It makes a rule queryable and makes every new rule a migration.
2. **Free-form JSON, evaluated somehow.** No validation, so a typo is an award that never
   fires — the defect A11 removed from programme policy, one level down.
3. **A closed vocabulary in code**, validated where a definition is written and walked where a
   log is evaluated. The same shape `core`'s programme rules settled on (ADR-0014).

And separately: **who approves?** The brief says "issued when satisfied", and the contract has
a `requested → approved → issued` lifecycle in `award_request.status`, which implies a human.

## Decision

**A definition's rules are a small tree over a fixed vocabulary; evaluation is a job; a
satisfied request issues immediately; the certificate is an SVG in the records bucket.**

- **The vocabulary is closed:** `at_least {count, of}` over seven metrics (`closed_activations`,
  `qso_count`, `distinct_entities`, `distinct_callsigns`, `distinct_bands`, `distinct_modes`,
  `total_points`), plus `all` and `any` for composition. A definition naming anything else is
  refused with `400` when it is written. The contract's own example
  (`{"type":"at_least","count":25,"of":{"type":"distinct_entities"}}`) is a test.
- **Progress is materialised and evaluated by a job.** `award_progress` is keyed on
  `(award_id, account_id)` and written with an upsert, so a re-run updates a row rather than
  adding one — the acceptance criterion, and the property that makes a retried job safe.
- **Closing an activation writes one `award.evaluate` job** for `(account, programme)` in the
  same transaction as the closure. One job per programme, not per award: evaluation reads the
  log once and updates every active award.
- **There is no approver between "satisfied" and "issued".** The conditions are a computation
  over the participant's own log; "approved" and "satisfied" are the same fact, and a human in
  that path would be approving arithmetic. `award_request` is still written, with
  `status = 'issued'` and the decision note, because it is the record of the ask.
  **Carried to its conclusion in ADR-0036:** the four `/v1/admin/award-requests*` operations —
  list, approve, issue, reject — were declared and never routed, and they were **removed**
  rather than implemented. A queue over states nothing writes would be provably always empty;
  `requested`, `approved` and `rejected` stay in the table's `CHECK` as history and are
  documented as unreachable.
- **The certificate is an SVG in the records bucket**, keyed `awards/<account>/<issuance>-<random>.svg`,
  and downloaded through a presigned GET valid for ten minutes. SVG rather than PDF: no font to
  embed, no generator library, printable, and reviewable as text. Every interpolated value is
  XML-escaped — an award name is typed by an administrator and a callsign by a participant.
- **Counts come from closed activations only.** A running activation can still change, and an
  award that flickered while somebody was on a hill would be worse than one that arrives when
  the log is finished.

## Alternatives

- **A rule table** — rejected: every new condition becomes a migration, and the legacy system
  is the evidence.
- **Free-form JSON** — rejected: a misspelled metric would be an award that quietly never
  fires. The vocabularies at both levels (`core`'s programme rules, this one) are closed for
  the same reason.
- **Evaluation inside the close request** — rejected: the close would take as long as the
  busiest award in the programme, in a request a person is waiting on.
- **Evaluation on read** — rejected: a GET that runs a rule engine is a page load that becomes
  a transaction, and the contract says so.
- **A PDF certificate** — rejected: a generator, an embedded font and a binary nobody can diff,
  for a document that says one sentence.
- **An approver** — rejected as above; if a programme ever wants one, it is a new state in
  `award_request`, not a change to evaluation.
- **A public certificate URL with a long expiry** — rejected: the URL is the only thing between
  a certificate and anyone who sees the link, so it is short-lived and the key is random.

## Consequences

Gains:

- A definition either validates or is refused, and the refusal names the metrics that exist.
- Re-running evaluation cannot duplicate progress, by construction rather than by care.
- A certificate download cannot be guessed from an award id or an account id, and a copied URL
  is worthless in ten minutes.

**Cost**

- **A second evaluation path to keep honest.** The job evaluates on close; a request evaluates
  again before issuing, because between the two an activation may have been corrected. Two
  callers of one function, and a test that exercises both.
- **One job per closure, for every account that ever closes an activation** — including the
  accounts that hold no award. The job is cheap when there is nothing to evaluate, and the
  alternative is a queue that knows which programmes have awards, which is a second source of
  truth about definitions.
- **The vocabulary will grow, and each addition is a code change plus a migration-free deploy.**
  That is the trade for validation: a rule cannot arrive without a test.
- **`award_request.status` carries a lifecycle the product does not use** (`requested`,
  `approved`, `rejected`). The states exist for a future approver; today every row is `issued`.
- **No notification.** `activity.award.issued.v1` is published into the outbox and nothing
  consumes it: `core` has no event feed (X21, #47). The issue asked for a ledger notification;
  the event is what the ledger would be written from, and the consumer does not exist.

## Verification

- `apps/activity/internal/awards`: the contract's example validates; nested `all` reports every
  unmet leaf; a misspelled metric is refused; the certificate is well-formed XML and escapes an
  ampersand.
- `apps/activity/tests/awards_test.go`: `TestReRunningEvaluationDoesNotDuplicateProgressRows`,
  `TestAnAwardWithAnUnmetConditionCannotBeRequested` (409, `#award-not-satisfied`, with the
  numbers), `TestASatisfiedAwardIsIssuedWithACertificateThatExpires` (object written, event
  published, URL expires, a stranger's issuance is 404), and the two definition refusals.
- `apps/activity/internal/s3`: the published AWS SigV4 example reproduces its signature, a
  presigned URL carries an expiry and clamps to seven days, and two secrets give two signatures.
