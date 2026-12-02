# AGENTS.md

Operational rules for anyone — human or agent — working in **myota-new**.

This repository is the single home for MyOTA development. The previous
repositories (`myota-next`, `myota-platform`, `myota`, `myota-deploy`, and the
per-service repositories) are archived and read-only. Do not open issues, PRs,
or commits against them.

The rules below are not preferences. A change that violates one should be
rejected in review regardless of how convenient the shortcut is.

Read [docs/architecture/](docs/architecture/README.md) before making structural
changes. The reasoning behind each rule is recorded there and in
[docs/decisions/](docs/decisions/).

---

## 1. API First

Every service is defined by its HTTP contract before it is implemented.

- The contract is an OpenAPI 3.1 document committed under `contracts/`, and it is
  the source of truth — not the handlers.
- **The gateway is the only holder of the published contract set.** It embeds the
  composed document and serves:
  - `GET /openapi.json` — the composed contract
  - `GET /docs` — an interactive playground with authorisation and try-it-out

  No other service publishes its contract externally. Each service exposes
  `GET /internal/openapi.json` for build-time composition and contract tests only.
- **The gateway verifies the session token, and refuses when it cannot.**
  `core` publishes its Ed25519 public keys as a JWKS at
  `GET /internal/auth/jwks`; the gateway caches them by `kid` and refetches on an
  unknown one, so a key rotation needs no gateway redeploy. With no usable key the
  gateway answers 401 on `/v1/admin/**` rather than trusting an unverified `aud`
  claim. See [ADR-0008](docs/decisions/0008-gateway-token-verification-keys.md).
- Handlers are written against generated types/interfaces from the contract.
- Contract tests compare the live service's `/internal/openapi.json` and its
  responses to the committed document. Drift fails CI.
- REST conventions: plural resource nouns, HTTP verbs for semantics, stable
  opaque identifiers, RFC 9457 `application/problem+json` for errors, cursor
  pagination (`{ items, nextCursor }`, never a bare array). Resource paths are
  nouns; a **state transition** may be a sub-resource action
  (`POST /v1/imports/{id}/complete`, `/promote`) when it is not expressible as a
  field update. Do not invent `/getFoo` or `/doBar`-style endpoints.
- Every mutating operation documents and honours `Idempotency-Key`.
- **The contract is composed, never hand-edited.**
  `python3 tools/compose_contracts.py --check` reads the three service documents
  and `contracts/shared/components.yaml`, writes the composed document in memory,
  validates it as OpenAPI 3.1, and fails when the committed
  `contracts/public.openapi.yaml` is stale. It also fails when an `operationId`, a
  path, a tag, or a routed prefix is claimed by two services — duplication that a
  reviewer would otherwise have to notice.
- **Every published prefix has exactly one owning service.**
  `python3 tools/compose_contracts.py --routes` prints the table the gateway
  routes on; F3 generates its route list from that output rather than keeping a
  second copy. A route that belongs to nobody is `404`, never a default upstream.
- Shared types live in `contracts/shared/components.yaml` and are `$ref`ed, never
  copied into a service document. Two copies cannot be caught by any uniqueness
  check, and they drift the first time one is edited.
- Event payloads have a JSON Schema per type under `contracts/events/`, listed in
  `contracts/events/index.json`. `tools/check_events.py` fails when a type named in
  `messaging.md` has no schema, when the index and the directory disagree, or when
  a schema's own example does not validate against it. Adding an event type is
  three edits in one commit: the document, the schema, the index.

## 2. Microservices

**A service is defined by the database it exclusively owns.** This is the single
most important rule in this repository.

| Service | Database | Modes |
| --- | --- | --- |
| `core` | `myota_core` | api · worker · relay |
| `geodata` | `myota_geo` (PostGIS) | api · worker · relay |
| `activity` | `myota_activity` | api · worker · (relay pending, X21) |

- One deployable image per service, run in three modes that share one codebase,
  one migration set, and one domain library. Do not create a separate application
  for a worker loop.
- A service owns its schema. No other service connects to its database, and its
  deployment mounts exactly one database secret.
- **Identity and Programmes live together in `core`** because programme
  configuration *is* authorization input: `account_role` and `approver_scope` are
  scoped to a programme. One service makes the check a transactional join instead
  of a cross-service round trip.
- Cross-service references are opaque UUIDs. **No cross-database foreign keys, no
  distributed transactions.**
- Each service carries its own `/healthz`, `/readyz`, `/metrics`, migrations, and
  deployment manifest. One service deploys, scales, and rolls back alone.
- **Authorization is asked of `core`, never re-implemented.** A service that needs to
  know whether an account may do something calls `POST /internal/authorize` with a
  sixty-second service token from `POST /internal/token`, and gets
  `{allowed, effectiveScopes, reason}`. The decision is recomputed from the open grants
  on every call, so a revoked role or session is effective immediately — never trust an
  access token's `scp` claim for a decision. `/internal/**` is not published: it carries
  `x-internal`, so the composer leaves it out and the gateway has no route for it
  ([ADR-0013](docs/decisions/0013-service-to-service-authorisation.md)).
- **Delegation is bounded by what the actor holds.** A grant is refused with
  `403 about:blank#scope-not-held` unless every scope the *grant will confer* is one the actor
  holds *for the same programme*, and no actor can revoke their own last administrator role.
  Both rules live in `apps/core/src/authority.rs` and are evaluated at write time.
- **A programme that has been published is permanent; a draft that has not can be deleted**
  ([ADR-0028](docs/decisions/0028-a-draft-programme-can-be-deleted-and-nothing-else-can.md)).
  `DELETE /v1/admin/programmes/{id}` accepts only `status = 'draft' AND published_at IS NULL`,
  checked under `SELECT … FOR UPDATE` in the same transaction as the delete, and requires
  `fresh_until`. Everything else answers `409` and the detail says `archive` — do not "fix" that
  by widening the check. The trigger keeps raising on every `UPDATE`, and on a `DELETE` unless
  `myota.purging_programme` names that one programme for that one transaction; that exemption
  exists so the cascade can run, not so a published version can be removed.
- **A grant narrows its role and cannot widen it** ([ADR-0024](docs/decisions/0024-a-grant-narrows-its-role.md)).
  `account_role.scopes` is `text[]`: empty means the role's scopes in full, and a non-empty list
  is accepted only when every entry is one the role already carries — a scope outside the role is
  a `400`, not a grant. The narrowing is applied through the single predicate
  `authority::CONFERRED_SCOPE_PREDICATE`, which **all three** scope readers use: `Authority::scopes`
  (the decision endpoint), `Authority::holds` (the route guard) and `auth::scopes_for` (the token's
  `scp` claim). Add a fourth reader and it must use that predicate too, or a narrowed grant will
  pass one check and fail another. Regional review is **not** implemented — do not reintroduce
  `jurisdiction_code`, `entity_type_code` or an `approver_scope` table as a placeholder; X25 carries
  the feature with its entry criteria. The console's grant form offers the narrowing as a
  `<fieldset>` of checkboxes **all ticked by default**, omits `scopes` when the grant is the role
  in full, and **refuses an all-unticked list** — the API reads `scopes: []` as "in full", so an
  empty checklist would grant everything while looking like it granted nothing. Do not "simplify"
  either of those two rules away.

- **An award is computed, not approved.** Conditions are a closed vocabulary validated when a
  definition is written; evaluation is a job over the participant's own log; a satisfied request
  issues immediately, because "approved" and "satisfied" are the same fact
  ([ADR-0018](docs/decisions/0018-awards-are-computed-from-the-log.md)). The certificate is an
  SVG in the records bucket, reachable only through a short-lived presigned URL.
- **There is no award-request queue, and no operation that approves, issues or rejects one**
  ([ADR-0036](docs/decisions/0036-an-award-is-issued-on-evidence-and-there-is-no-queue.md)). The
  four `/v1/admin/award-requests*` operations were declared, never routed, and **removed**:
  `award_request` has one writer, which writes `status = 'issued'` the moment the conditions are
  met, so `requested`, `approved` and `rejected` are unreachable and a queue over them would be
  provably always empty. `POST /v1/awards/{awardId}/requests` is a **claim**, and its `201` body is
  the `AwardIssuance` — not a request awaiting a decision. Do not add an approver: the evidence is
  the activation log, and a person in that path would be approving arithmetic. A programme that
  needs a manual gate is a new state in `award_request` and a new ADR that argues against this one,
  not a route.
- **Attribution is checked, not assumed.** An activation is written only after `core` says the
  caller holds the callsign, verified (`POST /internal/callsigns/verify`). That endpoint is a
  *fact*, not a decision: participants hold no roles, so `/internal/authorize` cannot answer
  for them ([ADR-0017](docs/decisions/0017-attribution-is-a-callsign-fact.md)). A refusal, an
  unreachable `core`, or a missing service credential all refuse the start.
- **The public catalogue is read, not projected.** Where `geodata` needs a name `core` owns —
  a programme slug, a category code — it reads `core`'s *public* endpoint and caches the
  answer for five minutes ([ADR-0016](docs/decisions/0016-geodata-reads-the-public-catalogue.md)).
  This is not an exception to "no composition across services": it validates a write and
  resolves a filter, never grants authority, and reads what a browser already fetches. A
  *private* or *authorisation* question still goes to `POST /internal/authorize`.

See [ADR-0001](docs/decisions/0001-service-boundaries-follow-databases.md).

## 3. Communication between services via pubsub

Pub/sub semantics, **no message broker**. There is no NATS, no Redis, no
RabbitMQ, no Kafka. The durable log is the outbox; consumers pull from it.

- **Publish after commit only.** The event is written to the owning database's
  `ops.outbox_event` in the same transaction as the domain change. A relay
  publishes it afterwards. Nothing is acked before the domain transaction commits.
- **The event feed is authenticated, and the contract's `security: []` was wrong.** An event
  payload is not metadata: `core.notification.requested.v1` carries the verification link whose
  token confirms an account, so `GET /internal/events` and `POST /internal/events/ack` require the
  sixty-second service token (`serviceBearer`, `aud=service`) in every service. A session token
  cannot satisfy it — `VerifyService`/`verify_service` pin the audience, and there is a test in
  both languages that a participant or administrator token is refused here.
- **Every service with an outbox runs a `relay` mode**, as its own one-replica Deployment
  (`core-relay`, `geodata-relay`, `activity-relay`). Publishing is setting `published_at` in seq
  order under a partition lease; `SIGTERM` stops between passes and drains once. Two bugs in
  `claim_partition` existed for a year because the function had never run — a `--` comment inside
  a continued Rust string truncated the statement, and the partition column was decoded as `i16`.
  "The library is complete" is not "the relay works".
- **A consumer's reaction is a job, and its cursor is a lease.** `core puller` reads
  `geodata`'s feed through `libs/ops/rust/src/puller.rs`: claim the cursor in
  `ops.consumer_checkpoint` (partition 0, one globally ordered stream), turn each event into an
  `ops.job` **whose id is the event's id** (`ON CONFLICT DO NOTHING`), advance the cursor in the
  same transaction, then acknowledge upstream. The job id being the event's is what makes a
  re-delivery harmless — the cursor is a convenience, not the guarantee. Do not do the work inline
  in a pull: a failure would then replay every later event or be dropped, instead of being retried
  as a job.
- **A handler that notifies takes its recipients as a parameter.** `Worker::announce_import` is
  given `&[(Uuid, String)]` rather than querying inside, so the "nobody to tell" branch is
  reachable by a test — and because notifying *every* catalogue administrator against a shared
  test database is correct and enormous.
- **Consumers pull.**
  consuming service pulls with a durable cursor in its own
  `ops.consumer_checkpoint` and converts events into `ops.job` rows. The producer
  never pushes.
- **The job id is the event id**, and the insert is `ON CONFLICT DO NOTHING`.
  That single rule is the entire de-duplication story: at-least-once delivery
  with idempotent application.
- **Ordering is per subject.** `partition = hash(subject) % PARTITIONS`; each
  partition is consumed in `seq` order. Cross-aggregate ordering is not promised
  and nothing depends on it.
- **Retention has two rails**: a 14-day ceiling and an ack floor reported by live
  consumers. The producer never trims past a consumer that still needs events.
  Lag is a metric (`event_lag_seconds`), not a queue depth.
