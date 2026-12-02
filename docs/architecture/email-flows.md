# Email flows

Registration, activation, password recovery, address change, and the worker that sends the
mail. These are the flows an account depends on before it can do anything else, and the ones
where a mistake is either a lockout or an account takeover.

Everything here is owned by `core`. There is one notification ledger, one delivery pipeline,
and one mail credential — see [secrets-and-config.md](secrets-and-config.md).

## The flows

| Flow | Trigger | Token | Lifetime | Ends with |
| --- | --- | --- | --- | --- |
| **Registration** | `POST /v1/auth/register` | `verify_email` | 24 h | account activated by `POST /v1/auth/verify-email` |
| **Resend** | `POST /v1/auth/verification/resend` | `verify_email` | 24 h | a new link; the previous one is dead |
| **Password recovery** | `POST /v1/auth/password/forgot` | `reset_password` | 2 h | password changed by `POST /v1/auth/password/reset`, every session revoked |
| **Address change** | `POST /v1/auth/email/change` | `change_email`, two of them | 2 h | `POST /v1/auth/email/change/confirm` moves the account |
| **Address change, refused** | the notice sent to the old address | `change_email` | 2 h | `POST /v1/auth/email/change/cancel` ends it and kills the confirmation |

Every one of them uses the same primitive: a single-use, hashed, expiring token bound to one
account, one purpose and one address.

## Delivery pipeline

Email is not sent inline. The HTTP handler writes the notification and the job that sends it
in the same transaction as the domain change, and `core-worker` delivers it afterwards.

```mermaid
sequenceDiagram
    autonumber
    participant API as core (API)
    participant DB as myota_core
    participant CM as ConfigMap myota-core-smtp
    participant SEC as Secret myota-core-smtp
    participant W as core-worker
    participant SMTP as mail.spainip.es:587

    API->>DB: BEGIN
    API->>DB: domain change (account, verification_token)
    API->>DB: INSERT notification (queued, template, payload)
    API->>DB: INSERT ops.job (kind=notification.send)
    API->>DB: COMMIT
    API-->>API: 202 accepted, generic body

    W->>DB: claim ops.job SKIP LOCKED, lease
    W->>DB: read notification (queued)
    W->>DB: check email_suppression
    W->>CM: settings (envFrom: host, port, TLS, sender, username)
    W->>SEC: password (secretKeyRef, only when a username is set)
    W->>SMTP: STARTTLS, AUTH, render + send
    alt accepted
        W->>DB: status=delivered, provider_id, attempts
        W->>DB: job completed
    else transient (4xx, timeout, refused)
        W->>DB: notification queued, attempt recorded
        W->>DB: job failed, retried on its backoff
    else permanent (5xx, malformed address)
        W->>DB: status=dead, reason
        W->>DB: job completed — the giving-up is the work
    end
```

Why this shape and not a direct send in the request handler:

- **The token and the email commit together.** If the send fails, the token still exists and
  a resend works. If the transaction rolls back, no email goes out for an account that was
  never created.
- **A slow relay does not hold an HTTP request open**, and does not occupy a database
  connection while it waits.
- **Retries are bounded and observable.** The ledger's `status` and `attempts` are the audit
  trail; a dead notification is a row an operator can find, not a log line that scrolled away.

| Concern | Value |
| --- | --- |
| Attempts before dead | 8 (`notification_attempts_bounded`) |
| Worker concurrency | 8 claims per pass, leased per replica |
| Idle poll | 2 s |
| Transport | `CORE_MAIL_TRANSPORT=smtp` (test, production) or `maildrop` (a flow test with no relay) |

## Two transports, one of which cannot reach production

`smtp` is the real one: implicit TLS or STARTTLS, AUTH PLAIN when a credential is configured,
and a refusal at startup if `CORE_SMTP_TLS=none` names a host that is not loopback or
cluster-local — the difference between a configured relay and a credential sent in the clear.

`maildrop` writes each rendered message as an `.eml` file into `CORE_MAIL_DIR` and reports it
delivered. It exists because a flow that cannot be exercised in the test environment is a flow
that is only tested by reading it. It is refused twice: `Config` returns an error when
`CORE_ENVIRONMENT=production`, and the worker checks again before it claims anything. The chart
mounts the directory as an `emptyDir`, so the messages go with the pod — there is no mailbox to
leave behind.

**The test environment sends through a real relay**, as of X33: `mail.spainip.es:587`,
STARTTLS, the mailcow instance this server already runs for `ham-bbs`. It runs `maildrop` no
longer, because a validation email that is never delivered proves the pipeline and not the
delivery.

## The relay's configuration is a ConfigMap and its password is a Secret

