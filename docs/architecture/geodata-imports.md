# Geodata imports

The import pipeline is the most valuable capability in the system and the most
convoluted in the legacy implementation. It is preserved in full, with the state
machine collapsed from eleven states to five and one worker process instead of
three.

## Pipeline

```mermaid
sequenceDiagram
    autonumber
    actor Admin
    participant API as geodata-api
    participant S3 as object storage
    participant W as geodata-worker
    participant DB as myota_geo

    Admin->>API: POST /v1/imports (source, programme, filename, size, checksum)
    API-->>Admin: uploadId + presigned part URLs
    Admin->>S3: PUT each part (file bytes never touch the cluster)
    Admin->>API: POST /v1/imports/{id}/complete (part etags)
    API->>DB: verify size + checksum, insert import_run and ops.job<br/>in one transaction
    API-->>Admin: 202 queued

    W->>DB: claim job (FOR UPDATE SKIP LOCKED)
    W->>S3: stream the object
    W->>W: normalise → validate → conflate
    W->>DB: write import_candidate + import_error, status = review
    W->>DB: mark job done

    Admin->>API: POST /v1/imports/{id}/promote (≤300 candidates)
    API->>DB: promote atomically, write entity + provenance + outbox
    API-->>Admin: 200 completed
```

Five stages. Upload and publish are driven by the administrator; normalise,
validate and conflate are the worker's job.

### Stage 1 — Upload

The API **mints presigned URLs**; the browser uploads file bytes directly to
object storage. The API never carries the bytes and never holds the file in
memory.

```
POST   /v1/imports                 { sourceId, programmeId, filename, size, checksum }
     → 201 { uploadId, parts: [{ partNumber, url, expiresAt }] }

PUT    {presigned url}             browser → S3 directly (not through the cluster)
     → ETag per part

POST   /v1/imports/{id}/complete   { parts: [{ partNumber, etag }] }
     → API verifies size + checksum against the session, then enqueues the job
DELETE /v1/imports/{id}            abort
```

This is a scaling decision as much as a performance one: proxying a 1 GiB file
through `geodata-api` would make the API's memory and bandwidth proportional to
file size rather than to request count, so adding replicas would not make one
upload faster. With presigned URLs the API's cost per upload is a few hundred
bytes of JSON regardless of file size.

The URL is minted for one key — `imports/{uploadId}/source` — and the SigV4
signature covers the path, the method and the expiry. A client that edits the path
invalidates the signature, which is what confines an upload to its own session. There
is no bucket policy involved and there could not be one: the bucket is private and is
reached only through presigned URLs. The completion call is the trust boundary — size
and checksum are verified there against the values recorded at session creation, and
the run is rejected if they do not match.

The object is up to 1 GiB and lives in the environment's `imports` bucket, which
expires its contents after 30 days. See [object-storage.md](object-storage.md).

Limits, stated once and enforced in one place:

| Limit | Value | Enforced at |
| --- | --- | --- |
| Single file | 1 GiB | upload session creation |
| Part size | 8–64 MiB | part upload |
| Parts per upload | 10 000 | session creation |
| Session lifetime | 24 h | database TTL + sweeper |

The legacy system declared a 20 MiB cap in the OpenAPI contract while the code
defaulted to 1 GiB. A single constant in `libs/limits` is imported by the
contract generator and the validator, so the contract cannot disagree with the
enforcement.

### Stage 2 — Normalise

The worker streams the object from S3 through the adapter for its format and
emits a normalised feature stream. Nothing is buffered whole.

| Format | Adapter | Parser |
| --- | --- | --- |
| GeoJSON / FeatureCollection | `geojson` | streaming |
| WFS GeoJSON | `wfs` | streaming + paging |
| ArcGIS FeatureServer | `arcgis` | streaming + paging |
| KML | `kml` | streaming |
| GPX | `gpx` | streaming |
| Shapefile (zip) | `shapefile` | streaming per `.shp` record with `.dbf` join |
| OSM PBF | `osm_pbf` | streaming, tag filter applied at read |

Each adapter produces `(source_feature_id, geometry, properties)`. Reprojection to
EPSG:4326 happens here; the database only ever stores 4326.

