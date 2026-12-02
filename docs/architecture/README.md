# Target architecture

MyOTA is a programme-agnostic activation platform: participants find eligible
places, activate them, log QSOs, and earn awards; administrators curate the place
catalogue, define programmes, and run award issuance.

This document describes the reconstructed system in `myota-new`. It keeps the
functional scope of the previous implementation and removes the structural
clutter that accumulated around it. The reasoning for each removal is in
[consolidation.md](consolidation.md).

```mermaid
flowchart LR
    subgraph clients["Clients"]
        direction TB
        admin["Admin console<br/>separate login · MFA<br/>audience = admin"]
        participant["Participant app<br/>separate login<br/>audience = participant"]
    end

    gateway["<b>API gateway</b><br/>Chi · Go · stateless<br/>holds the contract<br/>serves /docs"]

    subgraph services["Domain services"]
        direction TB
        core["<b>core</b><br/>identity · roles<br/>programmes"]
        geodata["<b>geodata</b><br/>entities · imports<br/>conflation"]
        activity["<b>activity</b><br/>activations · awards<br/>statistics"]
    end

    subgraph data["Data — one owner each"]
        direction TB
        pooler["PgBouncer<br/>transaction mode"]
        coreDb[("myota_core")]
        geoDb[("myota_geo<br/>+ PostGIS")]
        activityDb[("myota_activity")]
    end

    log[("event log<br/>ops.outbox_event<br/>each service pulls")]
    keys[("core signing keys<br/>JWKS → gateway")]
    tiles[("tile server<br/>raster basemap<br/>host in libs/ui-map")]

    admin -->|HTTPS| gateway
    participant -->|HTTPS| gateway
    admin -.->|"tiles (img-src)"| tiles
    participant -.->|"tiles (img-src)"| tiles
    gateway --> core
    gateway --> geodata
    gateway --> activity
    core --- keys
    core -.- log
    geodata -.- log
    activity -.- log
    geodata -.->|"may this account?"<br/>/internal/authorize| core
    activity -.->|"may this account?"<br/>/internal/authorize| core
    core --> pooler
    geodata --> pooler
    activity --> pooler
    pooler --> coreDb
    pooler --> geoDb
    pooler --> activityDb
```

Dashed arrows are the only asynchronous path: facts produced into a service's own
`ops.outbox_event` and pulled by consumers. There is no broker. The two dashed arrows to the
tile server are the one other exception — a browser loading a basemap image, not a service
call, and the only foreign origin either front end may reach besides the console's storage
host (ADR-0019).

The block above is a Mermaid projection. The **authoritative** description is the
C4 model in [structurizr/workspace.dsl](structurizr/workspace.dsl), which also
carries a container view, two dynamic views, and the deployment view. When the two
disagree, the model is right.

Scaling is a property of every tier — see [scaling.md](scaling.md).

## Shape of the system

Six deployable units — four backend codebases plus two static front ends:

| Unit | Kind | Purpose | Database |
| --- | --- | --- | --- |
| `gateway` | stateless proxy + contract host | Single entry point, routing, edge policy, OpenAPI playground | none |
| `core` | domain service | Identity, sessions, callsigns, roles, programmes, content, **all email flows**, notifications | `myota_core` |
| `geodata` | domain service | Spatial catalogue, imports, conflation, review, provenance | `myota_geo` |
| `activity` | domain service | Activations, QSOs, ADIF import, awards, statistics | `myota_activity` |
| `admin-web` | static front end | Operator interface | none |
| `participant-web` | static front end | Participant interface | none |

Each domain service has **one image and three run modes**:

```
core      →  core-api      (HTTP, stateless, N replicas)
             core-worker   (consumes work jobs, N replicas)
             core-relay    (publishes this database's outbox, exactly 1 leader)
```

The modes share one codebase, one migration set, and one domain library. The old
system shipped twelve separate applications (`activity`, `activity-notifications`,
`activity-worker`, `email-worker`, `geodata`, `geodata-importer`,
`geodata-worker`, `identity`, `identity-maintenance`, `outbox-worker`,
`programmes`, `gateway`) with the outbox relay, idempotency, and dead-letter
logic copied into each. Here that plumbing exists once *per language* — in
`libs/ops/go` and `libs/ops/rust` — parameterised by the service's own database.
Two copies rather than twelve, with a shared conformance suite holding the
behaviour together; see [ADR-0002](../decisions/0002-language-per-service.md).