```mermaid
flowchart LR
    V["deploy/fleet/&lt;env&gt;/values.yaml<br/>services.core.mail"] -->|"helm template"| CM["ConfigMap<br/>myota-core-smtp<br/>host · port · TLS · sender · username"]
    O["operator, by hand (ADR-0003)"] -->|"kubectl create secret"| SEC["Secret<br/>myota-core-smtp<br/>password"]
    CM -->|"envFrom"| W["core · core-worker<br/>core-relay · core-puller<br/>core-prune"]
    SEC -->|"secretKeyRef, only<br/>when a username is set"| W
    W -->|"STARTTLS, AUTH"| R["mail.spainip.es:587"]
```


One mailbox, one password, and two objects with different audiences:

| Object | Holds | Changed by |
| --- | --- | --- |
| ConfigMap `myota-core-smtp` | transport, sender and display name, host, port, TLS mode, plaintext permission, **username** | a pull request — the chart renders it from `services.core.mail` |
| Secret `myota-core-smtp` | one key, `password` | an operator, by hand (ADR-0003), never committed |

The username is in the ConfigMap because a mailbox is not a credential: it appears in the
relay's logs, it is reviewed in a diff, and changing it rotates nothing. Only the password is a
Secret.

The four core workloads read the ConfigMap through `envFrom` and the password through one
`secretKeyRef`, and the password is referenced **only when a username is configured** — an
anonymous relay on a private network is a supported shape, and the binary's one refused
combination (a username with no password) cannot be rendered.

`tools/check_smtp.py` reads the **rendered** chart, not the values, and fails when a ConfigMap
carries a password, when the settings are repeated inline in a Deployment, when a username has
no password beside it, when an anonymous relay renders a credential at all, or when a transport
that is not `smtp` renders any of it.

**The sender is the relay's own mailbox, and that is a limitation.** mailcow refuses a `From:`
the authenticated account does not own —

```
553 5.7.1 <myota@ea7klk.es>: Sender address rejected: not owned
```