### Stage 3 — Validate

Per feature, bounded and cheap:

- geometry is non-empty and topologically valid (`ST_IsValid`);
- the geometry type is allowed by the programme's `geometry_policy`;
- the feature lies inside the configured area of interest, if one is set;
- required tags are present for the entity type;
- the source has a licence that permits redistribution (for remote fetches).

Failures do not abort the run. They become `import_error` rows and the candidate
is marked `invalid`, so the operator sees a complete error report after one pass
rather than discovering problems one at a time.

### Stage 4 — Conflate

For each valid candidate, find published entities within a distance band using the
GiST index, then compute a similarity score and store it with a **reason payload**
so the reviewer can see *why* a match was proposed.

The score combines name similarity (`pg_trgm`'s `similarity`, the index behind
catalogue search), distance and type agreement. **A match scoring at or above 0.5 is
written as `unresolved` and blocks publication until a reviewer decides it**; anything
weaker is not recorded at all, because a row per candidate would make every import look
like it needs thousands of decisions.

The weights are currently constants in `processing.rs` — 0.5 name, 0.4 distance, 0.1 type —
and every `reason` payload records them, so a score is reproducible. The design says they
belong to the programme's policy, which needs a projection of `core`'s policy versions;
that is filed as a follow-up rather than pretended.

```sql
-- candidate set: bounding-box prefilter, then exact distance
SELECT e.id, ST_Distance(e.centroid, c.geom) AS metres
  FROM entity e
 WHERE e.status = 'published'
   AND e.centroid && ST_Expand(c.geom, $radius)
   AND ST_DWithin(e.centroid, c.geom, $radius);
```

`conflation_candidate` stores the finished `score` plus the components that produced it:

```
conflation_candidate
  score         numeric      the computed similarity
  reason jsonb { nameSimilarity, centroidDistanceMetres, weights {name, distance, type},
                 weightsFrom: programmeCategory | category | default, typeAgrees }
  resolution    new | merge | skip | unresolved
```

The legacy system also persisted a `similarity` value on
`conflation_candidate` (`geo/001_geodata_baseline.sql`), so the shape is familiar; what
changes is that the reason is retained rather than implied, and the weights used are in it.

**Where the weights come from:** a row in `conflation_weight`, resolved most-specific-first —
this programme in this category, then this category for every programme, then the built-in
constants (0.5 name, 0.4 distance, 0.1 type). Every `reason` records the weights used **and**
which row answered (`weightsFrom`), so a score stays explainable after a retune.

The weights are `geodata`'s, not `core`'s programme policy ([ADR-0026](../decisions/0026-conflation-weights-are-per-category.md)).
The design originally put them in the programme's policy, on the grounds that "same name"
means different things for a lighthouse and a mountain range — and that observation is right,
but it is a statement about the *kind of place*, not about the programme. `core`'s policy
catalogue is a closed vocabulary of award rules and cannot validate a weight, and delivering
a weight inside a policy version would mean putting a geodata concept in `core` and waiting
for the event feed to carry it. Per category, with a per-programme override, answers the
lighthouse-versus-mountain case and needs neither.

### Stage 5 — Publish

The administrator reviews and publishes. Publication is **atomic per batch** and capped at
300 candidates, which keeps the transaction bounded and the failure mode obvious.

```
POST /v1/imports/{id}/publish   { maxCandidates: 300 }   → 202, the run moves to
                                                            running with stage=publish
```

Refused with `409` while any candidate has an `unresolved` match, naming the count: a run
with an undecided merge would double the catalogue. Refused with `400` above 300 rather
than clamped — a caller that asked for 1 000 believes it is publishing 1 000.

The worker then promotes in batches. One transaction per batch:

1. select up to `maxCandidates` candidates that are `valid` and decided (`new` or `merge`),
   with `FOR UPDATE SKIP LOCKED`;
2. for each: insert an `entity` (or update the merged one, bumping `revision`), write
   `entity_provenance` with the snapshot and the source's feature id, mark the candidate
   `promoted`;
3. write one `geodata.entity.published.v1` per entity to the outbox;
4. commit. When the last batch promotes nothing, the run becomes `published` and
   `geodata.import.completed.v1` is written.