## A programme's rules

A programme's rules are **composed** from a catalogue — named rules with typed
parameters, chosen in the console — then drafted, corrected, reviewed and published. Only
the draft is editable. The constraint is the point: a reviewer approves specific rules,
and an award is evaluated under a specific published version, so editing either
afterwards would make the approval or the award refer to something that was never
approved or evaluated. A mistake is fixed by superseding, never by rewriting.

```mermaid
sequenceDiagram
    autonumber
    actor Admin as Administrator
    participant Console as admin-web
    participant API as gateway
    participant Core as core
    participant DB as myota_core
    participant Geo as geodata
    participant Act as activity

    Admin->>Console: Composes the rules from the catalogue
    Console->>API: GET /v1/admin/programme-rules
    API-->>Console: the catalogue — ids, parameters, bounds, exclusions
    Admin->>Console: Corrects a draft's rules
    Console->>API: PATCH /v1/admin/programmes/{id}/policy-drafts/{draftId}
    API->>Core: programmes.manage + fresh session
    Core->>DB: UPDATE rules WHERE status = 'draft'
    Note over Core,DB: A submitted or approved draft refuses the write:<br/>the approval referred to the rules as they were.
    Admin->>Console: Publishes the programme
    Console->>API: POST /v1/admin/programmes/{id}/publish
    Core->>DB: status = active + outbox event, one transaction
    Core-->>Geo: geodata pulls core.programme.published.v1
    Core-->>Act: activity pulls core.programme.published.v1
    Admin->>Console: Publishes a new policy version
    Console->>API: POST /v1/admin/programmes/{id}/policy-drafts/{draftId}/publish
    Core->>DB: revision + 1, the version row, the outbox event — one transaction
    Core-->>Geo: geodata pulls core.programme.updated.v1 and replaces its cache
    Core-->>Act: activity pulls core.programme.updated.v1 and replaces its cache
    Admin->>Console: Reviews what changed
    Console->>API: GET /v1/admin/programmes/{id}/policy-versions
    API->>Core: newest first
    Core->>DB: SELECT ... ORDER BY (published_at, id) DESC
```

Published versions are immutable — a trigger raises on `UPDATE` and `DELETE` — and
the public read serves only the current one. The sequence above is the Mermaid
projection of the `ProgrammePublish` dynamic view; the model is authoritative.

## The three databases are the service boundaries

This is the central simplification. The previous design had four domain services
sharing three databases, so `identity` and `programmes` both wrote `myota_core`
and neither could claim sole ownership. That is why ownership rules had to be
restated in prose and policed after the fact by a lint script
(`tools/check-database-ownership.mjs`).

Here, **one service owns one database, and nothing else may connect to it.**

| Database | Extension | Owned by | Holds |
| --- | --- | --- | --- |
| `myota_core` | — | `core` | Accounts, credentials, sessions, MFA, callsigns, roles, programmes, content, policy, jurisdiction, notifications |
| `myota_geo` | `postgis` | `geodata` | Entities, geometry, categories, media, sources, snapshots, imports, candidates, conflation, review, audit |
| `myota_activity` | — | `activity` | Activations, QSOs, corrections, log imports, award definitions, requests, issuances, statistics, work jobs |

Identity and Programmes live together because they are one bounded context:
programme configuration *is* authorization input. An `account_role` is scoped to
a programme and can be narrowed to a subset of its role's scopes. Split across two
services on one database, every role check becomes a cross-service call that cannot
be transactional. Merged into `core`, the check is a join.

Cross-database links are opaque identifiers — `entity_id`, `programme_id`,
`account_id` — with no foreign keys and no distributed transactions. Ordering
and consistency come from the event log, not from the database engine.

## Integration

Services integrate asynchronously through **a durable event log in Postgres**, not
a message broker. Every service writes its committed events to its own outbox in
the same transaction as the domain change; consumers read them through an internal
HTTP feed with durable per-partition cursors. Work that needs competing consumers
uses a job table with `FOR UPDATE SKIP LOCKED` rather than a queue server.

Synchronous HTTP between services is not used to compose a user response. A
screen that needs two domains makes two calls from the front end. Three narrow
synchronous calls are permitted because they are integrity or authorization
checks rather than composition — scope introspection, entity geometry at
activation close, and deletion impact — each with a 2 s timeout and a documented
fallback. A chain of more than one synchronous hop is forbidden.