— so validation mail leaves as `MyOTA <bbs@ea7klk.es>` until a `myota@ea7klk.es` mailbox
exists on the relay. That is a mailcow-side change, filed as the remaining work in X33 (#70);
when it is done, `services.core.mail.from` and `smtp.username` change and nothing else does.

## Tokens

One table, one purpose per row. A token is never reused across flows, because a verification
token that could reset a password would make every leaked welcome email an account takeover.

```
verification_token
  token_hash    text PK      SHA-256 of the raw token, never the token itself
  account_id    uuid FK
  purpose       text         verify_email | reset_password | change_email
  email         citext       the address this token was issued for
  expires_at    timestamptz
  used_at       timestamptz
  issued_ip     inet
```

Rules that make it safe:

- **The raw token exists only in the email.** The database holds a hash. A dump of
  `myota_core` does not let anyone reset a password.
- **`purpose` is checked before anything else.** A `verify_email` token presented to
  `/v1/auth/password/reset` is refused with `400` — not downgraded, not reinterpreted.
- **`email` is checked where the caller knows which address it expects.** Reset checks it
  against the account's current address; the address-change confirmation and cancellation
  check it against the address they act on. This is what stops whoever controls an old
  mailbox from taking over after a change.
- **Single use.** `used_at` is set in the same transaction as the action, with
  `WHERE used_at IS NULL`, so a race cannot redeem twice. A second redemption is `410`.
- **Issuing invalidates prior tokens** for the same `(account_id, purpose, email)`, so a
  resend does not leave a second live link — and, because invalidation is per address, the
  confirmation sent to a new address does not kill the notice sent to the old one.
- **256 bits of entropy**, URL-safe base64, from a CSPRNG.

Links are built from `CORE_PUBLIC_BASE_URL`, not from the request, so a message queued by a
job carries the same link a handler would have written:

```
https://<participant origin>/verify?token=<token>
https://<participant origin>/reset?token=<token>
https://<participant origin>/email/confirm?token=<token>
https://<participant origin>/email/cancel?token=<token>
```

The token is in the query string because it is clicked from a mail client. It is never
logged: the access log records the path, the templates never put a token in a subject line,
and the participant app serves `Referrer-Policy: strict-origin` so it does not leak onward —
that policy sends only the origin (never a path or a query) on any request, so a token in a URL
cannot appear in a `Referer` header, to this app's own gateway or to anyone else.

It was `no-referrer` until P8/A14, which gave the same protection and broke the map: the
OpenStreetMap tile policy requires a `Referer` from web pages, and a policy that strips it gets
a placeholder image reading "403 Access blocked" instead of tiles. `strict-origin` is the
tightest policy that satisfies both; `tools/check_referrer.py` fails the build if it is relaxed
or made stricter again.

## Registration and activation

```
POST /v1/auth/register            { email, displayName, password, participationType, callsign? }
  → 202 { accountId, status: "pending" }        the id is random, on both paths

POST /v1/auth/verify-email        { token }
  → 200 { email, status: "active", verifiedAt }

POST /v1/auth/verification/resend { email }
  → 202 { accepted: true }                      same body whether or not the address is known
```

The account is created immediately but is **not usable** until verified.

| State | `account.status` | Can sign in |
| --- | --- | --- |
| Registered, unverified | `pending` | no — `403`, `#email-unverified` |
| Verified | `active` | yes |
| Closed | `closed` | no |

Rules:

- **Sign-in on an unverified account is `403` with `type=…#email-unverified`, not `401`.**
  A person who cannot sign in needs to know to check their mail; the response is
  deliberately distinguishable. The enumeration this admits is already admitted by
  registration's timing, and the alternative is a support ticket per mistyped address.
- **Resend is rate limited to 3 per hour per account and 5 per hour per client**, and always
  answers the same way.
- **Registration hashes the password on both paths**, including the one where the address
  already exists. Argon2 is the dominant cost in the handler; a path that skips it is a path
  that answers in a millisecond and enumerates accounts to a stopwatch.
- **A duplicate registration writes an audit event, not an account.**
  `auth.registration_duplicate` is the signal an operator watches for a stuffing run;
  nothing about it reaches the client.

### Why verification is required at all

It is the only proof that the person registering controls the address. Without it, anyone can
register with someone else's address, and every later notification — including a password
reset — goes to a stranger.

## Password recovery

```
POST /v1/auth/password/forgot  { email }
  → 202 { accepted: true }

POST /v1/auth/password/reset   { token, password }
  → 204
```

**Both answers are identical in body and status** whether or not the address has an account.
The work is not exactly equal — the known path issues a token and queues a message, the
unknown path does none of it — and the design document's "a token row on the miss path" was
not implementable: `verification_token.account_id` is a foreign key. Equal work is provided
where it costs anything measurable, which is the password hash and the network; the extra
insert is not a stopwatch signal, and the alternative was bending the schema around a
conceit.

| Property | Value |
| --- | --- |
| Token lifetime | 2 h |
| Rate limit | 3 per hour per account, 5 per hour per client |
| On success | password changed, **every session revoked**, `auth.password_reset` recorded |
| Reuse | single use; issuing invalidates prior reset tokens |

Revoking every session is deliberate. A reset usually means the password was compromised or
forgotten; leaving another device signed in answers the wrong question. A reset also unlocks
the account (`failed_attempts = 0`, `locked_until = NULL`), because the person who proved
control of the mailbox is the person the lock was protecting.

## Address change

**Changing an address requires confirming both sides.** Two tokens, two emails, one
transaction — and the tokens are bound to *different addresses*, which is what makes the
cancellation meaningful.

```
POST /v1/auth/email/change          { newEmail, password }      (session required)
  → 202

  to the OLD address: email-change-notice.v1   "…changing to n•••@example.com; cancel"
  to the NEW address: email-change-confirm.v1  "confirm this address: <link>"

POST /v1/auth/email/change/confirm  { token }   from the new address → 200
POST /v1/auth/email/change/cancel   { token }   from the old address → 204
```

Rules:

- **The current password is required.** Changing the address is an account-takeover
  primitive; a stolen session alone must not be able to move an account to another mailbox.
- **The old address is told immediately**, with a one-click cancel.
- **The change does not take effect until the new address confirms.** Until then the account
  keeps its old address and stays fully usable.
- **Confirmation kills the cancellation, and cancellation kills the confirmation.** Both
  paths mark every open `change_email` token for the account as used, so neither can be
  replayed after the other has landed.
- **A reset token issued to the old address stops working the moment the address moves.**
  `reset` compares the token's address with the account's current one.
- **The address is not echoed in the refusal** when a token is presented for the wrong
  address: the holder of a token is not necessarily the holder of the mailbox it was sent to.

## Deliverability

The system sends password resets. If those land in spam, people cannot recover accounts —
this is an availability concern, not a nicety.

| Requirement | Value |
| --- | --- |
| Sender | `CORE_MAIL_FROM`, `CORE_MAIL_FROM_NAME` — one address per environment |
| SPF / DKIM / DMARC | owned by whoever runs the relay; the platform sets only the envelope |
| Bounce handling | a hard bounce inserts `email_suppression` (`reason = hard_bounce`) |
| Suppressed address | the worker marks the notification `suppressed` and writes no message |
| Soft bounce | retried on the job's backoff |

A suppressed address does not close the account: the person may still sign in. Suppression is
released, never deleted, so the history survives.

### Who can see and change the list (A16)

Three operations, and the scope split is deliberate:

| Operation | Scope | Why that one |
| --- | --- | --- |
| `GET /v1/admin/email-suppressions` | `audit.read` | it names addresses and why they are blocked — somebody's mail, not a configuration value |
| `POST /v1/admin/email-suppressions` | `identity.admins.manage` | silencing an address stops all mail to a person; that is an act on an account |
| `DELETE /v1/admin/email-suppressions/{email}` | `identity.admins.manage` | lifting it lets mail flow again |

An `auditor` can therefore read the list and cannot change it, and `support` can do neither.
Suppressing an address that already has a released row **re-suppresses** it and clears the
release: the alternative is an operator who believes an address is blocked while it is not.

## Templates

Templates live in `core` (`apps/core/src/email.rs`), versioned in code, referenced by id, and
allowlisted — `notification.template` is an id, and `queue_email` refuses anything not in the
list before a row is written.

| Template | Purpose | Has a link |
| --- | --- | --- |
| `account-verify.v1` | registration activation | yes |
| `account-welcome.v1` | after the address is confirmed | no |
| `password-reset.v1` | recovery link | yes |
| `password-changed.v1` | security notice after a reset | no |
| `email-change-confirm.v1` | to the new address | yes |
| `email-change-notice.v1` | to the old address, with a cancel link | yes |

Rules:

- **Payload values are escaped per channel.** The same template renders to email and (later)
  to in-app; escaping is the renderer's job, not the caller's.
- **Every template has a plain-text part.** A multipart alternative measurably improves
  deliverability.
- **No token in a subject line.** A subject is quoted in replies, previews and support
  tickets; the test suite asserts a rendered subject contains no digit at all.
- **A notice template carries no action but its own cancel.** A security notice cannot be
  repurposed as a phishing template.
- **Version suffix on the id**, so a change is a new id and queued messages still render with
  the template they were queued for.

## Notification ledger

One table for every message the platform sends, not just email.

```
notification
  id, account_id, template, channel (email | in_app), payload jsonb,
  status (queued | sending | delivered | failed | dead | suppressed),
  attempts (0–8), provider_id, failure_reason, created_at, sent_at, read_at, updated_at
```

`notification_delivery_attempt` records each attempt with its outcome
(`accepted | transient_failure | permanent_failure`) and the transport's answer, unique per
`(notification_id, attempt)` — so a retried job cannot write the same attempt twice.

## Security properties, stated as tests

Each row is a test in `apps/core/tests/participant_auth_flow.rs`, driven through the real
router and a real database, with the real worker writing the message the test then clicks.

| Property | Test |
| --- | --- |
| Registration does not reveal whether an address exists | `registration_answers_the_same_way_for_a_known_and_an_unknown_address` |
| Recovery does not enumerate | `recovery_answers_identically_for_a_known_and_an_unknown_address` |
| A verification token cannot reset a password | `a_verification_link_is_refused_where_a_reset_link_is_expected` |
| A reset token cannot confirm an address | `a_reset_link_is_refused_where_a_verification_link_is_expected` |
| Resend invalidates the previous link | `resending_supersedes_the_link_it_replaces` |
| A reset kills every session | `resetting_the_password_ends_every_session` |
| A token cannot be used from a different address | `a_link_for_the_old_address_stops_working_once_the_address_changes` |
| The old address can cancel, and cancellation kills the confirmation | `the_old_address_can_cancel_an_address_change_with_its_notice` |
| A suppressed address receives nothing | `a_suppressed_address_is_never_written_to_the_maildrop` |
| The transport is recorded in the ledger | `the_worker_records_the_delivery_in_the_ledger` |
| No token in a subject | `a_message_never_puts_its_token_in_the_subject` |

The access log is a second, different check: `core` logs the path and never the query, and
grepping a captured log for a token is part of the deploy smoke test rather than a unit test
— the log is the artefact, and a fixture that asserts about a string is not the log.

## What is deliberately not here

- **No OIDC or social login.** A second identity path with its own recovery story.
- **No SMS.** Phone numbers cost more to verify than addresses and are worse for enumeration
  resistance.
- **No magic-link sign-in.** It makes every email a login credential, which changes the
  threat model of the whole notification system. Worth an ADR if it is ever wanted.
- **No in-app notification UI yet.** `channel = in_app` exists in the ledger so the data
  model does not need to change when it arrives.
- **No automatic re-verification on bounce.** A bounce suppresses the address and surfaces it
  in the console; it does not silently lock the account.