If any step fails, nothing in that batch is published — the entities, the provenance and the
events share one transaction, which is what makes a failed promotion publish exactly zero
events rather than a prefix of them. The legacy system promoted candidates one at a time
through a durable queue, which meant a partially published run that had to be reconciled by
hand.

### Which adapters exist

All eight values of the contract's `format` enum are read. The boundary is one function,
`adapters::open(format, reader)`, which yields **GeoJSON `Feature` bytes** — so validation,
conflation and promotion do not know which format produced a feature.

| Format | Read by | Notes |
| --- | --- | --- |
| `geojson`, `wfs_geojson` | the streaming scanner | a WFS answer is GeoJSON, fetched first (below) |
| `kml` | `quick-xml` | `Placemark` → `Point`, `LineString` or `Polygon`; `ExtendedData` → properties |
| `gpx` | `quick-xml` | `<wpt>` → point, `<trk>`/`<rte>` → line |
| `csv_wkt` | a line reader + a WKT parser | geometry column `wkt`/`geometry`/`geom`/`the_geom`; other columns → properties |
| `shapefile_zip` | `shapefile` + `zip` | `.shp` with the `.dbf` of the same stem; records capped at 256 MiB |
| `osm_pbf` | `osmpbfreader` | **named nodes only**; ways need an id→node index of the whole file |
| `arcgis` | its own JSON reader | fetched and paged first (below); projected answers are refused by name |

Three rules hold across all of them:

- **A record this adapter cannot express is a feature with no geometry**, not a failed run.
  `interpret` records `geometry.missing` against it, so it lands in the reviewer's invalid list
  with its own name, and the file's other records still import.
- **A file that is not its declared format is a failed run**, refused by name — a KML with no
  `<kml>` element, a zip with no `.shp`, a PBF block that will not decode. An XML parser accepts
  plain text without complaint, which is why the root element is checked rather than assumed.
- **Every adapter consumes its reader completely**, because the checksum is of the whole object:
  the GeoJSON scanner stops at the closing `]`, and drains the rest.

#### How the `.osm_pbf` adapter is tested

`osm_pbf` is the one adapter whose input cannot be written by hand in a test: a `.pbf` is
protobuf, `osmpbfreader` is read-only, and the Rust ecosystem has no PBF writer a test could
reach for. So the fixture is committed twice, and the two are kept in agreement by a check:

```mermaid
flowchart LR
    A[named_nodes.osm<br/>reviewable source, diffable] -->|make fixture-pbf| B[named_nodes.osm.pbf<br/>the bytes the adapter is given]
    A --> C{tools/check_pbf_fixture.py<br/>in make checks-static}
    B --> C
    C -->|same records?| D[ok]
    C -->|differ| E[FAIL, naming the record<br/>and how to regenerate]
    B --> F[cargo test --all<br/>tests/osm_pbf_fixture.rs]
    F --> G[two named nodes become features<br/>the unnamed node and the way do not<br/>properties are the tags<br/>id is node/&lt;id&gt;]
```

- **The test reads the bytes, not the source**, with `include_bytes!` — so it runs on every
  machine and in every CI job that runs `cargo test`, with no `osmium` and no database. The
  `.osm` is there for the person reading the fixture and for the check.
- **The check compares OPL, not bytes.** A PBF header records the writer's name and version, so
  identical data from two osmium releases is two different files. Comparing the text form is
  version-stable and compares exactly what matters: ids, coordinates, tags, order.
- **The refusal at the ceiling is tested where the limit is a parameter.** `read_all(reader, limit)`
  exists so `MAX_FEATURES` can be exercised with a 400-byte fixture rather than a 200 001-node
  one; `features()` is its only caller and passes the constant.

### The two remote formats
### The two remote formats

`wfs_geojson` and `arcgis` are services, not files. The worker fetches the source's `homepage`
**into the imports bucket first** (`imports/remote/<snapshotId>/source`), hashes it and records it
as the snapshot, then reads it like any other run. That is what gives a remote import the same
checksum and replay an upload has ([ADR-0027](../decisions/0027-a-remote-source-is-fetched-once.md)).
`POST /v1/imports` therefore takes **no `snapshotId`** for a remote source, and refuses a run
without one for a local format.

