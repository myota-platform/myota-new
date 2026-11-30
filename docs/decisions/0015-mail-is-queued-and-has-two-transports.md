# ADR-0015 — Mail is queued, delivered by a worker, and has two transports with different reach

**Status:** accepted · 2026-11-27
**Provenance:** proposed — chosen while implementing chunk P1 (issue #16). The issue's brief
says "the email service for registration and activation, password recovery and email changes"
is missing and does not name a transport; the worker split, the ledger, the retry accounting
and the `maildrop` transport are chosen here.

## Context

P1 had to build the account-lifecycle mail, and the environment it lands in has two awkward
facts:

1. **There is no SMTP relay on this cluster.** `kubectl get pods -A | grep -i mail` is empty,
   and there is no plan to run one. A design that only speaks SMTP cannot be exercised in the
   environment every change is deployed to, so its guarantees would be tested by reading.
2. **The API is horizontally scalable** (ADR-0005). Any replica answers any request, and a
   handler that sends mail inline would (a) hold a request open on a third-party socket,
   (b) fail an account's creation because a relay was briefly down, and (c) put the retry
   policy in N places.

The old system had this shape — `email-worker` plus an email tables cluster — but without a
single ledger, so "did this message go?" was a question you answered by grepping logs.

## Decision

**A handler writes the notification and the send job in the domain transaction; one worker
process delivers; the transport is one of two, and the weaker one is refused in production.**

- **`notification` is the ledger, `ops.job` is the queue.** `queue_email` inserts both on the
  caller's transaction. The token and the email commit together, so a failed send leaves a
  resend that works and a rolled-back registration leaves no message.
- **`core worker` is a second Deployment from the same image** (`core-worker`), not a sidecar
  and not a thread. The API scales with requests, the worker with the queue; the job table's
  lease (`FOR UPDATE SKIP LOCKED`, 300 s) makes a second replica safe rather than necessary.
- **Retry accounting lives in one place.** A transient failure (4xx, timeout, refused socket)
  puts the notification back to `queued`, records the attempt, and *fails the job* so the
  job's own backoff decides when the next try happens. A permanent failure (5xx, malformed
  address) marks it `dead`, and the job is **completed**, because giving up is the work.
  After 8 attempts the row is `dead` and the job dead-letters.
- **Templates are ids in code** (`apps/core/src/email.rs`), allowlisted at queue time. A
  caller that could pass body text could send mail from the platform's domain.
- **Two transports, `smtp` and `maildrop`.** `maildrop` writes a rendered `.eml` per message
  into `CORE_MAIL_DIR` and reports it delivered. It is refused by `Config` when
  `CORE_ENVIRONMENT=production` and again by `Worker::from_config`, and the chart mounts its
  directory as an `emptyDir` so nothing outlives the pod.
- **Secrets and configuration stay separate** (ADR-0003, AGENTS §8). The relay's host, port,
  TLS mode, and sender are chart values; `username` and `password` come from
  `myota-core-smtp`, a SOPS-applied Secret, and are `optional` because a relay on the cluster
  network may accept mail without a credential. `CORE_SMTP_USERNAME` without
  `CORE_SMTP_PASSWORD` is a configuration error, not a default.

## Alternatives

- **Send inline from the handler.** Simplest, and rejected on three counts: the request
  lifetime becomes the relay's, a relay outage becomes an outage of registration, and the
  retry policy would exist once per handler.
- **A sidecar container in the API pod.** Two processes with one lifecycle is worse than two
  Deployments with one image: the sidecar cannot be scaled independently, and a restart of
  the API would interrupt sends that had nothing to do with it.
- **A broker (NATS, Redis, RabbitMQ).** ADR-0004 removed the broker and this does not need
  one: the job is written in the same transaction as the notification, which a broker cannot
  do without an outbox — that is, without this table anyway.
- **SMTP only, and test by reading the code.** Rejected: an unexercised flow is an untested
  flow, and P1's guarantees are exactly the kind that pass review and fail in production.
- **`maildrop` everywhere, including production.** Rejected by construction: a transport that
  writes to a file and reports success is a way to have every verification email silently go
  nowhere on the one environment where it matters.
- **A third-party transactional mail API.** Reasonable eventually, and not a decision this
  chunk needed: SMTP covers it, and adding a vendor would add a credential, a webhook and a
  second failure mode before there is a sending domain.

## Consequences

**Gains**

- Registration, recovery and address change can be exercised end to end in `myota-test`:
  the test reads the `.eml` the worker wrote and clicks the link a person would click.
- One ledger answers "was this message sent, how many times, and what did the transport say",
  including the transport's own message id, so a bounce can be correlated later.
- The API has no mail code path that can block a request.

**Cost**

- **A second Deployment to operate**, with its own image pin, resources and rollout. It has no
  probes by design: a worker that cannot reach the database logs and retries, and a liveness
  probe that is really a dependency check turns a blip into a crash loop.
- **`maildrop` is a test-only transport whose messages vanish with the pod.** A test that
  wants to read one has to do it while the pod lives, and an operator debugging the test
  environment has to `kubectl exec` rather than open a mailbox.
- **Permanent-versus-transient is inferred from the SMTP reply.** A relay that answers 550
  for something transient will dead-letter a message that a retry would have delivered; the
  ledger records the reason so it is diagnosable, not invisible.
- **The ledger grows without bound** until a retention job exists. Nothing prunes delivered
  notifications today.

## Verification

- `apps/core/tests/participant_auth_flow.rs` drives the real worker with the `maildrop`
  transport and asserts the ledger, the suppression path and every token guarantee.
- `Config::from_lookup` unit tests cover `maildrop` in production, `smtp` without a host, a
  username without a password, and `tls=none` for a public host.
- `helm template deploy/myota -f deploy/fleet/myota-test/values.yaml` renders `core-worker`
  with `CORE_MAIL_TRANSPORT=maildrop`, a `CORE_MAIL_DIR` volumeMount and an `emptyDir`.
- `tools/check_deploy.py` renders the chart and fails on a workload that names a database
  host directly or a pooler that skips its settings; `core-worker` is covered by the same
  render.
- In a live environment: register, then
  `kubectl -n myota-test exec deploy/core-worker -- ls /var/lib/myota/maildrop`, and the
  message is there with a `maildrop:` provider id in `notification`.