Two **public** reads are the exception that is not one: `geodata` reads `core`'s category
vocabulary and programme slugs over HTTP, cached for five minutes. They are not composed
into a user response — they validate a write and resolve a filter — and they are reads of
what a browser already fetches, so caching them cannot make an authorisation decision stale.

There is no NATS, no Redis, no RabbitMQ. The reasoning — including what it costs —
is in [ADR-0004](../decisions/0004-drop-message-broker.md) and
[messaging.md](messaging.md).

### Event contract

Events are CloudEvents-shaped and versioned in `contracts/events/`, one JSON
Schema per type, catalogued in `contracts/events/index.json`. This table and that
directory are checked against each other by `tools/check_events.py` — an event in
one and not the other fails the build.

| Event | Producer | Consumers |
| --- | --- | --- |
| `core.account.created.v1` | core | activity |
| `core.account.closed.v1` | core | activity, geodata |
| `core.programme.published.v1` | core | activity, geodata |
| `core.programme.updated.v1` | core | activity, geodata (replaces the cached rules and categories) |
| `core.programme.archived.v1` | core | activity, geodata |
| `core.role.changed.v1` | core | activity, geodata (invalidate cached scopes) |
| `core.notification.requested.v1` | any service | core (the only sender) |
| `geodata.entity.published.v1` | geodata | activity |
| `geodata.entity.retired.v1` | geodata | activity |
| `geodata.import.completed.v1` | geodata | core (admin notification) |
| `activity.activation.closed.v1` | activity | core |
| `activity.award.issued.v1` | activity | core (notification) |

Two entries here disagreed with `messaging.md` before the contract set was written:
`activity.activation.started.v1` was listed with no consumer and no schema, and
`geodata.entity.published.v1` was said to feed a search index that this design does
not have. Both were removed. `messaging.md` is the specification; this table
describes it.

### Delivery rules

Every consumer assumes **at-least-once** delivery. The job id *is* the event id and
the insert is `ON CONFLICT DO NOTHING`, so a duplicate is a no-op rather than a
deduplication problem.

Ordering is per subject: `partition = hash(subject) % PARTITIONS`, and each
partition is consumed in `seq` order. Cross-aggregate ordering is not promised.

Retention is bounded by two rails — a 14-day ceiling and an ack floor reported by
live consumers — so the producer never trims past a consumer that is still
working. Lag is a metric, not a queue depth. See [messaging.md](messaging.md).

## The gateway owns the contracts

The previous gateway was a dumb proxy, and each service kept its own copy of the
OpenAPI document. Nothing served it, so the API-first rule was aspirational —
there was no Swagger UI anywhere in the deployment.

Here the gateway is the **only** holder of the contract set:

```
contracts/
  public.openapi.yaml      composed document — what the playground shows
  core.openapi.yaml
  geodata.openapi.yaml
  activity.openapi.yaml
  events/                  event schemas
```

- `GET /openapi.json` returns the composed document.
- `GET /docs` serves an interactive playground (Scalar or Swagger UI) with
  authorisation, try-it-out, and per-service filtering.
- Each service serves `GET /internal/openapi.json` for build-time composition and
  contract tests only; it is never exposed through the gateway.

Because the gateway compiles the contracts into its binary, a routing change and
a contract change land in the same commit and cannot drift.

See [gateway-and-contracts.md](gateway-and-contracts.md).

## Separate logins for admins and participants

Two front ends, two authentication surfaces, one identity store.

| | Participant | Admin |
| --- | --- | --- |
| Login entry | `/v1/auth/*` | `/v1/admin/auth/*` |
| Session cookie | `__Host-myota_sid` | `__Host-myota_admin_sid` |
| Token audience | `participant` | `admin` |
| Second factor | optional | **required** (TOTP) |
| Session lifetime | 30 minutes idle / 8 hours absolute | 2 hours idle / 7 days absolute |
| Requires role | any active account | active role with `admin.*` scope |
| Cookie path | `/` | `/` (audience-checked, not path-scoped) |

An admin session presented to a participant endpoint is rejected because the
audience does not match — not because of a role check that could be misconfigured.
The reverse is also true. Both audiences are issued by `core`, from the same
`account` table, so an operator can hold both an admin and a participant session
in one browser without either leaking into the other.

See [auth-model.md](auth-model.md).

## Email: registration, activation, recovery, address change

All four account-lifecycle flows live in `core` and share one primitive — a
single-use, hashed, expiring token bound to one account and one purpose.