The fetch is the only outbound connection this service makes, and the rules are in one module:
https only, an exact hostname in `GEODATA_FETCH_ALLOWED_HOSTS` (empty means none), no address
literals even when allowlisted, **no redirects**, a 256 MiB ceiling enforced while reading, a
120 s timeout, and ArcGIS paging capped at 50 pages. A NetworkPolicy narrows the blast radius;
the allowlist is the control.

A feature's category comes from `properties.category` (or `category_code`), and its name
from `properties.name` (or `NAME`). Formats with no category field fall back to the source's
`default_category`; the file's own category always wins. Both are validated against the
catalogue (`GET /v1/categories`): an unknown or retired code marks the candidate invalid with
`category.unknown`, because an entity whose category no programme accepts is an entity
nobody can classify.

## Scheduling: a row, a tick, and one job per slot

A refresh is a row in `import_schedule`, not a timer in a container — a timer fires once per
replica, resets on restart, and its silence is invisible.

```mermaid
flowchart LR
    A[operator creates a schedule<br/>cron + programme] --> B[import_schedule row]
    B --> C{worker tick<br/>every ≤30 s per replica}
    C -->|slot due| D[INSERT ops.job<br/>kind=import.refresh, scheduled_for=slot<br/>ON CONFLICT DO NOTHING]
    D --> E[last_run_at = slot]
    C -->|slot taken by another replica| E
    E --> F[import.refresh opens a run<br/>with no snapshot]
    F --> G[worker fetches the remote source once<br/>and records the snapshot]
```

- **The slot is the key.** Two replicas ticking at once produce one job, and a replica that was down
  fires the missed slot on its next tick rather than skipping the day.
- **Only `wfs_geojson` and `arcgis` can be scheduled.** The run carries no snapshot; the worker
  fetches the source itself (ADR-0027). A source read from an uploaded file is refused at creation.
- **The cron parser's error is the API's refusal** — five fields, UTC, `*`, `n`, `a-b`, `a-b/n`,
  `*/n` and lists. Six malformed forms are unit-tested with their own messages.
- **Deleting a schedule touches no run.** What it fired is in `import_run`; the schedule is the
  intent, not the record.
- **Snapshots are listed per source**, newest first: the answer to "what did the last import load".

## Authoring: a place written, corrected and published by hand

The importer is a bulk pipeline, not an editor. These seven operations are the editor, and each
is an audited act rather than a row someone changed in `psql`.

| Act | Route | Scope | Writes |
| --- | --- | --- | --- |
| write a place | `POST /v1/entities` | `geodata.import` | the entity (`draft`), its categories, `entity_provenance(kind='manual')`, an audit row |
| correct it | `PATCH /v1/entities/{id}` | `geodata.import` | `revision + 1`, `entity_review`, an audit row with before and after |
| publish it | `POST /v1/entities/{id}/publish` | `geodata.review` | `published_at`, an audit row, `geodata.entity.published.v1` |
| attach | `POST …/attachments` | `geodata.import` | an unconfirmed row and a presigned `PUT` to the `content` bucket |
| detach | `DELETE …/attachments/{id}` | `geodata.import` | the row, then the object |
| history | `GET …/history` | `geodata.review` | nothing |
| provenance | `GET …/provenance` | public for a published place | nothing |

- **Concurrency is `revision`.** A `PATCH` without the revision the client read is a `409`. The
  same check is repeated in the `WHERE` clause of the update, so a concurrent edit between the
  read and the write loses instead of overwriting.
- **Publication is the operation the importer stands in for.** It re-checks the geometry policy —
  a policy can be narrowed after a place was written — and emits the event that tells `activity`
  the place can be activated. Republishing emits **no** second event.
- **An attachment's bytes go from the browser to storage.** The row exists first and is
  unconfirmed; the key is derived from ids, so no client filename reaches a URL.

## Proposals: the participant's one write path

A participant cannot write the catalogue. `POST /v1/proposals` creates a **request for
review** that carries the evidence, and an administrator's decision is what changes anything.

