# ADR-0029 — A stuck release is cleared by a watchdog, and it deletes rather than rolls back

**Status:** accepted · 2026-12-02
**Provenance:** directed — the user chose option **A** while working X30 (#67): an in-cluster
CronJob with its own ServiceAccount, rather than a runbook step or a wider-privileged operator.

## Context

A `helm upgrade --wait` that Fleet starts and then abandons leaves a Helm release record in
`pending-upgrade`. Helm's own rule is that one operation at a time may run on a release, so every
later `install`, `upgrade` or `rollback` is refused with

```
another operation (install/upgrade/rollback) is in progress
```

Fleet cannot apply the corrected bundle over an unready workload, the release cannot be moved by
the thing that broke it, and the environment stays wedged until a person runs `helm rollback`.
Measured on **Fleet v0.16.2 with `helm.atomic: true` set** (X19): `atomic` rolls back when *Helm's*
wait expires, and the window that remains is Fleet's own — it gives up before Helm does, or after
Helm has stopped waiting.

`deploy/fleet/README.md` carries the manual recovery, and it works. Three facts made it
insufficient as the *only* mechanism:

1. **The failure recurs on every deploy that crashes a workload.** It is not a one-off; it is the
   shape of every failed upgrade, and each occurrence costs an environment until somebody notices.
2. **Noticing is the scarce part.** The cluster is not watched by anyone at 03:00, and the symptom
   is a bundle that reports `Modified` rather than an alert.
3. **The recovery is three commands with an ordering that matters** — `helm history`, then
   `rollback`, then delete the record if the rollback itself is refused. A runbook whose steps can
   be performed out of order is a runbook that will be.

At the time of writing the only release in the guarded namespace is `myota` itself, so a mechanism
that deletes the wrong record does not corrupt a customer's data — but it can delete the record of
a deploy that is running right now, which leaves Helm unable to finish what it started.

## Decision

**A CronJob in the release namespace runs every ten minutes, finds Helm release records left
`pending-install`, `pending-upgrade` or `pending-rollback` for longer than twenty minutes, and
deletes them.** The chart's default is enabled, dry run, and no ambient permission beyond one
namespace.

- **It deletes, it does not roll back.** A rollback re-applies the previous revision's manifests and
  therefore needs write access to every Deployment, StatefulSet, Service and ConfigMap in the
  namespace. Deleting one Secret needs `delete` on secrets. Removing the record produces the state
  that is wanted anyway: the release is no longer pending, so the next Fleet sync applies the
  corrected bundle — and the corrected bundle is what a person actually wants at that moment, not
  the revision that was already known to be replaced.
- **Twenty minutes, stated as a duration and not a cron expression.** Every bundle sets
  `timeoutSeconds: 900`; a release still pending at twenty minutes is not slow, it is stuck. The
  threshold is `WATCHDOG_MIN_AGE_SECONDS`, a value, so it can be tuned per environment without
  rebuilding the image.
- **Only the newest revision of a release is a candidate.** An older `pending-*` record is history
  that a later revision superseded; deleting it changes nothing and loses the trail. The newest
  revision is chosen by numeric version, not by name — `v10` sorts before `v9` as a string, and
  Helm versions pass ten.
- **A record with no `status` label is skipped.** Helm writes it atomically with the record, so an
  absent status is a record that is mid-write or was not written by Helm. The decision is about a
  state; an unknown state is not a stuck one.
- **Dry run is the default in both places that can set it**: `watchdog.dryRun: true` in the chart's
  values, and an absent `WATCHDOG_DRY_RUN` means dry run in the program. The failure mode of a
  misconfigured watchdog has to be "did nothing". It is flipped to `false` per environment only
  after an acceptance run has shown it clearing a planted record and leaving a young one alone.
- **The permission is named, not implied.** The ServiceAccount gets `get`, `list` and `delete` on
  **every secret in its namespace** — RBAC filters `list` by resource, never by label, so Helm's
  records cannot be singled out. This is a real grant and the cost section says so.
- **In-cluster only.** The program builds its client from the service account (`rest.InClusterConfig`)
  and has no kubeconfig flag. A watchdog that could be pointed at another cluster is one that could
  delete another environment's release records.

## Alternatives

- **A: do nothing; keep the runbook.** Rejected on the three facts above — recurring, unwatched,
  order-sensitive. It stays documented as the path for a release whose *replacement* is also broken,
  because the watchdog would then clear the record of a deploy that should not proceed.
- **B: the watchdog runs `helm rollback`.** Rejected: the RBAC it needs is write on the whole
  namespace, several orders of magnitude wider than `delete` on secrets, to reach a state the next
  Fleet sync overwrites. It also fails in the case that matters most — a rollback is refused by the
  same lock the watchdog exists to clear.
- **C: a validating admission policy or an operator that refuses to persist `pending-*`.** Heavier
  than a CronJob, needs a controller runtime and a second CRD set on a single-node cluster, and it
  cannot repair a record that was already written by the time it was installed. Worth revisiting if
  release records ever move to their own namespace (see the cost).
- **D: the in-cluster CronJob with its own ServiceAccount (chosen).** No new controller, no new CRD,
  one Job every ten minutes, one Secret deleted per stuck release.

## Consequences

- A failed deploy no longer needs a person to be available. The environment heals on the next
  ten-minute tick, and the log line names the release, the revision and the reason.
- The runbook keeps its place for restarts and for the case the watchdog must not touch: a release
  whose replacement is broken would otherwise be cleared every twenty minutes while Fleet retries a
  bundle that cannot become ready.
- `deploy/fleet/README.md` "When a deploy fails" points at the watchdog first, so an operator
  reads "this may already be handled" before reaching for `helm rollback`.

**Cost.** Listing secrets is not scopable to Helm's records in RBAC, so anything running as
`fleet-watchdog` can read every secret in `myota-test` (or `myota`, in production). The mitigations
are the shape of the workload — no network listener, `readOnlyRootFilesystem`, non-root, no
service-account token mounted anywhere else, no shell — and they are mitigations, not a fix. The
fix is a dedicated namespace for release records, or a validating policy, and neither exists here.
**The grant is the reason this decision is recorded rather than assumed**: it is the widest
permission any workload in the chart holds over secrets, and it must not grow. A second namespace
in `watchdog.namespaces` needs a Role written for it, deliberately, in that namespace.

**Cost, if the threshold is wrong.** Too short and the watchdog clears the record of a migration
that is legitimately slow, which destroys Helm's ability to roll it back; too long and the
environment stays wedged for the extra time. Twenty minutes is tied to `timeoutSeconds: 900`, so a
bundle that raises its timeout must raise this too — the value is per environment, beside the
bundle, and not computed from it.

## Verification

- `apps/watchdog/internal/watchdog/plan_test.go` covers the decision: newest revision only, the
  three pending statuses, the age boundary, an unknown status, a name that is not a Helm record, and
  string-versus-numeric version ordering. `go test ./...` in `apps/watchdog`.
- `tools/check_deploy.py` renders the chart and fails when the CronJob's image is not a digest, so
  the watchdog cannot ship as a moving tag.
- `tools/check_fleet_bundles.py` fails when a bundle exists and its values do not enable the
  watchdog, so "the chart has it" cannot become "the environment quietly does not".
- The acceptance run, recorded in X30 (#67): render the CronJob into a scratch namespace, plant a
  `sh.helm.release.v1.probe.v1` secret labelled `owner=helm status=pending-upgrade`, run once in dry
  run (record survives, log says `would clear`), then once in real mode with a raised threshold
  (record survives) and once with `WATCHDOG_MIN_AGE_SECONDS=1` (record gone, one `cleared` line,
  the `deployed` release untouched).