| Flow | Token lifetime | Ends with |
| --- | --- | --- |
| Registration → activation | 24 h | account `pending` → `active` |
| Password recovery | 2 h | new password, **all sessions revoked** |
| Email change (two-sided) | 2 h | address changed, old address notified with a cancel link |

Nothing is sent inline. The handler writes a `notification` row and its
`notification.send` job in the same transaction as the domain change, and
`core-worker` delivers it with bounded retries. The token and the email therefore
commit together: if the send fails, the token still exists and a resend works. The
transport is SMTP, or `maildrop` — a test-only file transport that the binary
refuses in production ([ADR-0015](../decisions/0015-mail-is-queued-and-has-two-transports.md)).
The test environment sends through a real relay (`mail.spainip.es:587`); its settings are
the `myota-core-smtp` ConfigMap and its password is the Secret of the same name, so a new
relay is a reviewable diff and a rotated password is a hand-applied secret.

Two properties are load-bearing and easy to lose:

- **No enumeration.** Registration and recovery-request return an identical
  status and body whether or not the address exists, and the measurable work —
  the password hash — is done on both paths.
- **No flow reuse.** A `verify_email` token presented to the reset endpoint is
  rejected, not reinterpreted. Without that, every welcome email is an account
  takeover.

The legacy implementation had no email-change flow at all, so an address change
meant abandoning the account. It now requires the current password, notifies the
old address immediately with a one-click cancel, and does not take effect until
the new address confirms.

See [email-flows.md](email-flows.md).

## Geodata imports are kept, simplified

The import capability is the most valuable and most intricate part of the system,
so it is preserved — but collapsed from nine persisted stages to five, and from
three separately deployed processes (`geodata`, `geodata-worker`,
`geodata-importer`) to one service's worker mode.

```
Upload ──► Normalise ──► Validate ──► Conflate ──► Review ──► Publish
 (S3)      (adapters)   (bounded)    (scoring)   (admin)    (atomic)
```

Source adapters (who produced the data): `PARKSERVE_US`, `OSM`, `GOVERNMENT_GIS`,
`MANUAL`. Input formats (what the bytes are): GeoJSON, WFS GeoJSON, ArcGIS
FeatureServer JSON, KML, GPX, zipped Shapefile, OSM PBF, CSV+WKT. An adapter maps
one or more formats to the normalised feature stream.

Heavy parsing and geometry work runs in `geodata-worker`; the API only creates
runs and serves status.

See [geodata-imports.md](geodata-imports.md).

## Activations: what a log records, and what it refuses to

`activity` owns `myota_activity`: activations, contacts, and the facts awards are computed
from. It is the only domain service written in Go (ADR-0002), and the only one that verifies
participant tokens itself — the gateway is not in the path of an internal call, and a service
that trusts a proxy's header is one deployment mistake from accepting anything.

```
POST /v1/activations                    start, capturing the place as it is now
POST /v1/activations/{id}/qsos          log one contact, idempotent on clientQsoId
POST /v1/activations/{id}/close         end it, publish activity.activation.closed.v1
GET  /v1/activations/{id}               the activation and its log
GET  /v1/activations?status=active      the caller's own, newest first
```

Three rules carry the weight.

- **An activation is attributed or it is not written.** The callsign must be the caller's and
  verified; `core` answers that (ADR-0017). A refusal, an unreachable `core`, or a missing
  service credential all refuse the start.
- **The place is captured at start.** `entity_name` and `entity_elevation_m` are copied from
  the catalogue, so renaming a park in 2027 does not rewrite a 2026 log.
- **A retried contact is one contact.** The logging screen generates a `clientQsoId`, and the
  insert is `ON CONFLICT (activation_id, client_qso_id) WHERE client_qso_id IS NOT NULL DO
  NOTHING` — the retry that matters is the one where the first request succeeded and the
  response was lost. Counts and points are recomputed from the rows, never incremented.

Points are a **baseline table** in `apps/activity/internal/points`: band weight × mode weight,
readable in one file. A programme's composed rules (ADR-0014) are what an award will actually
be evaluated against, and that is P6's job; until then a contact made is a contact scored, and
an unknown band or mode scores one rather than zero.

## Awards: a closed vocabulary, evaluated by a job

An administrator defines an award against a programme; a participant's progress is computed
from their own closed activations; a satisfied award is issued as a certificate.