```mermaid
stateDiagram-v2
    [*] --> open : participant submits
    open --> withdrawn : the submitter changes their mind
    open --> approved : a reviewer accepts, and the change is applied
    open --> rejected : a reviewer refuses, with a reason
    approved --> [*]
    rejected --> [*]
    withdrawn --> [*]
```

| Kind | Carries | Approval does |
| --- | --- | --- |
| `new_entity` | programme, name, geometry | creates the `entity` in **`draft`**, with `entity_type_code` from the programme's default type and `entity_provenance(kind='proposal', proposal_id=…)` |
| `correction` | entity, and a geometry and/or name | applies the change with `revision + 1` and writes an `entity_review` row |

- **Approval is one transaction.** The decision and its effect commit together, so an approved
  proposal whose entity was never created — and an entity created by an open proposal — are both
  impossible.
- **`open` is the only withdrawable state**, and a withdrawn proposal keeps its row and its time.
  The queue's history is what makes a reviewer's decision auditable.
- **A decided proposal cannot be decided again**: the row is read `FOR UPDATE`, and the second
  reviewer gets a `409`.
- **A rejection needs a note.** "No" is not a reason, and the participant is told why.
- **A participant's view is their own.** Another participant's proposal is a `404`, not a `403`:
  whether it exists is a fact about them.
- **A place accepted from a proposal arrives `draft`.** Publishing it is a separate operation
  (A18). The policy vocabulary has no "publish on acceptance" rule, and inventing one here would
  be a second source of truth for when a place is visible.
- **Duplicate open proposals are refused** by two partial unique indexes: one open correction per
  participant per entity, and one open place per participant per programme and name.

`entity_provenance` grew a `kind` for this (`import`, `proposal`, `manual`) and its `snapshot_id`
became nullable, because a place that came from a proposal read the bytes of no file — naming a
snapshot for it would be a lie about which source was read, which is the one thing that table
exists to state correctly.

## State machine

The states are the `import_run.status` values the schema constrains, because that
constraint is the mechanism and a document naming states the database rejects is a document
that lies. Three names in this document differ from an earlier sketch — `queued` is
`uploaded`, `publishing` is `running` with `stage = publish`, and `completed` is
`published` — and the table below is the one the code implements.

```
uploaded ──► running ──► review ──► running(stage=publish) ──► published
    │           │          │                │
    └───────────┴──────────┴────────────────┴──► failed | cancelled (terminal)
```

| State | Meaning | Set by |
| --- | --- | --- |
| `uploaded` | Run created, job written in the same transaction | API, on `POST /v1/imports` |
| `running` | Worker is normalising, validating, conflating | worker, on claim |
| `review` | Candidates staged, awaiting an administrator | worker, on success |
| `running` (`stage=publish`) | Promotion batches in flight | API, on publish |
| `published` | Every promotable candidate promoted | worker, after the last batch |
| `failed` | Unrecoverable error, with an `import_error` naming it | worker or API |
| `cancelled` | Stopped on request; candidates discarded | API |

The legacy machine had `UPLOAD_PENDING`, `QUEUED`, `PROCESSING`, `CANCELLING`,
`CANCELLED`, `PREPROCESSED`, `PREPROCESSED_WITH_ERRORS`, `COMPLETED`,
`COMPLETED_WITH_ERRORS`, `FAILED`, `PROCESSED`. Two of those —
`COMPLETED_WITH_ERRORS` and `UPLOAD_PENDING` — were declared but had **no writer**
anywhere in the codebase. Errors are a count on the run plus rows in
`import_error`, not a separate state.

Cancellation is a **flag the worker reads**, and the flag is the status itself: the API sets
`cancelled`, and the worker checks the run's status between batches and stops. There is no
`cancelling` state and no queue to drain — a 4 000-feature import stops within one batch of
the request, and the batch is bounded by `MAX_PREPROCESS_BATCH_FEATURES`.