- Event payloads are versioned schemas under `contracts/events/` (CloudEvents 1.0
  subset: `id`, `type`, `source`, `subject`, `time`, `datacontenttype`, `data`).
  Schema changes get the same review as API changes.
- **A change to what a consumer caches is an event, and the event carries a revision**
  ([ADR-0025](docs/decisions/0025-a-programme-change-is-one-event-with-a-revision.md)).
  `core.programme.updated.v1` fires when a live programme's policy version or category
  list changes — the two transitions that used to emit nothing — and carries the whole
  snapshot plus `programme.revision`, which is bumped in the same transaction. Bump the
  revision **when and only when the payload changes**: a bump without a payload difference
  makes consumers replace an identical cache, and a payload field added without a bump means
  they never replace it. Publishing a programme emits `programme.published.v1`, not this;
  do not emit both for one act. The same reasoning is why `core.role.changed.v1` exists
  rather than a TTL on every cached decision.
- **Synchronous HTTP between services is not used to compose a user response.**
  A user request is served by exactly one service; if a screen needs two domains,
  the front end makes two calls.
- Three narrow synchronous calls are allowed because they are authorization or
  integrity checks, not composition. Each must have a 2 s timeout, a documented
  fallback, and be listed here:
  1. `geodata`/`activity` → `core` for scope introspection (cached per session).
  2. `activity` → `geodata` for entity geometry when closing an activation.
  3. `geodata` → `activity` for deletion impact before retiring an entity.
  A chain of more than one synchronous hop is forbidden.