```
POST   /v1/admin/awards                 define (awards.manage, asked of core)
PATCH  /v1/admin/awards/{id}            rename, re-rule (bumps the version), activate, archive
GET    /v1/awards[?programmeId=]        the active awards
GET    /v1/awards/{id}/progress         this account's stored evaluation
POST   /v1/awards/{id}/requests         claim it — 409 with the numbers when unmet
GET    /v1/awards/mine                  issued certificates
GET    /v1/awards/mine/{issuanceId}     a presigned URL, valid ten minutes
```

- **The rules are a closed vocabulary** (`at_least`, `all`, `any` over seven metrics),
  validated where a definition is written. A misspelled metric is a `400`, not an award that
  never fires — the same reasoning as `core`'s programme rules (ADR-0014).
- **Progress is a stored row**, keyed `(award_id, account_id)` and written by upsert, so a
  re-run cannot duplicate it. Closing an activation writes one `award.evaluate` job in the same
  transaction; the worker claims it and evaluates every active award of the programme once.
- **Nothing approves an award.** The conditions are a computation over the participant's own
  log; a human in that path would be approving arithmetic. A satisfied request issues at once.
- **The certificate is an SVG in the records bucket**, not a row: a document in a database is a
  document every query pays for. The download is a presigned URL with a ten-minute life, and the
  key carries a random component, so nothing about an award or an account reveals it.

## The public catalogue: reads, and tiles that are data, not a basemap

Participants and anonymous visitors read the published catalogue through `geodata`:

```
GET /v1/entities?q=&bbox=&programme=&category=&cursor=&limit=
GET /v1/entities/{id}
GET /v1/tiles/{z}/{x}/{y}.mvt
```

Three properties are load-bearing.

- **Published means published.** A `draft` or `in_review` entity answers `404` to anyone
  without the `geodata.review` scope — not `403`, because "this exists but you may not see
  it" is itself a statement about a catalogue that has not been announced. Asking for
  `?status=draft` without the scope is refused rather than silently downgraded.
- **The list is not the detail.** A list row carries the centroid and no geometry: a map
  viewport of 200 places should not be 200 polygons. The polygon is one request away, and
  the shapes a map actually draws come from tiles.
- **Tiles are `ST_AsMVT`.** No tile server of ours, no pre-rendered cache to invalidate:
  PostGIS builds the MVT from the published catalogue with a `GiST`-backed `&&` on the
  geometry and `ST_AsMVTGeom` to clip. The features are ordered by `id` before aggregation, so
  the same `z/x/y` produces the same bytes — which is what makes a strong `ETag` and a `304`
  possible. These are *data*, drawn on top of a basemap that is somebody else's: both front
  ends use Leaflet over raster tiles from the host named in `libs/ui-map/tiles.json`
  (ADR-0019).

Two lookups reach `core` synchronously, both cached for five minutes and both public reads of
data an administrator set: the category vocabulary (`GET /v1/categories`) and the programme
slugs (`GET /v1/programmes`, so `?programme=pota` can become the uuid `entity.programme_id`
holds). They are not in the "three narrow internal calls" below because they are not
authorised calls: they read what any browser can read, and a cache miss degrades to a named
error rather than to an unvalidated import.

Measured at 10 000 published entities, on the cluster's PostGIS, with the indexes the
baseline creates: a selective bounding box is 0.15 ms, the same box over the whole country
(which sorts every row) is 6.2 ms, a text search is 2.7 ms, and a zoom-8 tile is 0.19 ms.

## Files live in Silo

Object storage is not a detail of the import pipeline — it holds five classes of
bytes with five different lifetimes, on a server shared with other tenants of this
cluster. Six buckets, three per environment, one credential per environment:

| Bucket | Holds | Lifetime |
| --- | --- | --- |
| `myota-<env>-imports` | import sources, log files | 30 days |
| `myota-<env>-content` | entity attachments | as long as the entity |
| `myota-<env>-records` | award certificates, callsign evidence | permanent; certificates write-once |

Uploads never traverse an API replica: the service mints a presigned URL for one
key and the browser sends the bytes straight to storage. That URL must be signed for
the public hostname, because the signature covers it and a browser cannot resolve a
ClusterIP.

Full detail, including the addressing rules and the permission policies:
[object-storage.md](object-storage.md).

## Deployment

Fleet workspace `myota` on the local K3s cluster, in namespace `myota-test` for
the test environment and `myota` for production.