```mermaid
stateDiagram-v2
    direction TB
    [*] --> queued : upload complete
    queued --> running : worker claims the job
    running --> review : candidates staged
    running --> failed : unrecoverable error
    review --> publishing : admin promotes
    publishing --> completed : transaction commits
    publishing --> failed : transaction aborts
    queued --> failed : cancelled before claim
    running --> failed : cancel flag observed between batches
    completed --> [*]
    failed --> [*]

    note right of failed
        Cancellation is a flag, not a state:
        cancel_requested_at is set by the API and
        the run ends in failed with reason=cancelled.
    end note
```

## Work dispatch

```
import_run (queued)
     │
     └── ops.job (kind='import.preprocess')   ← same transaction, no broker
                   │
                   └── claimed by geodata-worker (N replicas)
                       SELECT … FOR UPDATE SKIP LOCKED
```

There is no stream and no durable consumer. The job row is written in the same
transaction that creates the import run, and workers claim it with `SKIP LOCKED`,
so N replicas take disjoint work and a crashed replica's lease simply expires.

The legacy system had four durable consumers on one JetStream stream with separate
code paths for each. Here they are job kinds on `ops.job`, dispatched through the
same claim loop and distinguished by a `kind` column:

| Job kind | Trigger | Typical duration |
| --- | --- | --- |
| `import.preprocess` | upload completes, or a refresh opens a run | 30 s – 20 min |
| `import.publish` | a reviewer promotes a run's candidates | 1 s – 2 min |
| `import.refresh` | a `import_schedule` slot is due (ADR-0034) | instant — it only opens the run |

One consumer loop, three handlers in this service. Leases, heartbeats, attempt
counts, and dead-lettering exist once.

There is no `entity.enrich`, `entity.delete` or `import.fetch` kind. An earlier
draft of this page listed them as the legacy names mapped onto `ops.job`; no code
ever wrote one. `entity.enrich` and `entity.delete` would have needed handlers that
do not exist, and a refresh is `import.refresh` — the naming is the schedule's, not
the fetch's, because the job opens a run and the worker fetches inside it.

## Worker capacity

The worker is the only CPU-bound process. Its limits are explicit rather than
discovered:

| Knob | Default | Rationale |
| --- | --- | --- |
| Concurrent imports per replica | 1 | A single import already saturates a core |
| Batch size | 500 features | Bounds memory at ~40 MB per batch |
| Memory ceiling | 1.5 GiB | Kubernetes limit; the worker sheds batches and checkpoints before hitting it |
| Lease renewal | every 30 s | Lease is 300 s; an expired lease is reclaimable by any replica |
| Max attempts | 5 | Then `state='dead'` with the source object preserved |

Reprocessing is safe: candidates are keyed by `(run_id, source_feature_id)`, so a
retried batch upserts rather than duplicates.

## What the participant sees

Participants do not import. They may **propose** a place:

```
POST /v1/proposals  { programmeId, name, coordinates, categoryCode, note }
```

A proposal creates a single-feature `import_run` with `source.adapter = manual`
and one candidate, which lands in the same review queue as bulk imports. The
legacy system had a separate `proposals` endpoint with its own promotion path;
here it is the same pipeline with one candidate.

## Scheduling

```
POST /v1/imports/schedules   { sourceId, cron, programmeId, autoPromote }
```

A schedule creates an `import_run` on its cron. `autoPromote` publishes
automatically only when the conflation score is high and no validation errors
exist; anything else waits for review. This replaces the separate
`geodata-importer` application.

## Deletion

`POST /v1/entities/{entityId}/retire` retires an entity **synchronously**, in one
transaction: `status = 'retired'`, `retired_at = now()`, an audit row, and
`geodata.entity.retired.v1` on the outbox. `activity` consumes that event and stops
offering the place for activation. Retiring a retired entity is idempotent and
publishes no second event, because the fact did not change.

**There is no hard delete, and no `entity.delete` job.** An earlier draft described a
two-phase deletion — ask `activity` for the impact, soft-retire, then hard-delete
after a retention window — with `kind = entity.delete` on `ops.job`. Nothing
implements it: there is no impact endpoint on `activity` and no handler for the kind.
A retired entity therefore stays in the catalogue, hidden from participants, which is
the deliberate trade: a hard delete would have to answer what happens to the
activations that cite it, and that answer does not exist yet.
