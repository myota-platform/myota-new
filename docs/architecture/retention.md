# Retention

Every table that only ever grows, and the job that keeps it from growing forever.

`core prune` runs nightly as a `CronJob` (`deploy/myota/templates/cronjob-prune.yaml`) and
deletes in batches of a thousand rows. The rules below are the contract; `apps/core/src/prune.rs`
is the SQL. The other two services have no prune mode yet — their tables are append-only imports
and activations, which are the product rather than its exhaust, and `ops.outbox_event` is trimmed
by whichever service runs the job against its own database.

## Why a CronJob and not a timer in the worker

The worker may have zero replicas. A schedule inside a process that can be scaled to nothing is a
schedule that silently stops, and the failure is invisible until a disk fills. A `CronJob` is a
manifest: an operator reads it, `kubectl get jobs` shows whether it ran, and a failed run is a
failed Job.

`concurrencyPolicy: Forbid` because two prunes racing delete the same rows and one reports zero,
which looks like a table that had nothing to prune.

## What is kept

| Table | Deleted when | Kept |
| --- | --- | --- |
| `notification` (`delivered`, `suppressed`) | older than 90 days **and** outside the account's newest 20 | 20 per account, whatever their age; `queued` and `sending` always |
| `notification` (`dead`) | older than 180 days | twice as long as the above, because a failed delivery is what gets asked about |
| `notification_delivery_attempt` | with its notification (`ON DELETE CASCADE`) | — |
| `verification_token` | used, or expired more than 7 days ago | an expired-but-recent token still works, so a person who clicks a link late is not punished |
| `login_rate_limit` | window opened more than an hour ago | the live window; the length is the API's configuration, and deleting a live counter hands out a fresh allowance |
| `ops.outbox_event` | published, older than 7 days, below the ack floor, and outside the newest 1 000 | anything unpublished, and anything a consumer has not acknowledged |

The **newest twenty per account** is the rule that is easy to omit and wrong to omit: "older than
ninety days" alone erases the only message a quiet account ever received. *Old* is not the same as
*done with*.

## The outbox is trimmed by the library, not here

`myota_ops::Store::trim` implements the two independent bounds that make trimming safe: an age
ceiling, and a floor set by the lowest acknowledged cursor across live consumers. Writing that
predicate a second time in `prune.rs` is how the two copies disagree, and the disagreement would be
in the direction that discards events a consumer still needs.

With no consumer having acknowledged anything, the floor is zero and **nothing is trimmed**. That is
correct: a relay that has not run yet has delivered nothing, so no event is history.

## What this costs

- **A prune that falls behind is a slow prune, not a wrong one.** Each table is limited to 100
  batches per run (100 000 rows). A run that hits the cap logs a warning; the fix is a shorter
  retention or a smaller batch, not a bigger cap.
- **Retention is not configurable from the chart yet.** The bounds are `Retention::default()` in
  the binary, and the values file only turns the CronJob on and sets its schedule. An environment
  with a small disk that needs tighter retention needs a code change, which is deliberate for now:
  a per-environment retention nobody reviews is a silent data-loss setting. When it becomes
  necessary, the switch belongs in the chart with the numbers documented here.
- **The `CronJob` mounts the core environment**, including the MFA key and the signing seed, which
  the prune does not use. Narrowing that to the database credential alone is worth doing when the
  secret layout next changes; a maintenance job that holds keys it does not need is a wider blast
  radius than it has to be.
