# ADR-0038 — The relay's settings are a ConfigMap and its password is a Secret

**Status:** accepted · 2026-12-02
**Provenance:** directed — the operator asked for *"a config map for the outgoing server, username,
port, ssl, etc and a secret for the password"*, so that validation emails can be sent. The split is
theirs; what this record adds is why it is the right one, how it is enforced, and where the sender
limitation comes from.

## Context

The platform could render and queue every account email and send none. The test environment ran
`maildrop`, which writes `.eml` files and reports them delivered — enough to exercise render, queue,
claim and attempt, and not enough to prove the one step that decides whether a person receives the
link. The binary refuses that transport in production for exactly that reason.

A working relay was on the network the whole time: `mail.spainip.es:587`, STARTTLS, the mailcow
instance this server already runs for `ham-bbs`. Three facts shaped the change:

1. **The chart wanted a credential for a username.** It read *both* `username` and `password` from
   the `myota-core-smtp` Secret, so the only way to configure a relay was to put a mailbox in a
   credential store — and a username is not a credential. It appears in the relay's logs, it is
   reviewed in a diff, and changing it rotates nothing.
2. **The settings were inline in the Deployment.** Eight `CORE_SMTP_*` values in a container spec
   is a place nobody reads and nothing diffs; a second environment's relay is a second copy.
3. **An anonymous relay is a real environment.** A relay on a private network may accept mail
   without authenticating, and the binary refuses the other shape — a username with no password.
   The chart has to be able to render "no credential at all" or that environment cannot be built.

## Decision

**`myota-core-smtp` is a ConfigMap of the relay's settings and a Secret with exactly one key,
`password`; the workloads read the first with `envFrom` and the second with one `secretKeyRef`.**

- **The ConfigMap carries** the transport, sender and display name, host, port, TLS mode, plaintext
  permission, and the **username**. It is rendered from `services.core.mail` by
  `deploy/myota/templates/configmap-smtp.yaml`, so a new relay is a reviewable diff.
- **The Secret carries `password`, and nothing else.** It is applied by hand from
  `deploy/myota/secrets/` (ADR-0003) and never committed; the chart renders no Secret at all, which
  `tools/check_deploy.py` already enforced and `tools/check_smtp.py` now repeats for this case.
- **The password is referenced only when a username is configured.** An empty username means "this
  relay does not authenticate": the ConfigMap omits `CORE_SMTP_USERNAME` and the Deployment renders
  no `CORE_SMTP_PASSWORD`. Rendering the password anyway would leave the binary with the one
  combination it refuses at startup.
- **`tools/check_smtp.py` reads the rendered chart**, not the values, and fails on five things: a
  password in a ConfigMap, a setting repeated inline in a Deployment, a username with no password,
  a credential on an anonymous relay, and any SMTP value when the transport is not `smtp`. Each was
  proven by injecting the fault.
- **The SMTP conversation is tested against a scripted server on a real socket.** The client is
  hand-written (ADR-0015's reason: `lettre` needs a newer toolchain), and until this change no test
  spoke to a server that offers `STARTTLS` — which is how a branch that never sent `STARTTLS`
  survived.
- **The test environment sends through the relay**, as `bbs@ea7klk.es`. That sender is a
  limitation of the relay, not a choice: mailcow refuses a `From:` the authenticated account does
  not own (`553 5.7.1 … Sender address rejected: not owned`). A `myota@ea7klk.es` mailbox is the
  fix, and it is a mailcow-side change; when it exists, two ConfigMap values change and nothing
  else.

## Alternatives

- **One Secret for both the username and the password.** It is what the chart did. Rejected: it
  makes a reviewable setting into a credential, and it means the relay cannot be inspected without
  decrypting something.
- **Everything inline in the Deployment.** Rejected: no diff surface, and a second environment
  carries a second copy of eight values.
- **A Sealed Secret for the password.** Sealed Secrets is explicitly out of this design (ADR-0003
  and the reason recorded there: recovery depends on a resource inside the blast radius), and the
  cluster is being rid of it.
- **An in-cluster relay** (`docker-mailserver` or a postfix sidecar). It would own a domain, a PTR,
  DKIM keys and a queue — a second mail system beside the one the server already runs, for one
  mailbox. Rejected; the existing relay is the right dependency.
- **Keeping `maildrop` for test.** Rejected by the operator's request and by the point of the
  change: a flow whose mail is written to a file proves the pipeline and not the delivery.

## Consequences

- A registration on the test environment now produces a real email, and the account can be
  activated by following it. Measured: registered 19:25:47, `delivered` 19:25:49 with the relay's
  queue id, token redeemed, `status: active`.
- A new relay, a new sender or a TLS change is a pull request against one ConfigMap; a rotated
  password is one hand-applied Secret.
- An environment with no relay renders neither object, so nothing about it changed.

**Cost.** Two objects to change instead of one when a relay needs a *new* credential: the Secret
and, if the mailbox differs, the ConfigMap. That is the price of the split and it is paid rarely.

**Cost, and the three defects this found.** Running one real send through the relay failed
immediately, and every test had passed:

- the `STARTTLS` branch read the `220` reply to a command it never sent, so the client blocked
  until the socket's read timeout fired (`transient: reading a reply: Resource temporarily
  unavailable`);
- `provider_id` was the enhanced status code (`2.0.0`) rather than the queue id a bounce cites —
  and the existing test asserted `2.0.0`, encoding the bug its own comment contradicted;
- a retry could write `attempts = 9` against a schema `CHECK` bound of 8, turning a retrying job
  into a database error.

All three are fixed with tests that would have caught them: a scripted SMTP server on a real
socket, two conversation tests that hold the client to the request/response order, and a bound on
the attempt number. **The lesson is the ADR's real content**: a client with no server in its tests
is a client with no evidence.

## Verification

- `apps/core/src/mail.rs` — `the_client_sends_starttls_before_it_expects_the_go_ahead` (the server
  records `STARTTLS` arriving after `EHLO`; a `454` refusal is reported),
  `a_plain_relay_receives_the_whole_conversation` (commands in order, body dot-stuffed, terminator
  last, queue id parsed), `the_queue_id_is_read_from_each_shape_a_relay_uses`.
- `apps/core/src/notifications.rs` — `an_attempt_number_cannot_exceed_the_ceiling_the_schema_enforces`.
- `tools/check_smtp.py` — five rules, each proven by injection; in `make checks-deploy` and the
  `deploy` workflow's `chart` job.
- End to end on the deployed test environment: registration → `account-verify.v1` `delivered` with
  provider id `5B35C7CFB2` → the message fetched from the mailbox over IMAP → token redeemed →
  `status: active`.