Adding a broker back requires an ADR, and so does adding any pub/sub library.
"Simple pub/sub" is not a lighter version of this: fire-and-forget transport (Redis
Pub/Sub, `LISTEN`/`NOTIFY`) loses every message published during a restart and
cannot distribute work across replicas, because every subscriber receives every
message. The trigger for that ADR is a specific guarantee Postgres stopped
providing — see the trigger table in
[ADR-0004](docs/decisions/0004-drop-message-broker.md#reconsideration-triggers)
and [messaging.md](docs/architecture/messaging.md).

## 4. Job persistence external

- No job state lives only in process memory.
- Work that must survive a restart is persisted before it is acked: an
  `ops.job` row in the owning database, then a worker claim. There is no queue
  server; `FOR UPDATE SKIP LOCKED` is the claim.
- One job table with a `kind` discriminator. The kinds that exist are
  `import.preprocess`, `import.publish`, `import.refresh` (geodata),
  `notification.send`, `import.notify` (core) and `award.evaluate` (activity) — six, each
  with one writer and one worker, listed with both in `messaging.md`. There is no
  `import.fetch`, `entity.enrich`, `entity.delete` or `account.retention`: an earlier draft
  named them and no code ever wrote one. Do not add a per-feature queue table or a kind
  without a writer.
- Workers are idempotent and safe to run concurrently. A job carries its own
  identifier, attempt count, lease, and status.
- Restarting or rescheduling any pod must never lose or duplicate an effect.
- Long-running and scheduled work uses the same persisted path — never an
  in-process timer or an unlogged `setTimeout`/cron loop inside an API container.

## 5. Monorepo

One repository, one review surface, one commit history:

```
apps/            deployable services (core, geodata, activity, gateway)
contracts/       OpenAPI documents and event schemas (source of truth)
libs/            shared libraries — ops, limits
web/             admin and participant front ends
deploy/          Helm charts, Fleet definitions, SOPS secret files
docs/            architecture, decisions, UI screens, runbooks
tools/           repo scripts: check_diagrams.py, contract composition
```

- Shared code goes in `libs/` and is consumed by workspace reference.
- `libs/ops` holds the outbox, idempotency, job-claim and dead-letter
  implementation, parameterised by database URL and owner name. Do not reimplement
  these in a service.
  **Polyglot means it exists twice** — `libs/ops/go` and `libs/ops/rust` — because
  a Go service cannot link a Rust crate. That is duplication polyglot reintroduced,
  and it is paid for with a shared conformance suite in `libs/ops/conformance/`
  that both implementations must pass. Add a fixture there before fixing one side
  only; the suite is what makes the second change non-optional.
- A library must not reach into a service's database or bypass the contract.
- `libs/limits` holds numeric limits (upload size, batch size, page size) that are
  imported by both the contract generator and the validators, so the contract
  cannot disagree with enforcement.
- `libs/storage` holds SigV4 signing and the S3 client — `presign`, multipart, and reads.
  It exists because two services sign URLs (`geodata` for import uploads, `core` for
  callsign evidence) and two copies of a signer is one copy too many: `sigv4.rs` carries the
test that reproduces AWS's published example, and a copy that drifts is the copy nobody
  re-verifies. A service's *key layout* stays with the service (`geodata::s3::source_key`);
  a bucket is fixed when the client is built, so a bucket name can never arrive with a
  request.

### CI is per-component, and sparse

A monorepo with one pipeline is a monorepo where a typo in a README rebuilds six
images. Each component has its own workflow with its own `paths` filter:

| Workflow | Paths it owns |
| --- | --- |
| `gateway.yml` | `apps/gateway/**`, `contracts/**`, `libs/ops/go/**`, `libs/limits/go/**` |
| `core.yml` | `apps/core/**`, `contracts/**`, `libs/ops/rust/**`, `libs/limits/rust/**`, `libs/storage/rust/**`, `deploy/myota/db/core/**` |
| `geodata.yml` | `apps/geodata/**`, `contracts/**`, `libs/ops/rust/**`, `libs/limits/rust/**`, `libs/storage/rust/**`, `deploy/myota/db/geo/**` |
| `activity.yml` | `apps/activity/**`, `contracts/**`, `libs/ops/go/**`, `libs/limits/go/**`, `deploy/myota/db/activity/**` |
| `admin-web.yml` | `web/admin/**`, `libs/ui-tokens/**` |
| `participant-web.yml` | `web/participant/**`, `libs/ui-tokens/**` |
| `docs.yml` | `docs/**`, `tools/**`, `contracts/**`, `AGENTS.md`, `README.md` |
| `smoke-test.yml` | `deploy/fleet/myota-test/**`, manual |

- **A new component gets a new caller workflow**, not an entry in a matrix. A
  matrix gives every component the union of all paths, which is precisely the
  behaviour being avoided.
- **Shared build logic goes in a reusable workflow** (`_service-go.yml`,
  `_service-rust.yml`, `_web.yml`) called with `uses:`. The caller stays ~30 lines
  and holds only its trigger paths.
- **A component lists only its real dependencies.** `libs/ops/go` feeds the Go
  services; `libs/ops/rust` feeds the Rust ones. A shared-library change rebuilding
  everything means a path filter is too broad.
- **`deploy/**` is in no component's paths.** That is why the digest-bump commit CI
  makes cannot retrigger CI.
- **Pin actions to a major tag, and keep the major current.** Every action here is
  at its latest major; `docs.yml` is the place to notice when one falls behind.
- **CI holds no cluster credential.** Delivery is a commit that Fleet reconciles;
  `smoke-test.yml` verifies the result over public HTTPS. See
  [ci-secrets.md](docs/architecture/ci-secrets.md).

## 6. Technology

**Polyglot, per service, chosen for the shape of its work.** Accepted in
[ADR-0002](docs/decisions/0002-language-per-service.md) — this is the decision, not
a recommendation awaiting one.

**Go everywhere is the escape hatch**, and reverting to it is a new ADR, not a
quiet drift.

| Service | Language | Framework | Why |
| --- | --- | --- | --- |
| `gateway` | Go 1.24 | Chi | I/O multiplexing; contracts in `embed.FS` |
| `core` | Rust 2024 | Axum + SQLx | compile-time-checked SQL on the credential path |
| `geodata` | Rust 2024 | Axum + SQLx + geozero | CPU-bound geometry, no GC |
| `activity` | Go 1.24 | Echo + pgx | throughput, worker pools |
| `admin-web` | TypeScript | Vue 3 + Vite | dense tables and forms |
| `participant-web` | TypeScript | Svelte 5 + Vite | smallest runtime on a phone |

If polyglot proves more expensive than it is worth, Go everywhere is the fallback
(Chi for the gateway, Echo for the domain services, `sqlc` for queries). Choosing
it means superseding ADR-0002.

- **A service may leave the default language only for a measured reason** — a
  latency budget it cannot meet, a memory ceiling it cannot stay under, or a
  correctness property it cannot express. Preference is not a reason, and the
  reason goes in an ADR.
- **Front ends are static builds.** No server-side runtime in production, because
  that would turn a static artifact into a stateful service with a database
  connection for no product benefit.
- **One build image per language, pinned by digest.** No `latest`, anywhere.

## 7. The UI style is 04‑Organic

**`docs/ui/styles/04-organic/` is the preferred and only UI direction.** It is
not one option among four — the other three were samples that informed the choice
and are now historical. See
[ADR-0007](docs/decisions/0007-ui-direction-organic.md).

```
libs/ui-tokens/tokens.css       the palette, radii, shadows and type — the one definition
docs/ui/styles/04-organic/
  style.css                     layout and components; imports the tokens
  admin-01…06-*.html            every admin screen
  participant-01…06-*.html      every participant screen
  renders/                      generated PNGs, committed so they are viewable
```

The mockups and every front end **import** `libs/ui-tokens/tokens.css` rather than
copying it, so a token change reaches the screens that ship and the screens that were
drawn together. `tools/check_design_system.py` fails an app that carries its own
palette or overrides a token.

### Rules

- **New UI work starts from `04-organic/style.css`.** Do not extend the baseline
  in `docs/ui/`, and do not revive `01-editorial`, `02-brutalist` or `03-aurora`.
  They stay in the repository as the record of what was considered, not as a menu.
- **Contrast is measured, not eyeballed.** Text is 4.5:1 against its surface, minimum;
  white on an accent counts, and a saturated accent usually fails it (white on `--clay`
  is 4.25:1, which is why filled controls use `--clay-ink`). `/login` in `web/admin`
  scores 100 in Lighthouse accessibility and `make -C web/admin check` holds it there.
- **The design system is the stylesheet, not a component library.** The custom
  properties at the top of `style.css` are the contract — colour, radius, shadow,
  spacing. A new component uses those tokens and never invents a literal value;
  if a needed value is missing from the scale, add a token.
- **A key is never typed.** A category code, a programme id, a role code is chosen from
  a list; see §18.
- **The basemap is Leaflet over the tiles named in `libs/ui-map/tiles.json`.** No CDN
  script, no second tile host, no `VITE_TILE_URL`: the Content-Security-Policy names the
  tile host literally and `tools/check_csp.py` compares the two, so an override that
  changed one and not the other would ship a map that draws nothing and reports no
  error ([ADR-0019](docs/decisions/0019-the-basemap-is-leaflet-over-tiles.md)). Map
  markers are real `<button>`s — Leaflet's own are not focusable — and a mapping library
  is code-split so a sign-in screen never downloads it.
- **A tile policy constrains headers that have nothing to do with maps.** The OpenStreetMap
  tile server requires a `Referer` from web pages and answers a client that strips it with a
  `200` whose body is a placeholder reading "403 Access blocked" — no error, an empty map.
  Both apps therefore serve `Referrer-Policy: strict-origin`, never `no-referrer`, and
  `tools/check_referrer.py` fails the build on a policy that would either strip the Referer
  from a cross-origin https request or send more than the origin. A map test asserts that a
  tile response carries no `x-blocked` header; asserting that an image decoded is not enough,
  because the placeholder is a valid image.
- **The visual grammar, stated so it can be checked:**
  - **no container borders** — cards, panels and controls separate by surface and
    radius, and sit apart by shadow. A 1 px `var(--line)` hairline is allowed
    *inside* a surface as a row divider; it is never the outline of a container
  - **warm palette** — sand, terracotta, sage, ochre carry the chrome. Cool hues
    appear only where they *describe a thing* — the sea on a map, an informational
    state — never as surface, border or accent for the interface itself
  - **generous leading and whitespace** — density is the enemy
  - **radius carries hierarchy, and surfaces use tokens** — never square corners;
    `--r-ctl` 14 px for controls and inputs, `--r-lg` 28 px for cards, `--r-xl`
    34 px for the page shell. A literal radius is acceptable only on a decorative
    micro-element with no hierarchical meaning (a 2 px hairline, a bar cap, a
    30 px avatar); it must never appear on a surface, card, control or panel
- **Colour carries meaning, not position.** `.tint-good`, `.tint-warn`,
  `.chip-status.s-ok` and friends are chosen per metric. Never tint by
  `nth-child`: an arbitrary red KPI reads as an error state.
- **Both colour schemes are required.** Every screen must work in
  `prefers-color-scheme: dark`. The dark variant is warm charcoal, not blue-black,
  so the palette still reads as sand-and-clay at night.
- **Every screen must survive 390 px.** Below 560 px, wide tables become stacked
  blocks rather than sideways-scrolling tables, and the nav wraps rather than
  scrolling out of view. A hidden state column or a hidden current page is a bug.
- **Add every new screen to `SHOTS` in `tools/render_mockups.mjs`,** or its image
  will not exist and `--check` will not notice.

### Verifying

```sh
node tools/render_mockups.mjs          # regenerate the images
node tools/render_mockups.mjs --check  # fails if an image is stale
node tools/check_ui.mjs                # every page x 3 viewports x 2 schemes
```

The render check is **byte-exact**, so it is pinned to the Chromium that Playwright
resolves through `package-lock.json`. Two Chromium builds render the same page
identically most of the time and not always — upgrading Playwright means
regenerating all renders in the same commit.

`check_ui.mjs` is the gate that matters. For **every** page under `docs/ui` it
asserts, at 390 / 768 / 1440 px, in light and dark:

- no JavaScript errors
- no external network requests — the screens are self-contained
- no horizontal page overflow
- **no clipped content**

That last one is why the tool exists rather than a manual look. A card with
`overflow: hidden` swallows a too-wide table without ever making the page scroll,
so an overflow check alone reports success while the user sees a truncated
column. This is not hypothetical: it happened, and the overflow check passed.
`sr-only` text and decorative absolutely-positioned pseudo-elements are excluded,
because clipping those is the point.

Both tools need Playwright with a Chromium build. `PLAYWRIGHT_CHROMIUM` forces a
specific binary; otherwise an already-downloaded build is discovered.

## 8. Deployment on this local K3s cluster

- Target: the local K3s cluster, Fleet workspace **`myota`**, in one of two
  namespaces:

  | Environment | Namespace | Fleet bundle | Participant host | Admin host |
  | --- | --- | --- | --- | --- |
  | **test** | `myota-test` | `deploy/fleet/myota-test/` | `myota-test.ea7klk.es` | `myota-admin-test.ea7klk.es` |

  The C4 model is published beside them at **`myota-test-struct.ea7klk.es`**
  ([ADR-0037](docs/decisions/0037-the-c4-model-is-published-as-a-built-site.md)) — a static
  export of `docs/architecture/structurizr/workspace.dsl`, built by
  `.github/workflows/structurizr-site.yml`, browser-checked by
  `tools/check_structurizr_site.mjs`, and deployed by
  `deploy/myota/templates/deployment-structurizr.yaml` from a pinned digest. It is
  documentation, not a service: no database, no API, and no `/v1` route. A model change
  reaches that host only through the image, so the diagrams there are always the model of the
  commit that built them. **Do not commit the export** (`apps/structurizr/site/` is ignored):
  the model is the source and a committed copy would be a second truth. The export needs
  Graphviz as well as the CLI — without `dot` it writes a site that loads and draws nothing,
  which is why the browser check runs before the image is built.
  | production | `myota` | `deploy/fleet/myota/` | not yet | not yet |

  Production's namespace has the same name as the workspace itself — accepted, with the
  costs written down in [ADR-0010](docs/decisions/0010-workspace-and-production-share-a-name.md).

  Both live in the `myota` workspace. The workspace was decommissioned on
  2026-11-27 and is recreated by chunk **F6**.
- **Every chunk deploys to test as soon as it is verifiable** — `myota-test`
  exists before the first feature lands so there is never an excuse to skip it.
  Production is not a target until the test environment is whole.
- Fleet definitions live under `deploy/fleet/<environment>/` and are tracked by a
  `GitRepo` of the same name in the `myota` workspace. Deploys are GitOps: the
  cluster converges to what is committed; nobody applies manifests by hand to
  ship. The repository is public, so the `GitRepo` carries no
  `clientSecretName`.
- **A new workspace needs two objects before it can deploy anything**, both in
  `deploy/fleet/myota/bootstrap.yaml`: the `GitRepo` label
  `fleet.spainip.es/workspace: myota`, and a `BundleNamespaceMapping` named
  `local-cluster` in the workspace that maps that label to the namespace
  `fleet-local`. Without them Fleet matches no cluster, and reports `0/0` with
  no error. `deploy/fleet/README.md` names the three silent non-deploys.
- The chart is **published, not vendored** ([ADR-0011](docs/decisions/0011-chart-published-to-ghcr.md)).
  `deploy/myota` is packaged and pushed to `oci://ghcr.io/myota-platform/charts/myota`
  by the `publish-chart` job in `.github/workflows/deploy.yml`, and every bundle pins
  `helm.version` equal to `deploy/myota/Chart.yaml`. A published version is
  immutable: change the chart, bump the version in both files, merge — the workflow
  refuses to overwrite a version with different content. No bundle carries chart
  files; `tools/check_fleet_bundles.py` rejects a vendored `chart/`, a `.tgz`, a
  `target` or a `clientSecretName` in a bundle, because each one fails silently.
- Secrets live in `deploy/myota/secrets/*.sops.yaml` and are applied by hand
  (ADR-0003); no bundle carries one. Configuration is values and ConfigMaps,
  reconciled by Fleet.
- **The workspace and production are both named `myota`**
  ([ADR-0010](docs/decisions/0010-workspace-and-production-share-a-name.md)).
  Production is not deployed yet; when it is, its workloads and this workspace's
  GitRepos share one namespace. Never `kubectl delete namespace myota` — that is
  production and the deploy intent in one command.
- **Every Fleet bundle sets `helm.atomic: true`, and a failed upgrade still needs the runbook.**
  `atomic` rolls back when *Helm's* wait times out; Fleet's own wait can still leave a release
  `pending-upgrade`, and Helm then refuses every later operation — measured in X19 on Fleet
  v0.16.2, with `atomic` set. The recovery order is in
  [deploy/fleet/README.md](deploy/fleet/README.md#when-a-deploy-fails): `helm history` →
  `helm rollback <last deployed>` → delete the `pending-*` release Secret → delete the Deployment →
  bump `forceSyncGeneration`. Never `helm uninstall`: it is the one operation that would take the
  databases with it, which `keepResources` and the Namespace's `keep` policy exist to prevent.
  `tools/check_fleet_bundles.py` fails when a bundle drops `atomic`.
- **A release stuck `pending-*` is cleared by the watchdog, not by the next available person**
  ([ADR-0029](docs/decisions/0029-a-stuck-release-is-cleared-by-a-watchdog.md)). `fleet-watchdog`
  is a CronJob in the release namespace, every ten minutes, that deletes the **newest** revision of
  any release still `pending-install`, `pending-upgrade` or `pending-rollback` past
  `watchdog.minAgeSeconds` (1200, tied to `timeoutSeconds: 900`). It **deletes the record rather than
  rolling back** — a rollback needs write access to every workload in the namespace, deleting one
  Secret needs `delete` on secrets, and the next Fleet sync applies the corrected bundle anyway.
  `watchdog.dryRun` defaults to **true** and so does an absent `WATCHDOG_DRY_RUN`: a
  misconfigured watchdog must do nothing, never delete release history. Its ServiceAccount can
  `get`/`list`/`delete` **every secret in its namespace** — RBAC cannot scope `list` by label — so
  that grant is the widest any workload holds over secrets here: do not widen it, do not add a
  namespace to `watchdog.namespaces` without a Role written for it, and do not set
  `watchdog.enabled: false` in a bundle (both checkers fail if you do).
  `tools/check_fleet_bundles.py` fails when a bundle exists and its values do not enable the
  watchdog; `deploy/fleet/README.md` "When a deploy fails" names the watchdog before `helm rollback`.
  The manual runbook stays for the case the watchdog must not touch — a release whose
  *replacement* is broken, which the watchdog would otherwise clear every twenty minutes.
- **A published artifact never carries a secret, and a leaked one is deleted, not ignored.**
  `.helmignore` keeps `deploy/myota/secrets/` out of the chart and the `chart` job fails if a
  `secrets/` path is packaged; `.dockerignore` keeps `deploy/` out of the image build context.
  Thirteen chart versions (0.1.0–0.11.1) shipped the SOPS ciphertexts to a public registry before
  that — all deleted from GHCR on 2026-12-02 and verified unpullable (X20). **Deletion is not
  recall**: a copy pulled earlier still exists, so the age recipient must be rotated (**X32,
  #69**) — deferred until production, and enforced there by the next rule. Do not re-publish a
  chart or image that contains `deploy/myota/secrets/`, do not
  downgrade `.helmignore`, and treat "it is encrypted" as a reason to be careful rather than a
  reason to be relaxed.
- **The leaked age recipient is rotated before production is deployed**
  ([ADR-0030](docs/decisions/0030-the-age-recipient-is-rotated-before-production.md)).
  Thirteen public chart versions shipped `deploy/myota/secrets/` and were deleted from GHCR on
  2026-12-02 (X20) — deletion removes the retrieval path, not the copies. The rotation was
  **deferred by the operator, twice** (2026-12-02, reaffirmed with the blast radius measured), and
  what is deferred is a choice about the **shared** recipient: `myota` (7 files) and `bminfo`
  (7 files) hold ciphertexts under it, `infra` names it with no files, `spainip-k3s` still carries
  `REPLACE_WITH_AGE_PUBLIC_KEY`. The deferral is **not** a technical block — the cluster's live
  Secrets can be re-encrypted to a new recipient without the old key
  (`docs/architecture/secrets-and-config.md`, *re-encrypt from the cluster*) — it is accepted until
  production exists and **must be complete before `deploy/fleet/myota/values.yaml` is added**.
  `tools/check_secret_rotation_gate.py` runs in `make checks-static` and fails the build the moment
  a production bundle appears while `deploy/.sops.yaml` still names
  `age1cvpkdlz…` — the recipient that was inside versions 0.1.0–0.11.1. Do not delete that check
  to unblock a production bundle: it is the whole difference between a decision and an omission.
  X32 (#69) stays open until the rotation is done and the old identity destroyed; the operator
  act that no check can see — destroying the key after the soak — is recorded in
  `docs/architecture/secrets-and-config.md`. Deferring nothing else: `.helmignore`, the
  `carries no secrets` packaging step, the `.dockerignore` exclusion of `deploy/` and the gitleaks
  job stay exactly as they are.
- **The records bucket is backed up before production may issue a certificate**
  ([ADR-0020](docs/decisions/0020-backups-are-deferred-until-production.md)).
  `myota-prod-records` holds objects that cannot be regenerated — a certificate the
  participant earned — on one node's one disk, so a lost disk is a lost award. The
  backup is deferred while production has no workloads; `tools/check_backup_gate.py`
  runs in `make checks-static` and **fails the build** the moment
  `deploy/fleet/myota/values.yaml` appears without a backup CronJob, a SOPS-encrypted
  destination credential and a written restore procedure. Landing the production
  bundle therefore forces the choice ADR-0020 leaves open: Hetzner Storage Box with
  restic, an S3 provider with object lock, or native replication on top of either.
  Do not delete that check to unblock a build.
- Hostnames follow the existing cluster convention — `aprs.ea7klk.es` and
  `aprs-admin.ea7klk.es` — so participant and admin are always a pair, never one
  host with two audiences behind a path.
- `IngressRoute` uses `entryPoints: [websecure]` and
  `tls.certResolver: acmeresolver`. There is no cert-manager and no external-dns
  on this cluster; DNS for both test hostnames already resolves to it.
- **Both hostnames serve the API under `/v1`**, routed to the gateway by a second
  `IngressRoute` per host with `PathPrefix(`/v1`)` and an explicit priority above the
  front end's catch-all. Same origin for the app and its API is what keeps the session
  cookie first-party and keeps CORS out of the design.
- **A replayed refresh token is theft after fifteen seconds.** Rotation writes the outgoing hash
  to `auth_session_rotation`; a replay inside the grace window is a browser race and is refused
  without revoking, and a replay outside it kills the session and every access token minted for
  it ([ADR-0022](docs/decisions/0022-refresh-reuse-grace-and-admin-lifetimes.md)). Administrator
  sessions run 2 h idle / 7 d absolute and participant sessions 30 min / 8 h, chosen through
  `Config::session_lifetimes(audience)` — never by changing a shared default, which would give
  both logins the same window. The long administrator window is only defensible because
  destructive operations still require `fresh_until`.
- **TOTP is the only second factor, and the contract says so**
  ([ADR-0023](docs/decisions/0023-totp-is-the-only-second-factor.md)). A challenge offers
  `totp` and `recovery_code`; enrolment offers `totp`. The accepted list exists once, in
  `apps/core/src/auth/mfa_method.rs`, and a unit test asserts the served OpenAPI enums equal it
  in both directions — so a method cannot be promised by the contract and refused at run time,
  which is the defect X11 closed. Do not re-add `webauthn` to an enum as a placeholder: putting
  passkeys back needs all four preconditions in ADR-0023 (an MSRV above 1.85, an accepted
  OpenSSL dependency, an `account_passkey` table keyed by credential id, and an assertion shape
  the contract can carry), not a one-line edit.
- **The circuit breaker is per replica, in the gateway, and counts only transport failures.**
  Five timeouts or connection errors inside ten seconds open it for thirty; an open circuit
  answers `503` `problem+json` without attempting a connection, and one probe after the
  cool-off decides whether it closes. A rate limit would be wrong per replica because the budget
  would multiply; a breaker is right per replica for the same reason
  ([ADR-0005](docs/decisions/0005-horizontal-scaling.md)); a 5xx is not a breaker failure,
  because the upstream answered. Do not move it into Traefik.
- **Evidence is unencrypted at rest, by decision** — Silo is a store we operate, so a
  bucket-level key would live on the same disk as the data it protects
  ([ADR-0021](docs/decisions/0021-evidence-is-unencrypted-because-we-operate-the-store.md)).
  What protects it is access: private bucket, a scoped credential, presigned reads with a
  short expiry, no deletes under `certificates/`. That decision **reverses** when any part of
  the storage path stops being ours — including a backup that leaves this node, which must be
  encrypted before it does. Do not add SSE-S3 or application-layer encryption "for safety"
  without reopening ADR-0021.
- **`core` holds the token signing key and the MFA encryption key**, in the Secret
  `myota-core-signing` (`jwt-seed-base64`, `mfa-key-base64`), applied by hand from
  `deploy/myota/secrets/core-signing.sops.yaml`
  ([ADR-0012](docs/decisions/0012-core-holds-the-keys.md)). Rotating the MFA key
  re-enrols every administrator — the envelope carries no key id. The gateway fetches the public half
  from `core`'s JWKS (ADR-0008), so a key rotation is one `core` deploy and the
  gateway has no copy to update. The MFA key encrypts TOTP seeds at rest: a database
  backup alone yields no working second factor.
- **The first administrator is provisioned out of band**, by
  `core provision-admin` in the running pod. There is no self-service admin
  registration and no flag that relaxes the second factor, because that is the one
  bypass that would make every other control documentary.
- Images are `ghcr.io/myota-platform/myota-new-<service>`, **public**, and every
  workload references one by **digest**:

  ```yaml
  images:
    gateway: ghcr.io/myota-platform/myota-new-gateway@sha256:…
  ```

  - **A service is a Dockerfile.** Every component that publishes has
    `<path>/Dockerfile`, where `<path>` is `apps/<name>` or `web/<name>`, and its image
    is `myota-new-<name>`. The mapping is positional on purpose: adding a Dockerfile is
    the whole act of joining the pipeline, and no list has to be edited.
  - **CI publishes, nothing else does.** `.github/workflows/_image.yml` is the one
    publication path, called by `_service-go.yml`, `_service-rust.yml` and
    `_web.yml`. Each push is tagged `sha-<short>` **and** `main`; nothing deploys
    `main`.
  - **A commit is published once.** If `sha-<short>` already exists, the job skips
    the build and reuses the digest, so a re-run, a retried job or a force push
    creates no second tag and no second image.
  - **The pin is a commit.** After pushing, the job writes the digest into
    `deploy/fleet/<env>/values.yaml` through `tools/pin_image.py` and pushes that
    commit — rebuilt on the latest `main` each attempt, so two services publishing
    on one merge cannot conflict in the same `images:` block. Fleet then reconciles
    it; CI never touches the cluster.
  - **The pin cannot rot.** `tools/check_images.py` fails `make verify` when an
    entry is a tag, names the wrong image, or describes a service with no
    Dockerfile; it also rejects a `:latest` anywhere in `deploy/` and an untagged
    third-party image. A digest edit by hand is a diff, so it is reviewable rather
    than invisible.
  - **Public is proven, not assumed.** The job logs out of GHCR and inspects the
    image anonymously, which is what a kubelet does. A package that came out private
    fails CI instead of a Deployment.

  The repository is public too: nothing here requires an account to read, clone or
  pull.
- **Every package this organisation publishes is public, and it is public because a
  workflow published it.** Measured, not assumed:

  | Published by | Result |
  | --- | --- |
  | a workflow, `GITHUB_TOKEN`, public repository | **public**, linked to the repository |
  | a laptop, personal token, `helm push` / `docker push` | **private, unlinked**, and no API can change it |

  GitHub no longer exposes a way to change a package's visibility: REST has only
  `GET`, `DELETE`, `restore` and `versions` (a `PATCH` returns `404 Not Found`, which
  reads like a permissions problem and is not one), and GraphQL has only
  `deletePackageVersion`. `GITHUB_TOKEN` cannot even read an organisation's packages.

  So the rule is a prohibition, not a step: **publish packages only from a workflow.**
  Never `helm push` or `docker push` from a laptop — that creates a package nothing can
  make public afterwards, and deleting it is the only remedy. The three service
  workflows used to call a visibility endpoint that does not exist, with
  `continue-on-error: true`, so they failed silently on every run; that step is gone.

  ```sh
  make packages-public      # report; exits non-zero if anything is private
  ```

  `deploy.yml` proves the chart's visibility in the job that publishes it: after the
  push it pulls the chart with an empty registry config, so a private package fails the
  workflow rather than a Fleet reconcile an hour later. The failure mode differs by
  package — a private **image** stops a pod with `ImagePullBackOff`, loudly, while a
  private **chart** makes Fleet unable to build the bundle, quietly.
- Six deployable units — `gateway`, `core`, `geodata`, `activity`, `admin-web`,
  `participant-web` — running as twelve workloads: each domain service is
  `-api`, `-worker`, and `-relay` from one image, plus the gateway and the two
  front ends. Replica ranges are in `docs/architecture/README.md`.

### Configuration and secrets are separate stores

**Keep them apart. They have different lifecycles, different reviewers, and
different blast radii, and mixing them destroys both.**

| | Configuration | Secrets |
| --- | --- | --- |
| Files | `deploy/myota/config/*.yaml` — **plaintext** | `deploy/myota/secrets/*.sops.yaml` — encrypted |
| Applied by | **Fleet, automatically** | an operator or pipeline step, deliberately |
| Change is | a reviewable pull request | resealed ciphertext |
| Contains | behaviour: log level, TTLs, endpoints, switches, replica counts | credentials only |

- **Configuration goes through Fleet.** That is the intended path and the right
  default: a change is a diff, a rollback is a revert, and nothing is applied by
  hand.
- **Secrets never go through Fleet.** Encrypted files stay outside the reconciled
  paths. An automated sync that can decrypt is an automated sync that can leak.
- **A DSN goes in the secret store** because it embeds a password. Host, port and
  database name are configuration. If splitting one value across two stores feels
  awkward, use discrete variables instead of one URL — better practice anyway.
- **No key may exist in both** a service's ConfigMap and its Secret. `envFrom`
  resolves the later entry first, so an overlap is a silent precedence bug. CI
  parses both and fails on intersection.
- **A service mounts its own secrets only.** No shared database credentials, no
  duplicated `registry-credentials` per namespace — there is one namespace, and
  images are public.
- **The endpoint is configuration; the credential is a secret.** A value belongs in
  the secret store only when it grants access to something.

### CI credentials are a third store

**GitHub Actions holds credentials for the pipeline, never for the cluster.**

- CI must need **zero stored secrets** to build, test and publish: `GITHUB_TOKEN`
  with `packages: write` covers GHCR, and a deploy is a git commit that Fleet
  reconciles. A workflow that needs a cluster credential means the deploy design
  is wrong.
- When a stored secret is genuinely needed (a real SMTP account for integration
  tests, a module proxy token), put it in a **GitHub environment**, not at
  repository level, and set it with `gh secret set` reading from stdin.
- Never `echo` a secret, pass one as an argument, or write one to the workspace.
- Never use `pull_request_target` with a checkout of the PR head — that gives
  untrusted code the secrets. Fork PRs get none, and that default stays.
- Pin third-party actions to a commit SHA: a mutable tag is a supply-chain path
  into whatever the job can read.

### Never in the repository

Plaintext credentials, private keys, age private keys, bearer tokens, a credential
in a ConfigMap, a secret in a workflow file. Enforced by `gitleaks` in pre-commit
and CI, not by discipline.

See [ADR-0003](docs/decisions/0003-no-sealed-secrets.md),
[docs/architecture/secrets-and-config.md](docs/architecture/secrets-and-config.md),
and [docs/architecture/ci-secrets.md](docs/architecture/ci-secrets.md).

## 9. Separate admin and participant surfaces

Two front ends, two login surfaces, one identity store.

- **Participant:** `POST /v1/auth/login` · audience `participant` · cookie
  `__Host-myota_sid` · MFA optional.
- **Admin:** `POST /v1/admin/auth/login` · audience `admin` · cookie
  `__Host-myota_admin_sid` · **MFA required**.

The audience is a property of the session, enforced server-side by the gateway
against the route class. A participant session presented to an admin route is
rejected because the audience does not match — not because of a role check that
could be misconfigured. The reverse is also true.

Do not "simplify" this into one cookie with a role check. Do not path-scope the
cookies and call it separation: path scoping is enforced by the browser, and a
non-browser client ignores it.

### Two user-administration sections, never one

The console has **two** account-management areas, because they fail differently:

| | Admins | Participants |
| --- | --- | --- |
| Scope | `identity.admins.manage` | `identity.participants.manage` |
| Route | `/v1/admin/identity/admins` | `/v1/admin/identity/participants` |
| Risk | privilege escalation | support error at volume |
| Actor MFA | required, re-auth ≤ 5 min | not required |
| Role grants | yes | **no** — by construction |

- **Do not merge them into one "Users" screen.** A merged list gives an operator
  a single action surface for two activities with different failure modes, and
  makes the escalation path indistinguishable from the support path.
- **You cannot grant a role you do not hold.** Check `granted ⊆ actor_scopes` at
  write time; "has the manage scope" alone is equivalent to root.
- **You cannot remove your own last admin role.**
- **Callsign verification lives only in the participant section.** It is a support
  action, not an authority grant.
- **Deactivation is reversible; hard deletion is a retention job**, never a button
  in either section.

See [docs/architecture/auth-model.md](docs/architecture/auth-model.md).

### The two identity surfaces are disjoint, and only one grants authority

`/v1/admin/identity/admins/**` and `/v1/admin/identity/participants/**` describe two
populations that cannot overlap: an **administrator** is an account holding an open grant
that carries at least one scope; a **participant** holds none. An account appears in exactly
one of the two lists, so an operator never has to work out which page is authoritative.

**The participants surface has no role-grant route at all** — no
`/participants/{id}/roles`, by construction rather than by refusal. A route that existed and
answered 403 would be one an operator could argue with, and one a later refactor could widen.
`identity.participants.manage` therefore cannot confer authority; the Admins surface answers
403 to it, which is the correct answer for a route that does exist.

A callsign decision (verify or reject) **requires a reason**, and the reason is stored,
attributed and shown to the next reviewer. A decision without one cannot be reviewed or
explained to the participant. A rejection leaves the claim `UNVERIFIED`, so new evidence can
reopen it; a verification is not overwritten by a repeat, because the first reviewer's
justification is the record.

### Publishing is where things become immutable

`programme_policy_version` has a database trigger that refuses `UPDATE` and `DELETE`. Not a
missing endpoint — the schema refuses it, so a `psql` session or a future handler cannot
rewrite the rules an award was evaluated under. Superseding is a new draft that becomes a
new version; publishing a draft twice is a 409.

`programme` has one transition per state: `draft → active → archived`. Archiving is final
(an archived programme cannot be edited, re-categorised or published again), emits
`core.programme.archived.v1`, and removes it from the anonymous programme list — which is
what "hidden from participant search" means, enforced by the query rather than by a caller
remembering a filter.

### Destructive administrator actions require freshness

A role grant, a role revocation, an MFA reset and a suspension all require proof, **within
five minutes**, that the session's holder is the person who signed in — both factors again,
at `POST /v1/admin/auth/reauth`. Freshness is `auth_session.fresh_until`, not a claim in the
token, because a stolen token can be replayed and this control exists precisely for that.

A refusal is `403 about:blank#reauth-required`, distinct from `#forbidden`: the caller is
allowed, and has not recently proved who they are. Reads do not require it — asking for a
password to render a page is how a control gets worked around.

## 10. Test-driven development

- Write the failing test first, then the smallest implementation that makes it
  pass, then refactor. A commit that adds behaviour without a test is incomplete.
- Test layers, all runnable locally and in CI:
  - **unit** — pure logic, no I/O;
  - **contract** — service matches `contracts/` OpenAPI and event schemas;
  - **integration** — real Postgres (a container, migrated from the same
    migrations as production), including outbox → pull → job → handler paths;
  - **multi-replica** — the scaling contract: run two or more replicas of the
    component under test, kill one mid-flight, assert no lost or duplicated work
    (see [scaling.md](docs/architecture/scaling.md), Validation);
  - **end-to-end** — through the gateway against a deployed stack.
- Tests are deterministic and independent: no shared mutable fixtures, no
  ordering dependencies, no reliance on wall-clock sleeps.
- **A binary fixture is committed with its source, and a check proves they agree.**
  `apps/geodata/tests/fixtures/named_nodes.osm` is the source; the `.osm.pbf` beside it is
  what the adapter is given. Neither alone is acceptable: a `.pbf` alone is a blob nobody can
  review, and the `.osm` alone makes every test that reads it need `osmium` installed — which
  is a test that skips, and a skipped test is the silence it exists to remove.
  `tools/check_pbf_fixture.py` regenerates the binary from the source and compares the two as
  OPL text (PBF headers embed the writer's version, so a byte comparison would break on an
  osmium upgrade that changed nothing that matters). `make fixture-pbf` regenerates; the check
  form runs in `make checks-static`. Never hand-edit a committed binary fixture.
- CI gates on the full suite; a red test is never bypassed to ship.

## 11. Email flows are security-critical, not plumbing

Every account-lifecycle flow lives in `core`. There is one notification ledger,
one delivery worker, one SMTP credential.

| Flow | Token | Lifetime | Ends with |
| --- | --- | --- | --- |
| Registration → activation | `verify_email` | 24 h | `pending` → `active` |
| Password recovery | `reset_password` | 2 h | new password, all sessions revoked |
| Email change | `change_email` | 2 h | address changed, old address notified |

Rules that must not be relaxed:

- **One token table, one purpose per row.** `verification_token.purpose ∈
  (verify_email, reset_password, change_email)`. A token presented to the wrong
  endpoint is **rejected**, never reinterpreted. Without this, every welcome email
  is an account takeover.
- **Store the hash, never the token.** The raw value exists only in the email.
  A database dump must not allow a password reset.
- **Re-check `email` on use.** If the address changed after issue, the token no
  longer applies — this is what stops an attacker who controls the old address.
- **Single use, and issuing invalidates prior tokens** for the same
  `(account_id, purpose, email)`. Per address, not merely per purpose: the
  address-change confirmation and the notice to the old address must both stay
  live. `WHERE used_at IS NULL` so a race cannot redeem twice.
- **No enumeration.** Registration and recovery-request return identical status
  and body whether or not the address exists, and the work that is measurable —
  the password hash, the network — is done on both paths. A "token row on the
  miss path" is not available: `verification_token.account_id` is a foreign key,
  and bending the schema around a decoy row would be the tail wagging the dog.
- **Email is never sent inline.** Write a `notification` row *and* its
  `notification.send` job in the domain transaction; `core-worker` delivers with
  bounded retries (8 attempts, then `dead`). The token and the email commit
  together. See [ADR-0015](docs/decisions/0015-mail-is-queued-and-has-two-transports.md).
- **Two transports, one of which cannot reach production.** `smtp` is real;
  `maildrop` writes `.eml` files and must be refused when
  `CORE_ENVIRONMENT=production`, in the binary and not only in the values file.
  The chart's default environment is `production` for this reason. **The test
  environment sends through the relay** (`mail.spainip.es:587`), because a flow whose
  mail is written to a file proves the pipeline and not the delivery.
- **A relay's settings are a ConfigMap and its password is a Secret**
  ([ADR-0038](docs/decisions/0038-the-relays-settings-are-configuration-and-its-password-is-a-secret.md)).
  `myota-core-smtp` is rendered by `deploy/myota/templates/configmap-smtp.yaml` and
  carries the host, port, TLS mode, sender and **username**; the Secret of the same
  name holds one key, `password`, applied by hand. A username is a mailbox, not a
  credential, and putting one in a Secret is how a person changing the relay edits the
  wrong object. The password is referenced only when a username is configured — an
  anonymous relay is a supported shape, and a username with no password is a
  combination the binary refuses to start with. `tools/check_smtp.py` reads the
  **rendered** chart and fails on any of: a password in a ConfigMap, settings inline in
  a Deployment, a username with no password, a credential on an anonymous relay, or any
  SMTP value when the transport is not `smtp`.
- **`template` is an allowlisted id**, never caller-supplied text. Otherwise the
  notification system is an open relay.
- **Password reset revokes every session.** A reset means the password was lost or
  compromised; leaving an attacker's session alive defeats it.
- **Email change requires the current password, notifies the old address with a
  one-click cancel, and does not take effect until the new address confirms.**
- **Deliverability is an availability concern.** SPF, DKIM and DMARC on a dedicated
  sending subdomain. If password resets land in spam, users cannot recover
  accounts.

The relay's host, port, TLS mode and sender are configuration (chart values); its
credential is `myota-core-smtp` with `username` and `password`, applied from SOPS
and never committed. See [docs/architecture/email-flows.md](docs/architecture/email-flows.md).

- **Reading the ledger is `audit.read`; changing mail delivery is `identity.admins.manage`**
  ([ADR-0031](docs/decisions/0031-the-administration-reads-split-their-scopes.md)). The
  notification ledger and the suppression list are readable because they hold somebody's mail
  and the platform's history; suppressing or releasing an address is an act on an account. Do
  not collapse the two into one scope — it would let whoever may silence an address also read
  everyone's mail. Support holds neither, and that is intended.
- **A redrive cannot reset `notification.attempts`.** The count is the ceiling that stops an
  infinite retry against a relay that already refused the message; a redrive writes a fresh
  `ops.job` and leaves it alone. A `delivered` notification is a `409`, a queued or sending one
  is a `409`, and the endpoint **requires `Idempotency-Key`**.
- **`ops.idempotency_record` is the idempotency mechanism, and its `scope` is the operation.**
  `apps/core/src/idempotency.rs` is the only implementation: claim with `INSERT … ON CONFLICT DO
  NOTHING` before the work, `status = 0` means in flight (`409` to a concurrent replay), then
  store the response; a replay with the same key and a different request hash is `422
  about:blank#idempotency-key-reused`. Do not add a second mechanism, and do not reuse an
  existing scope string for a new operation — keys are unique within a scope, so two operations
  sharing one would collide.
- **An administrator's own sessions need no administrative scope.** `GET/DELETE
  /v1/admin/auth/sessions[/{id}]` is the caller's own list and the handler asserts the session's
  audience; somebody else's sessions stay behind `identity.admins.manage`. The audit read
  (`…/identity/admins/{id}/audit`) is `audit.read` and answers `404` for an account with no
  administrator role.

## 12. Horizontal scaling is a correctness property

**Any replica must serve any request at any moment, and killing any replica at
any moment must be invisible.** This applies to every workload, including both
front ends. A change that introduces local state, session affinity, or a
per-replica timer is a bug, not a trade-off.

The rules that make it true:

| Concern | Rule |
| --- | --- |
| Session state | In Postgres. Never in process memory, never in a cookie the server cannot verify. |
| Affinity | None anywhere. Do not configure `sessionAffinity` on a Service. |
| Migrations | A pre-deploy `Job` under an advisory lock. A replica never migrates; it verifies the schema version and refuses to start if behind. |
| Scheduled work | `ops.job` with `UNIQUE (kind, scheduled_for)`. Never a timer in a container. |
| Outbox relay | Partition-leased: claim a partition with `FOR UPDATE SKIP LOCKED`, publish that partition in `seq` order. Up to `PARTITIONS` relay replicas. Never "one leader". |
| Event puller | Same partition lease. Duplicates are harmless because the job id is the event id. |
| Rate limiting | Traefik middleware at the single ingress. **Never in the gateway** — in-process counters multiply the limit by the replica count. |
| Uploads | Presigned S3 URLs. File bytes must never traverse an API replica. |
| Object storage | Three buckets per environment on the cluster's Silo server; one credential per environment, never per service. See section 16. |
| Caches | Local, TTL-bounded, never authoritative. No cross-replica invalidation protocol. |
| Real-time | Polling with a cursor or `ETag`. No WebSocket, no SSE, no connection pinned to a replica. |
| DB connections | PgBouncer in transaction mode per database. Application pools are bounded per replica, not per replica count. |

Front ends are static trees: content-hashed asset filenames, `immutable` cache
headers on `/assets/*`, `no-cache` on `index.html`, no server-side rendering, no
database client. They scale on network throughput alone.

Before you declare a change done, answer: *what happens if I run three of these?*
If the answer is "the limit triples", "we migrate three times", "the job runs
three times", or "one replica has the state", the change is incomplete.

Full contract: [scaling.md](docs/architecture/scaling.md),
[ADR-0005](docs/decisions/0005-horizontal-scaling.md).

## 13. Diagrams are part of the change, not documentation debt

The system is described twice, deliberately:

| Representation | File | Authority |
| --- | --- | --- |
| **C4 model** | `docs/architecture/structurizr/workspace.dsl` | **Authoritative.** People, containers, external systems, relationships, deployment. |
| **Mermaid blocks** | inside `docs/**.md` | A projection, for reading in a Markdown file. Rendered by GitHub, no build step. |

**On any decision, change, or implementation that alters what the system is, update
both in the same commit.**

That includes, and is not limited to: adding, merging, splitting, or removing a
service or container; changing a technology choice; adding or removing a database,
table, or relationship; changing a synchronous or asynchronous path; changing
authentication or the audience model; changing the deployment shape, replica
ranges, or a scaling mechanism; adding or removing an external system.

A commit that changes an architectural fact and leaves either representation stale
is **incomplete**, regardless of whether the code works.

### Which diagram to update

| The change touches | Update |
| --- | --- |
| A service, its technology, or its dependencies | `workspace.dsl` containers + `docs/architecture/README.md` flowchart |
| A table, column, or ownership boundary | `workspace.dsl` (if a container changed) + the relevant `erDiagram` in `data-model.md` |
| A synchronous or asynchronous path | `workspace.dsl` relationships + `messaging.md` sequence |
| An event type or delivery rule | `messaging.md` and `contracts/events/` |
| Import stages, states, or the promotion flow | `geodata-imports.md` state and sequence diagrams |
| Login, session, or audience handling | `auth-model.md` sequence |
| Replica ranges, leases, pooling, or autoscaling | `scaling.md` flowchart and tables |
| The deployment environment, namespace, or Fleet workspace | `workspace.dsl` deployment view |

### Rules

- **The DSL is authoritative.** If the Mermaid and the model disagree, the model
  is right and the diagram is stale — fix the diagram, not the model, unless the
  model is genuinely wrong.
- **The published model must be readable, and that is a rule with rules.** A diagram nobody
  can read is a diagram nobody uses. The first published site had paragraphs inside every
  element, which made the boxes dominate and the viewer zoom out until nothing was legible;
  `tools/check_diagrams.py` now enforces what that taught:
  - **every dynamic view declares `autolayout`.** Without it the static export writes every
    element at (0,0) — the boxes stack and the diagram is a knot. This is mechanical, not a
    matter of taste.
  - **an element description is ≤ 60 characters**, a relationship label ≤ 45, a dynamic step
    ≤ 60. The description is drawn *inside* the box, so its length is the box's size. The
    detail belongs here, in `docs/architecture/`, and in the ADRs — not in the picture.
  - **a deployment view includes a subset of instances.** `include *` over a dozen instances
    derives an edge for every pair whose containers relate, so one service relationship becomes
    twelve lines. Split by concern (the request path; anything else) and keep the edge count
    under what one page can show.
  - **a view that cannot be laid out legibly is retired, not published.** Two were: a
    background-work deployment view (eight instances, an edge per instance pair) and a
    data-ownership view (six elements, a label on a box title at both layouts). The facts they
    carried are in `scaling.md` and `data-model.md`, and the README says which view was dropped
    and why — a diagram nobody can read costs more than the paragraph it replaces.
  - Verify the result by **looking at it**: `node tools/check_structurizr_site.mjs` after
    `make structurizr-site`, or the URL form against the deployed host.
- **A new view is cheap; a redrawn picture is not.** Add a Structurizr view rather
  than hand-drawing a new diagram.
- **Every dynamic-view step must be a declared relationship.** The checker enforces
  this, and it exists because a flow diagram that invents a connection is a
  diagram that lies.
- **Diagrams are Mermaid blocks, not committed images.** Do not add `.svg` or
  `.png` *diagrams* to `docs/`. GitHub renders the Mermaid; a committed image of a
  diagram is a second copy that drifts.
- **UI mockups are the exception, and the opposite trade.** GitHub shows `.html`
  as source, so the PNGs in `docs/ui/renders/` are the only viewable form. They
  are committed, they are generated, and they must be regenerated whenever the
  markup or the stylesheet changes:

  ```sh
  node tools/render_mockups.mjs          # writes docs/ui/renders/*.png
  node tools/render_mockups.mjs --check  # fails if a render is stale
  ```

  Screens live in `docs/ui/styles/04-organic/` — see rule 7. Adding a screen means
  adding it to `SHOTS` in the render script, or its image will not exist and
  `--check` will not notice.

  A screenshot taken by hand drifts the moment someone edits the CSS. Use the
  script or the images are wrong.
- **Run the check before committing:**

  ```sh
  python3 tools/check_diagrams.py            # local: report gaps, fail on defects
  python3 tools/check_diagrams.py --strict   # CI gate: Mermaid must be rendered
  python3 tools/check_diagrams.py --full     # CI gate: the DSL must compile too
  ```

  Mockup renders have their own gate: `node tools/render_mockups.mjs --check`.

  `--full` compiles `workspace.dsl` with `structurizr-cli`. **Use it** — the
  heuristic fallback cannot see identifier resolution, view-key syntax, or
  environment matching, and a model that passed heuristics has already shipped
  broken once. Requires a Java runtime and the CLI (`STRUCTURIZR_CLI`, or
  `/opt/structurizr/structurizr.sh`, or on `PATH`).
- **Do not claim the DSL is valid without compiling it.** A check that prints
  success for input it never parsed is worse than no check. The summary line says
  which layer ran — "compiled" or "checked heuristically" — and that difference is
  real.

### Structurizr grammar you will trip over

- **Tags are one comma-separated string**, not separate arguments:
  `"External"`, or `"Element,Database"`.
- **`softwareSystem` has no technology field.** Signature is
  `<name> [description] [tags]`. Only `container`, `component`, `deploymentNode`
  and `infrastructureNode` take technology.
- **The DSL is line-oriented.** `{` must end the line; `deployment s "Live" { include * }`
  is a token error.
- **`!identifiers hierarchical`** makes containers inside a software system
  resolvable only as `<system>.<name>` from outside it. Omitted here on purpose.
- **View keys must match `[a-zA-Z0-9_-]`**, and a deployment view's environment
  name doubles as its key.
- **`theme default` fetches over the network.** Omitted so the file validates
  offline.

### Why this is a rule and not a preference

Two representations drift. The drift is invisible in review, silent in production,
and discovered months later by someone who trusted a diagram. Making the update
part of the commit — and the check part of the gate — is the only version of this
that survives contact with a busy week.

The permanent fix is to generate the Mermaid from the DSL, which needs a Java
runtime in CI. Until then the rule is the mechanism.

See [ADR-0006](docs/decisions/0006-diagrams-as-code.md) and
[docs/architecture/structurizr/README.md](docs/architecture/structurizr/README.md).

## 14. Work is tracked in the project, and every step is recorded in the issue

**Source of work:** [project #3](https://github.com/orgs/myota-platform/projects/3),
linked to this repository. Issues are the work items; each is a chunk small
enough to finish in one sitting and written to be executable without further
briefing.

```
Project fields:  MVP = Admin | Participant | Shared
                 Area = Foundation | Core | Geodata | Activity | Gateway | Frontend | Deploy | Contracts
                 Order = 5 … 260, the intended sequence
```

Chunk keys are stable and used in commit messages: `F1…F7` foundation,
`A1…A8` MVP Admin, `P1…P6` MVP Participant, `X…` findings.

### When you pick up an issue

1. **Move it to In Progress** in the project before touching code.
2. **Comment with the plan** — the files you expect to touch and the acceptance
   criteria you will check. This is the record if the approach changes.
3. **Comment after each completed step.** Not a summary at the end: a line per
   step, with the command run and what it returned. If a step failed and you
   changed approach, say so and why — that is the most useful line in the whole
   issue.
4. **Paste the `Verify` output verbatim in the closing comment**, before closing.
   "It works" is not evidence; the command and its result is.
5. **Close with "Closes #N"** in the commit or PR, so the project moves itself.

### When you find something not in the plan

Create an issue — do not fix it silently and do not leave it in a comment.

- Title it with a finding prefix (`X1`, `X2`, …) or a service prefix.
- Label it: `risk` for a hazard, `decision-needed` for something requiring an ADR,
  `bug` for a defect, plus the MVP label it belongs to.
- Add it to the project with the correct `MVP`, `Area`, and an `Order` near the
  work that surfaced it.
- Link it from the issue that found it ("Found while working #N").

A finding that is real but unrecorded is a finding that will be rediscovered.

### Definition of done for a chunk

- The acceptance criteria in the issue are met, each one demonstrably.
- The `Verify` block was run and its output pasted into the issue.
- If the chunk touched architecture, the Mermaid blocks *and* `workspace.dsl` were
  updated in the same commit (rule 13).
- If it changed a decision, an ADR exists or was amended — see the process in
  `docs/decisions/README.md`.
- Testable behaviour arrived with a test first (rule 10).
- Names and comments follow rule 15: a reviewer should not have to ask what a
  variable is for, or why a non-obvious line is there.
- The test environment reflects it: `https://myota-test.ea7klk.es` and
  `https://myota-admin-test.ea7klk.es` still answer 200 on `/healthz`.

### Commit messages

```
A4 · grant roles with the subset rule

Refs #14
```

The chunk key first, because `git log --oneline` then reads as the plan.

## 15. Clean code: names, comments, and the idioms of the language

**Names carry the design.** A name that needs a comment to explain it is the wrong
name. Say what the thing *is for*, not how it is built or where it came from.

```
// wrong — says nothing about purpose
data, handle, process, tmp, item2, svc, doStuff, result

// right — the reader knows what this is without opening the function
pendingImportRuns, callsignEvidenceToReview, verifyCallsign,
retireEntity, outboxBacklogAge, entityId
```

- **Functions say what they do**, in the imperative: `claimNextJob`, not
  `jobHandler`. If a function needs "and" in its name, it does two things.
- **Booleans read as assertions**: `isPublished`, `hasConfirmedSecondFactor`,
  `canGrantScope` — never `flag` or `status2`.
- **Comments explain *why*.** The code already says what it does. Write the reason
  for the choice, the constraint that forced it, or the invariant being relied on —
  never a restatement of the next line.

  ```
  // wrong
  // increment attempts
  attempts++

  // right
  // Bounded at 8 to match the dead-letter threshold in ADR-0004; the alert fires
  // on the same number, so changing one without the other silences the alert.
  attempts++
  ```
- **Comment the surprising, not the obvious.** A non-obvious workaround always
  gets a comment naming the constraint and, where possible, a link to the issue or
  ADR that explains it. Six months from now the "obvious" fix is what breaks it.

### Go

[The Go Proverbs](https://go-proverbs.github.io/) are the style guide. The ones
that actually bite in this codebase:

| Proverb | What it means here |
| --- | --- |
| *Clear is better than clever.* | If a reviewer has to trace it, rewrite it. |
| *A little copying is better than a little dependency.* | Do not add a module to save fifteen lines. |
| *The bigger the interface, the weaker the abstraction.* | One or two methods. Accept interfaces, return structs. |
| *Errors are values. Don't just check errors, handle them gracefully.* | Wrap with context and `%w`; no bare `return err`; no discarded errors. |
| *Make the zero value useful.* | A struct that works before it is populated needs no constructor. |
| *Don't panic.* | `panic` only for programmer error at start-up, never for input. |
| *Gofmt's style is no one's favorite, yet gofmt is everyone's favorite.* | Non-negotiable — CI fails on unformatted code. |

### Rust

- **[The Rust Style Guide](https://doc.rust-lang.org/style-guide/)** — enforced by
  `cargo fmt --check` in CI. Non-negotiable.
- **[The Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)** on
  naming: types are `UpperCamelCase`, functions and variables `snake_case`,
  conversions follow `as_`/`to_`/`into_` by cost.
- **Express invariants in the type system before writing a comment about them.** A
  newtype and a constructor that validates is worth more than a comment asking the
  caller to be careful.
- **`clippy -D warnings` in CI** — a lint is an argument someone already had and
  wrote down. Do not `#[allow]` without a comment saying why.
- **Document `# Errors`** on any public function returning `Result`, and
  `#[must_use]` on anything whose ignored return value would be a bug.
- **No `unwrap()` outside tests and start-up**, where a failure should be loud and
  immediate.

### What CI already enforces

`gofmt`, `go vet`, `cargo fmt --check`, `cargo clippy -- -D warnings` — in the
per-service workflows. The naming and commenting rules above are not machine-checkable,
which is exactly why they are written down: they are review findings, not lint
findings.

---

## 16. Files live in Silo, under documented buckets

Object storage is the cluster's Silo server (a PGSTY/MInIO fork) in namespace
`silo`, shared with other tenants. Myota is one tenant and holds no administrative
access to it.

- **Three buckets per environment**, named `myota-test-{imports,content,records}`
  and `myota-prod-{imports,content,records}`. One user per environment —
  `myota-test`, `myota-prod` — with policy `myota-<env>-only`. Never one bucket,
  never one credential per service. Reasoning: [ADR-0009](docs/decisions/0009-three-buckets-per-environment.md).
- **A service writes only its own prefix**, inside the bucket its data class lives
  in: `geodata` → `imports/` and `entities/`, `activity` → `logs/` and
  `certificates/`, `core` → `evidence/`. The credential is bucket-scoped, so this is a
  code rule, not a policy one: build `object_key` from ids, in the owning service.
- **Object keys are ids, never user input.** `imports/<uploadId>/source`,
  `entities/<entityId>/<attachmentId>`, `certificates/<issuanceId>`,
  `evidence/<accountId>/<callsignId>/<evidenceId>`. The original filename and the media type
  live in the database. A user-supplied key brings traversal, unicode normalisation
  differences and personal data into a proxy log.
- **An upload is declared, uploaded, then completed — and completed means checked.** The
  declaration mints the key and a presigned `PUT`; completion asks storage what arrived
  (`HEAD` for size and media type) and refuses, deleting the object, when it is not what was
  declared. `callsign_evidence.source` is written only by completion, so a row without one is
  a declaration and never counts as evidence. **Never accept an object key from a client** —
  X23 was exactly that, and it let a callsign be verified against a filename. A verification
  with no completed evidence is refused with `about:blank#evidence-missing` unless the
  reviewer states `allowWithoutEvidence`, which writes
  `identity.callsign_verified_without_evidence`.
- **Two endpoints, and they are not interchangeable.** `S3_ENDPOINT` is the
  in-cluster ClusterIP, for streaming bytes. `S3_SIGNING_ENDPOINT` is the public
  hostname, and it is the only one that can presign: a signature covers its `Host`,
  and a browser cannot reach `silo.silo.svc.cluster.local`. Signing with the wrong one
  fails as `403 SignatureDoesNotMatch`.
- **Path-style addressing, region `us-east-1`.** Silo sits behind one hostname with no
  wildcard ingress rule, so virtual-host addressing fails at TLS.
- **Never return a credential to a caller.** The only client path is a presigned URL
  for one key, one method, one expiry.
- **The imports bucket expires at 30 days**; the other two do not. Anything added to
  `imports/` is expected to disappear, so never store the only copy of something there.
- `python3 tools/provision_silo.py --check` must pass: it holds the inventory, the
  policies and the document to each other. Adding a bucket means editing all three.

Full specification: [object-storage.md](docs/architecture/object-storage.md).
Provisioning: [deploy/silo/README.md](deploy/silo/README.md).

## 17. Three databases, one pooler each, migrations in a Job

Each service owns exactly one database and no table appears in two of them (ADR-0001).

| Database | Owner | Image | Volume |
| --- | --- | --- | --- |
| `myota_core` | `core` | `postgres:16.4-alpine` | 10 Gi |
| `myota_geo` | `geodata` | `postgis/postgis:16-3.4` | 20 Gi — **the only one with PostGIS** |
| `myota_activity` | `activity` | `postgres:16.4-alpine` | 10 Gi |

- **Every service reaches PostgreSQL through its pooler**, `myota-<db>-pgbouncer:6432`.
  The only direct clients are the pooler itself and the migration Job, and both are
  enforced twice: `tools/check_deploy.py` fails if any ConfigMap a workload reads names a
  `-postgres` host, and a NetworkPolicy per database refuses ingress from anything but its
  pooler, the migration Job, and the node (for kubelet probes).
- **Transaction pooling constrains the application.** No advisory lock held across
  requests, no prepared statement outside a transaction, no `SET` that outlives a
  statement. The endpoint ConfigMap carries `DATABASE_POOL_MODE` so the constraint is
  visible where a driver is configured.
- **The connection budget is fixed at 200 / 25 / 500** — `max_connections` on PostgreSQL,
  `DEFAULT_POOL_SIZE` and `MAX_CLIENT_CONN` on PgBouncer. Changing one means changing
  `tools/check_deploy.py` too, so the change is visible in a diff rather than buried in a
  template.
- **A replica never migrates.** The migration Job runs under a session advisory lock, in
  one transaction, as the **application role** — so the objects the service queries are
  owned by the role that queries them. A replica verifies the schema version and refuses
  to start if behind.
- **Every migration is idempotent.** `IF NOT EXISTS` throughout, so applying the set twice
  changes nothing. Verified by object count, not by exit code.
- **Configuration and credentials stay apart.** The Secret holds `superuser-password` and
  `app-password`; the ConfigMap holds host, port, database and user. There is no
  `DATABASE_URL` with a password in it.
- **`tools/check_db_schema.py` holds the DDL to the document in both directions**: every
  table `data-model.md` names exists, and no baseline invents one it does not describe. It
  also asserts no table appears in two databases, and that PostGIS works on `myota_geo`
  and fails on the other two.
- **Append-only tables carry `created_at` and no `updated_at`**, and must say so in the DDL
  with an `-- append-only: <why>` comment. A table with `updated_at` omits the trigger
  silently otherwise.
- **A table that only ever grows has a retention rule, and a job that applies it.**
  `core prune` runs nightly as a `CronJob` in the chart and deletes in batches of a thousand;
  the rules are in [retention.md](docs/architecture/retention.md) and the SQL in
  `apps/core/src/prune.rs`. Two of them are load-bearing: **the newest twenty notifications of
  an account survive whatever their age** ("older than ninety days" alone erases the only
  message a quiet account ever got), and **the outbox is trimmed only by `myota_ops::Store::trim`**,
  which never cuts below a live consumer's acknowledged floor — writing that predicate a second
  time is how the two copies disagree in the direction that discards undelivered events.
  `queued` and `sending` notifications are never deleted: they are work in progress, not history.
  A new table that grows per request, per message or per event needs a line in that document and
  a predicate in the prune, in the same change.

Full detail: [deploy/myota/README.md](deploy/myota/README.md),
[data-model.md](docs/architecture/data-model.md).

## 18. Never typed: a key is chosen from a list

A value that is a key somewhere else is never a text field. A category code is the join
between `core.programme_entity_type` and `geodata.entity_category`; a programme id is a
UUID; a role code is a grant. Asking a person to remember one is how a typo becomes a
second vocabulary word (`sumit`), a grant against nothing, or a 409 nobody can explain.
The pattern is from A10 (#39), and it is the default for every identifier the console
touches.

| Ask | Do not ask |
| --- | --- |
| Which category does this programme accept? | `code:Label`, one per line |
| Which programme is this grant for? | “Programme id (optional)” |
| Which category is the default? | a code typed to match one above |

### The rules

- **The options come from the authoritative list**, not from the screen's memory of it.
  A category comes from `GET /v1/admin/categories`; a programme from `GET /v1/programmes`.
  The control never ships its own copy of the values: A10 shipped an interim list so no
  free-text category field existed for a release, and A9 replaced it with the catalogue.
  The seam was named in the interface while it existed, which is what made replacing it a
  change rather than an archaeology.
- **Show the label and the code.** `Summit (summit)` in a drop-down, `Summit summit ×` as
  a chip. The label is for the person; the code is what the API takes, and an operator
  who only ever sees labels cannot read a log or a support ticket.
- **A set is chips plus one add control, and every change sends the whole set.**
  `PUT …/entity-types` replaces; it is not a list of deltas. The component emits a **new
  array** — a child that mutates the array it was given works until two screens share it.
- **Prevent the refusal the server would give.** The server is still the boundary; the
  screen disables the control and says why, so the person learns the rule instead of a
  409. `CategoryPicker` refuses to remove the last category and refuses to remove the
  default one, with the reason in the control's title.
- **If the refusal names a remedy, the screen must offer it.** The API refuses to remove
  the default category with “change the default before removing it”, and the first version
  of the picker showed that sentence while offering no way to change the default — the
  screen could not carry out its own advice. Advice a screen cannot act on is a dead end
  with a polite message.
- **A list that failed to load is stated, never rendered empty.** An empty drop-down reads
  as “there are none”. `Admins.vue` says the programmes could not be loaded and that a
  programme-scoped grant cannot be made until they do.
- **Never render a raw identifier where a name exists.** A grant shows
  `Summits on the Air`, not `9a4f2c68…`; a short id is the fallback for a name the list does
  not carry, not the default.
- **An interim source of options says so in the interface.** A10 merged a starter list
  with the codes the loaded programmes used, and the screen said so where the list was
  shown. A seam nobody can see becomes a catalogue nobody maintains; naming it is what
  lets the next chunk delete it (A9 did, in one commit).

### The vocabulary is `core`'s, and one code has one name

`category` is a table in `myota_core`, not a convention. A programme's
`programme_entity_type` row carries the code and its own geometry policy; the **label**
lives only in the catalogue, so renaming a category changes what every programme serves.

- **A code is immutable and never deleted.** It is a key in `myota_core` and in
  `myota_geo`, and entities, programmes and awards cite it. Retirement stops new use;
  every existing reference keeps rendering.
- **A programme cannot accept a code the catalogue does not offer or has retired**, and
  the refusal names the code — a 409, not a silent skip, because a programme with an
  unknown code is a programme whose imports cannot classify one entity.
- **Retiring a code a live programme accepts is refused by name.** The refusal names the
  programme and the remedy: archive or re-categorise it first. A draft or archived
  programme does not block retirement — it is not live.
- **The label is optional on the wire and ignored on write**, kept so a client written
  against the older shape still parses. Reading `EntityType.label` from a request is a
  bug: the catalogue is the answer.

### What it does not cover

Fields that are genuinely content stay free text: a name, a description, markdown, a search
box. The rule is about **keys** — values that must match a row somewhere else. A search
field that accepts anything and matches it is doing its job; a category field that accepts
anything is creating one.

### How it is held

Component tests drive the interface rather than the state: that no free-text field exists
for the key, that choosing an option sends the whole set, that the two refusals happen
before the request, and that a failed list is reported. `web/admin/src/components/` and
`src/views/*.test.js` are the examples; the a11y gate in §7 runs over the result.

## 19. An import is staged, reviewed, and published in bounded batches

Geodata enters the catalogue through one pipeline, and the pipeline's guarantees are
mechanisms rather than intentions.

- **Uploads never pass through an API replica.** The API mints a presigned URL for
  `imports/<uploadId>/source`; the bytes go from the client to Silo. The signature covers
  the path, the method and the expiry, which is what confines an upload to its own session.
  Signing uses the **public** endpoint because the signature covers `Host`; reads and
  multipart calls use the in-cluster one. Getting those two backwards fails as
  `403 SignatureDoesNotMatch`, which names nothing.
- **The completion call is the trust boundary.** Size and SHA-256 are declared when the
  session opens and verified by reading the assembled object back. A mismatch is `409` and
  aborts the session; an import must never be the thing that discovers the bytes were wrong.
- **Validation never aborts a run.** A malformed feature becomes an `import_error` row and
  an invalid candidate, so one pass produces a complete report. A self-intersecting ring is
  repaired with `ST_MakeValid` and recorded as a **warning** — the source is usually right
  about where the place is and wrong about the winding.
- **Conflation proposes; a human decides.** A match at or above 0.5 is written `unresolved`
  and blocks publication; below it the candidate is new and needs no decision. Every score
  carries its components and the weights that produced it.
- **The weights are per category, with a per-programme override, and they live in `geodata`**
  ([ADR-0026](docs/decisions/0026-conflation-weights-are-per-category.md)). `conflation_weight`
  resolves `(programme, category)` → `(NULL, category)` → the constants in `processing.rs`, and
  every `reason` records `weightsFrom` so a score stays explainable after a retune. The three
  weights must sum to 1 — the score is a weighted average and the 0.5 threshold was chosen
  against one — and that is a `CHECK` in the table as well as a `400` in the endpoint. Do not
  move them into `core`'s programme policy: its rule catalogue is a closed vocabulary of award
  rules and cannot validate a weight.
- **Publication is one transaction per batch of at most 300.** Entities, provenance, the
  outbox events and the candidate states commit together. A failed batch publishes nothing —
  not a prefix of the events. A run publishes only when every candidate is decided.
- **A remote import is fetched once, from an allowlisted host**
  ([ADR-0027](docs/decisions/0027-a-remote-source-is-fetched-once.md)). `wfs_geojson` and
  `arcgis` are services, not files: the worker fetches the source's `homepage` into
  `imports/remote/<snapshotId>/source`, hashes it and records it as the snapshot, so a remote run
  has the same checksum and replay an uploaded one has. Every check lives in
  `apps/geodata/src/adapters/remote.rs` — https only, exact host in
  `GEODATA_FETCH_ALLOWED_HOSTS` (empty means none), no address literals, **no redirects**, a byte
  ceiling and a timeout — and the NetworkPolicy only narrows the blast radius. Do not fetch from
  an adapter, and do not add a host to an environment's list without deciding that its DNS is
  trusted: the list is by name, so a host that changes hands stays allowlisted.
- **A format with no category field needs `source.default_category`.** KML without
  `ExtendedData`, GPX, shapefile and OSM PBF carry no agreed way to say what kind of place a record
  is, and `properties.category` is the one key the pipeline reads. A file's own category wins; the
  source's default is the fallback that makes those formats import at all.
- **The job is the queue.** `import_run` and its `ops.job` row are written in one
  transaction; the worker claims with `FOR UPDATE SKIP LOCKED` and a lease, so a killed
  replica's job is reclaimed rather than stuck. ADR-0004 is why there is no broker.
- **Cancellation is the status the worker reads between batches.** No `cancelling` state,
  no drain. A cancelled run's candidates are discarded; a published run refuses cancellation
  because its entities exist.
- **A participant proposes; an administrator decides** ([ADR-0032](docs/decisions/0032-a-participant-proposes-and-the-place-arrives-in-draft.md)).
  `proposal` is the one write path a participant has into `geodata`, and it writes **no
  `entity`**: approving is the transaction that applies the change, with the proposal row read
  `FOR UPDATE`, so the decision can happen once. The state machine is in the table's `CHECK`s —
  a `correction` names its entity, a `new_entity` names its programme, name and geometry, a
  decided proposal has a decider and an `open` one has neither, and `withdrawn` has a time and
  no decider. Do not move those rules into the handler; do not add a status without adding it
  to `proposal_status_known` and to `proposal_decision_complete`.
- **A place accepted from a proposal arrives `draft`, and the provenance says `proposal`.**
  Publishing it is its own operation (A18). Do not "helpfully" publish on approval: the policy
  vocabulary has no publish-on-acceptance rule, and adding one here would be a second source of
  truth for when a place becomes visible.
- **A place can be written by hand, and the acts are split by risk** ([ADR-0033](docs/decisions/0033-a-place-can-be-written-corrected-and-published-by-hand.md)).
  `POST /v1/entities`, `PATCH`, and the two attachment routes need `geodata.import`; `POST
  …/publish` needs `geodata.review`, so "may prepare a place" and "may put it live" are different
  permissions. Every accepted act writes `geodata_audit_event`, an edit also writes
  `entity_review`, and a `PATCH` without a matching `revision` is a `409` — never a silent
  overwrite. Publication re-checks the geometry policy and refuses naming
  `geometry.type_not_allowed`; republishing a published entity emits **no** second event.
- **An attachment's bytes never traverse an API replica.** `POST …/attachments` reserves the row
  and minted a presigned `PUT` for the **content** bucket (not `imports`: an attachment lives as
  long as its entity), with the key `entities/<entityId>/<attachmentId>` — derived from ids, never
  from a client's filename. Deleting removes the row first and the object best-effort.
- **A schedule is a row and a tick, not a timer in a container** ([ADR-0034](docs/decisions/0034-a-schedule-is-a-row-and-a-tick.md)).
  `import_schedule` holds the cron; `schedules::tick` (called by the worker, at most every 30 s per
  replica) claims a due slot by inserting an `ops.job` with `scheduled_for` and `ON CONFLICT DO
  NOTHING` — the partial unique index `job_scheduled_slot` is what makes two replicas produce one
  job. `last_run_at` moves even for the replica that lost the race, or it retries the slot forever.
  The cron parser is ours (`apps/geodata/src/schedules.rs`), and **its error is the API's
  refusal** — do not swap in a crate whose message is "expected 5 fields" where an operator needs
  "you sent four".
- **Only a remote source can be scheduled** (`wfs_geojson`, `arcgis`). The run a tick opens carries
  no snapshot because the worker fetches the source itself (ADR-0027); a file that arrives by upload
  has no bytes for a timer to fetch, and a schedule that fires a failing job every night is worse
  than one that cannot be created. A schedule must name a programme.
- **A keyset cursor is written with `Z`, never `+00:00`.** A `+` in a query string decodes to a
  space, so a client that passed the cursor back verbatim received the first page again — silently.
  Use `encode_cursor`; do not hand-roll `format!("{}:{}", timestamp, id)`.
- **`entity_provenance.kind` is the first thing the row says.** `import` names the snapshot and
  the feature, `proposal` names the proposal, `manual` names neither, and a `CHECK` ties each
  kind to the columns it must carry. A provenance row that names a snapshot for a place nobody
  imported is a false attribution — the one defect the table exists to prevent.

The state names are the DDL's (`uploaded`, `running`, `review`, `published`, `failed`,
`cancelled`); `publishing` and `completed` from the design sketch are `running` with
`stage = publish` and `published`. A document naming a state the constraint rejects is a
document that lies — see [docs/architecture/geodata-imports.md](docs/architecture/geodata-imports.md).

## 20. Programme rules are composed from a catalogue

A policy is not a document a person types; it is a set of named rules with typed
parameters, chosen in the console from `GET /v1/admin/programme-rules`.

- **The catalogue is code**, in `apps/core/src/programme_rules.rs`. A rule has an id
  (`group.name`), a one-sentence description, the programme whose published rule inspired
  it, parameters with kinds, defaults and ranges, and the rules it cannot be combined with.
  Adding a rule is a change to that file with a test, in one commit — the same reasoning as
  the role catalogue. A rule that exists as data but not as behaviour is a name.
- **A policy is `{ "items": [ { "rule": …, "params": … } ] }`**, ordered, at least one
  rule, each id once. Everything else is refused with the offending id named: an unknown
  rule, a duplicate, an unknown parameter, a value outside its range, a value outside the
  platform's band or mode list, an excluded pair, a free-form object.
- **The excluded pairs are contradictions, not preferences.** `activation.utc_day_window`
  with `activation.max_duration_hours` says both "bounded by the day" and "bounded by a
  duration"; `activation.one_entity_at_a_time` with `activation.multi_entity_allowed` says
  both "one place" and "several". The server refuses the pair; the composer never offers
  the second half.
- **Validation runs where a policy is written and where it is frozen** — draft creation,
  correction, submission and publication. A draft row can predate a change to the catalogue,
  so submitting and publishing re-check: publishing is the last moment before the rules
  become immutable history.
- **Published versions are never migrated.** A version published before the catalogue keeps
  its original shape, because an award cites it. The console shows such a version as raw
  JSON and says why; a renderer that quietly reformats it would be rewriting history.
- **The console carries no rule vocabulary of its own.** Labels, descriptions, bounds, band
  and mode lists and defaults come from the endpoint. §18's "never typed" applies to rule
  ids exactly as it applies to category codes; a parameter *value* (a number, a ticked band)
  is a value, and typing it is correct.

Decision record: [ADR-0014](docs/decisions/0014-programme-rules-are-a-catalogue.md).

## 21. The log is evidence, so a change to it is a decision

A logged contact is what an award is computed from (ADR-0018), so editing one changes who earned
what — the one place where changing a row changes a public result.

- **The activation's state decides the path** ([ADR-0035](docs/decisions/0035-a-contact-is-corrected-directly-while-open.md)).
  **Open**: the participant `PATCH`es or `DELETE`s the contact directly, because no award has been
  computed yet. **Closed**: `POST /v1/qsos/{id}/corrections` records what should change and why,
  and an administrator decides it. A direct act on a closed activation is a **`409` naming the
  correction route** — the caller is not forbidden, they are at the wrong door. Do not turn that
  into a `403`, and do not let an administrator edit a closed contact directly: a change to a
  public result without a request, a reason and a second pair of eyes is the thing this split
  exists to prevent.
- **The status is part of the `UPDATE`'s `WHERE`, never a check before it.** A check followed by a
  write is a race with the close happening in another request.
- **`qso_correction` is the record for both paths.** A direct edit writes a row already `approved`
  with `changes` = `{before, after}`; a deletion writes one whose `qso_id` is `NULL` (the foreign
  key sets it) and whose `changes` keeps the row as it was. A record that dies with the thing it
  records is not a record — do not restore `ON DELETE CASCADE`.
- **The decision and the change are one transaction**, the correction read `FOR UPDATE`, with the
  `award.evaluate` job queued in the same transaction. Approving without an evaluation is a
  correction that did not take effect.
- **An approval re-evaluates and never revokes.** A certificate already issued stands even when the
  corrected log no longer satisfies the award; withdrawing one is a separate decision with its own
  notification. If revocation is ever added, it is a new ADR, not a line in a handler.
- **`activity.review` is the queue's scope**, held by `platform_admin` and `programme_admin` in
  `core`'s seed — deliberately not `awards.manage`: defining an award and deciding what a log says
  are different acts. The seed is `ON CONFLICT DO UPDATE`, so re-applying the baseline is what
  keeps role scopes current; a scope a contract names and no role carries is a route nobody can
  call.

## Findings from rebuilding this design

These are the concrete problems found in the previous implementation and the
rules that prevent them recurring. The full ledger is
[docs/architecture/consolidation.md](docs/architecture/consolidation.md).

**Twelve applications became four backend codebases.** `activity-notifications`,
`email-worker`, `identity-maintenance`, `geodata-importer`, and `outbox-worker`
each existed to run one loop. Each is now a job kind or a run mode of an
existing service. Pod count is roughly unchanged — what disappears is twelve
CI pipelines and the duplicated outbox/retry/dead-letter code in each.

**Publishing required a broker that duplicated the outbox.** The relay was
already scoped correctly — one instance group per database — but it existed only
to move rows from `ops.outbox_event` into NATS. That is a second durable log in
front of the first, and publication stalled when the broker was down even though
the event was committed. The broker is gone; the relay now writes nothing, and
consumers pull from the log.

**Notifications existed in two databases.** Core had `email_delivery` +
`email_delivery_attempt` + `email_dead_letter` + `email_dead_letter_redrive`;
Activity had `activity_notification` + `activity_notification_redrive`. One
responsibility, two ledgers, two redrive tools. Now: one ledger in `core`.

**Programmes existed twice** — `core.programme` (uuid) and
`core.programme_record` (text), plus `entity_type` in both core and geo. One
concept, three tables. Now: one programme table, one entity-type table, in `core`.

**Legacy monolith tables were never dropped.** `myota_core` still contained
`activation`, `qso`, `award`, and `award_rule` from before the service split.
Those belong to `activity`. A fresh baseline prevents this.

**Two import states had no writer.** `UPLOAD_PENDING` and
`COMPLETED_WITH_ERRORS` were declared in the type and could only be reached by a
direct database update. Errors are a count plus error rows, not a state.

**A message broker duplicated the outbox.** NATS JetStream sat in front of a
durable log the system already had. It cost a stateful server, a PVC, ~250 lines
of client glue, and five restart-recovery test suites — for guarantees the outbox
plus an idempotent job insert already provided. Removed. The one thing it uniquely
gave (decoupling producer availability from consumer progress) is stated openly in
[ADR-0004](docs/decisions/0004-drop-message-broker.md), along with the triggers
that would justify bringing a broker back.

**Three things could not scale past one replica.** The relay was "exactly one
leader per database" — a throughput ceiling and a publication gap on restart. The
gateway rate-limited in memory, so N replicas meant N× the limit. Uploads were
proxied through the API, making its memory proportional to file size. All three
are fixed by rule 12, and the connection wall (600 connections needed at 20
replicas, 100 available) is closed by PgBouncer.

**The contract was declared but never served.** One `openapi.yaml` existed and
nothing exposed it: the gateway had no `/docs` or `/openapi.json` route, and there
was no Swagger UI anywhere in the deployment. API-first was enforced by a script
that compared routes to the file, not by an interface anyone could call. The
gateway now embeds and serves the composed contract with a playground.

**The upload limit contradicted itself.** The contract said 20 MiB; the code
defaulted to 1 GiB. Numeric limits now live in `libs/limits` and are imported by
both the contract generator and the validator.

**Conflation endpoints required only a bearer token**, not the `geodata.review`
scope they documented. Authorization is checked in one place in `core` and
re-exposed by introspection; services do not re-implement role logic.

**A 1 530-row Unicode case-folding table was shipped as data.** Replaced by
`citext` plus a normalised email key column.

---

## Working agreement

- Read this file and the architecture docs before changing anything, and update
  them when a rule changes — an undocumented exception is a bug.
- Prefer the smallest coherent change; keep unrelated refactors out of the same
  commit.
- Report what was verified, not what was intended: paste the command and its
  result when claiming something works.
- When a rule needs to be broken, that is an ADR, not a commit message.
