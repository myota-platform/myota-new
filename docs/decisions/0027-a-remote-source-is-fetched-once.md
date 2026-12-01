# ADR-0027 — A remote source is fetched once, from an allowlisted host, into the imports bucket

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user chose option **B** while working X17 (#41): implement all eight
declared formats, *including* the two remote ones, with the egress policy in the same change.

## Context

The contract declares eight import formats. Six are files (`geojson`, `kml`, `gpx`,
`shapefile_zip`, `osm_pbf`, `csv_wkt`); two are **services**: `wfs_geojson` is a Web Feature
Service answering GeoJSON, and `arcgis` is an ArcGIS REST `FeatureServer` answering its own JSON.
Before this decision, one format was read and seven were refused by name.

The file formats are an adapter each: parse bytes into GeoJSON features, which the existing
pipeline already consumes. The remote formats are a different proposition — they make `geodata`
open an outbound connection to a URL an operator typed, which nothing in this repository did
before. That is a server-side request forgery surface: an unguarded `fetch` can reach cluster
Services, the node's metadata endpoint, or anything else on the network the pod can see.

Three things had to be decided, and the first is why this is an ADR rather than a commit:

1. Whether `geodata` may make outbound requests at all, and under which conditions.
2. Whether a remote source is **streamed** into the parser or **fetched into storage** first.
3. How a fetched source gets a checksum, a snapshot and a replay, which every other import has.

## Decision

**Yes, with four controls; fetched once into the imports bucket; the snapshot is what was
fetched.**

- **The fetch is the imports bucket's fourth writer and nothing else.** The bytes are stored at
  `imports/remote/<snapshotId>/source`, hashed, and recorded in `source_snapshot` exactly as an
  uploaded file is. The run then reads from storage like any other run, so conflation, promotion
  and the checksum check are one code path for all eight formats.
- **The allowlist is the control**, `GEODATA_FETCH_ALLOWED_HOSTS`: exact, case-insensitive
  hostnames. Empty (the default, and what the chart renders unless an environment opts in)
  refuses every fetch with a sentence naming the variable.
- **Four checks before a request is sent**, in `adapters::remote`:
  - `https` only — the bytes become published entities, and a plain-HTTP catalogue is one anybody
    on the path can rewrite;
  - the host must be allowlisted;
  - a host that is an **address literal** is refused even when allowlisted — a catalogue is named
    by a host, and an IP in the list is a mistake worth stopping on (this is what refuses
    `169.254.169.254`);
  - **no redirects** — the client is built with `Policy::none()`, because a redirect is how an
    allowlisted host hands the request to one that is not.
- **A byte ceiling enforced while reading** (256 MiB) and a whole-fetch timeout (120 s), because a
  service can lie about `Content-Length` and can stream forever.
- **ArcGIS paging is capped** at 50 pages and reassembled into one document, so the snapshot is one
  file and a service that never stops paging is a named refusal rather than a worker loop.
- **A NetworkPolicy** (`networkpolicy-geodata-egress.yaml`) allows geodata egress to DNS, the geo
  pooler, `core`, Silo and TCP 443 — nothing else. It is the blast-radius limit, not the control:
  a policy cannot name a host behind DNS.

## Alternatives

- **Stream the remote service into the parser.** Rejected: no checksum, no snapshot, no replay, and
  the run would read whatever the service said at that moment. Every other import has a snapshot
  precisely so "what did this run read" is answerable a month later.
- **Fetch in the API request.** Rejected: a 120-second fetch inside an HTTP request is a request
  that times out and a user who clicks again; the worker already exists and already retries.
- **Do not implement the remote formats** (X17's option A or C). Rejected by the decision, and the
  cost of implementing them is this ADR plus one module.
- **Allow `http` as well, for an internal service.** Rejected: one scheme, one rule. An internal
  catalogue can be served over https like every other.
- **Resolve DNS and re-check the address** (a private-range screen after resolution). Not done
  today: every allowlisted host is a public agency's, and the allowlist is exact. Filed as the next
  step if a source is added whose DNS is not trusted; saying so is better than implying the
  protection exists.
- **A proxy or an egress gateway with host-based filtering.** Correct for a larger fleet; for one
  service and a handful of hosts it is infrastructure in front of a control that already exists in
  code.

## Consequences

Gains:

- All eight formats in the contract import, and the two remote ones do so without giving up the
  snapshot, the checksum or the replay.
- One place decides what may be fetched, and its default is "nothing".

**Cost**

- **`geodata` is now a workload that talks to the internet.** Its egress NetworkPolicy lists every
  destination, so a new dependency is a manifest change — which is the point, and also a thing to
  remember.
- **A fetched snapshot is a copy.** The bytes sit in the imports bucket for thirty days (its
  lifecycle), on top of whatever the service still serves.
- **A remote import is a point-in-time read.** Two runs a week apart can produce different
  entities, and only the snapshot says which bytes each one saw.
- **The allowlist is per environment and by name only.** A service that renames its host requires a
  configuration change; a host that changes hands is still allowlisted.
- **`source.default_category` had to be added.** KML without `ExtendedData`, GPX, shapefiles and
  OSM PBF have no agreed way to say what kind of place a record is, so without a source-level
  default every candidate they produce is refused for having no category. A file's own `category`
  still wins.
- **The OSM PBF adapter reads named nodes only.** Ways need an id→node index of the whole file,
  which is a different memory profile; a PBF of roads produces no features and says so.

## Verification

- `apps/geodata/tests/formats_flow.rs` — KML, GPX, CSV+WKT and a shapefile zip built at test time,
  each uploaded through the real three-step flow and run through the real worker, plus a refusal
  for a file that is not its declared format and one for a local format without a snapshot.
- `apps/geodata/src/adapters/*` unit tests — WKT parsing (six types, SRID, Z, projected refusal),
  KML geometry and grouping, ArcGIS JSON and its projected-answer refusal, shapefile ring grouping,
  CSV quoting, and the allowlist's six rules including the metadata address.
- `make verify` → `verify: ok`; `tools/check_contract_routes.py` counts the new endpoints as
  routed.

## References

- X17 (#41) — the issue this closes.
- `docs/architecture/geodata-imports.md` — the pipeline this extends.
- ADR-0009 — the buckets the fetched snapshot is written into.
- ADR-0021 — why evidence and imports are unencrypted at rest.