| Environment | Namespace | Participant host | Admin host | C4 model |
| --- | --- | --- | --- | --- |
| test | `myota-test` | `myota-test.ea7klk.es` | `myota-admin-test.ea7klk.es` | `myota-test-struct.ea7klk.es` |
| production | `myota` | — | — | — |

The C4 model is published as a static export of
[structurizr/workspace.dsl](structurizr/workspace.dsl); see
[structurizr/README.md](structurizr/README.md#published-httpsmyota-test-structea7klkes).

Participant and admin are always a **pair of hostnames**, never one host with two
audiences behind a path — the same convention as `aprs.ea7klk.es` and
`aprs-admin.ea7klk.es`.

```
gateway            2      stateless; Traefik owns rate limiting and retries
core               2      core-worker    1      core-relay     1   core-puller 1
geodata            2      geodata-worker 1      geodata-relay  1
activity           2      activity-worker 1     activity-relay 1
admin-web          2      participant-web 2
```

Replica counts are **fixed values in the chart**, not autoscaled — there is no HPA.
The ceiling each workload supports, and the reason for it, is in
[scaling.md](scaling.md); raising a count is a value change and a deploy.

**Every workload is horizontally scalable with no session affinity.** Any replica
serves any request; killing one is invisible. The mechanisms — partition-leased
relays, idempotent consumers, a pre-deploy migration Job, schedule uniqueness,
PgBouncer for connection budgeting, presigned uploads that keep file bytes off the
API — are the contract in [scaling.md](scaling.md) and
[ADR-0005](../decisions/0005-horizontal-scaling.md).

The front ends are static trees with content-hashed assets and immutable cache
headers, so they consume no database connections and scale on network throughput
alone.

Configuration comes from ConfigMaps; secrets from SOPS-encrypted files applied
by an operator workflow. Sealed Secrets is not used — see
[secrets-and-config.md](secrets-and-config.md).

### A release stuck mid-upgrade clears itself

A `helm upgrade --wait` that Fleet abandons leaves the release record `pending-upgrade`, and Helm
then refuses every later operation on it — so the corrected bundle cannot land and the environment
waits for a person. `atomic: true` narrows that window; it does not close it (measured in X19 on
Fleet v0.16.2). `fleet-watchdog` (ADR-0029) closes it:

```mermaid
flowchart TD
    A[Fleet starts a helm upgrade] --> B{Helm's wait expires?}
    B -- no --> C[revision deployed]
    B -- yes --> D[newest revision left pending-upgrade]
    D --> E[fleet-watchdog runs every 10 minutes]
    E --> F{age >= watchdog.minAgeSeconds<br/>1200 s = 2 x timeoutSeconds}
    F -- no --> G[a deploy in progress: leave it alone]
    F -- yes --> H{dryRun?}
    H -- true --> I[log: would clear a stuck release]
    H -- false --> J[delete the pending Secret]
    J --> K[log: cleared 1]
    K --> L[next Fleet sync installs<br/>no helm rollback, no person]
    C --> E
```

- **It deletes the record; it does not roll back.** A rollback re-applies the previous revision's
  manifests and needs write access to every workload in the namespace. Deleting one Secret needs
  `delete` on secrets, and the state that results — no pending record — is the one the next sync
  needs anyway.
- **Only the newest revision per release, and only the three `pending-*` statuses.** A record with
  no `status` label is skipped: the decision is about a state, and an unknown state is not a stuck
  one.
- **Dry run is the default in the chart and in the program.** An absent `WATCHDOG_DRY_RUN` means
  "do not act", so a misconfigured watchdog is a watchdog that did nothing.
- **Its ServiceAccount can `get`, `list` and `delete` every Secret in the namespace.** RBAC cannot
  scope `list` by label, so Helm's records cannot be singled out. That is the cost of the decision
  and it is why the grant is written down rather than assumed; the workload has no listener, no
  shell, a read-only root filesystem and runs non-root.
- **The runbook stays** for the case the watchdog must not touch: a release whose *replacement* is
  broken would otherwise be cleared every twenty minutes while Fleet retries it.

## Non-goals

Deliberately not carried forward:

- OIDC federation with external providers (a single provider hook remains, disabled by default).
- The public-registration-disabled response shape from the legacy API.
- Cases where the same concept exists in more than one service.
- Any synchronous service-to-service dependency in a user request path.
- Any message broker. The outbox is the log; consumers pull from it.
