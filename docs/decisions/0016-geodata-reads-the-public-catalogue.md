# ADR-0016 — `geodata` reads `core`'s public catalogue over HTTP, cached, instead of projecting it

**Status:** accepted · 2026-11-27
**Provenance:** proposed — chosen while implementing chunk P3 (issue #18). The issue's brief
asks for `GET /v1/entities?programme=<slug>`; that filter needs a slug→uuid mapping which only
`core` holds, and the brief does not say how to get it. The cache, its TTL and the failure
behaviour are chosen here.

## Context

P3's list endpoint takes a programme **slug** (`?programme=pota`). `entity.programme_id` is an
opaque uuid, because programme rows are `core`'s and no foreign key crosses a database
boundary (ADR-0001). So `geodata` cannot answer that filter alone.

`geodata` already faces this for the category vocabulary: `apps/geodata/src/catalogue.rs`
reads `GET /v1/categories` from `core` and caches it for five minutes. That pattern exists
because the alternative — a projection table maintained from events — needs the event feed
(`GET /internal/events`), which X14 (#36) records as missing: `core` writes
`core.programme.published.v1` into its outbox and nothing publishes or consumes it.

Three further facts shape the answer:

1. The data is **public**. `GET /v1/programmes` and `GET /v1/categories` are anonymous
   endpoints; any browser fetches them.
2. It changes when an administrator decides something — rarely, and never mid-import.
3. A stale programme name cannot grant authority. Authorisation goes to
   `POST /internal/authorize`, which recomputes from open grants on every call (ADR-0013).

## Decision

**A five-minute in-process cache of the public catalogue, read over HTTP from `core`, with a
named failure when `core` is unreachable.**

- `apps/geodata/src/programmes.rs` reads `GET /v1/programmes?limit=100` and indexes slug→id;
  `catalogue.rs` already does the same for categories. Both are `RwLock<Option<(Instant, …)>>`
  behind a 5 s request timeout.
- The TTL matches the `Cache-Control` those endpoints send, so the cache and the origin agree
  about how stale an answer may be.
- **An unknown slug is an empty page, not an error.** "No programme by that name" and "that
  programme has no published entities" are the same answer to a public reader.
- **An unreachable `core` is a `500` naming the cause**, not an empty catalogue. A silent
  empty page would look like a programme with nothing in it, and an operator would go looking
  in the wrong place.
- **Cache invalidation is time, not events.** A new programme, a renamed slug or a retired
  category is visible within five minutes. That is acceptable for a filter and for validation
  of a write that a human is watching; it would not be acceptable for authority, which is why
  this cache is never consulted for a decision.

## Alternatives

- **A projection table in `myota_geo`, filled from `core`'s event feed.** The right long-term
  shape, and not buildable today: nothing publishes the outbox, so the table would be empty
  and every programme filter would answer nothing. It stays the plan when X21 lands.
- **Store the slug on the entity at import time.** Denormalisation that goes stale exactly
  when a programme is renamed, and needs a backfill to fix each time; it also puts a mutable
  name in the same table as immutable provenance.
- **Ask `core` synchronously on every request, no cache.** Correct, and it makes every map
  viewport request a two-service chain — the thing the architecture forbids — with `core`'s
  availability deciding whether the public catalogue is browsable.
- **A `programme` table in `myota_geo` written by an operator.** A second place to update, and
  the drift that A9 removed for categories, one level up.

## Consequences

Gains:

- `?programme=<slug>` works, and the same cache answers `?category=` validation, with one
  mechanism rather than two.
- The public catalogue stays up when `core` is briefly unavailable: the cache serves for five
  minutes, and a cold start fails loudly rather than serving a wrong answer.

**Cost**

- **A second read path to `core` from `geodata`**, and a fourth and fifth outbound call where
  the docs previously described three. It is recorded in `docs/architecture/README.md` rather
  than left to be discovered.
- **Five minutes of staleness**, and a cold cache on every replica start: the first request
  after a rollout pays one HTTP round trip.
- **No test covers a renamed slug mid-flight**, because there is no event to hang that test
  on. When the feed exists, this cache should be replaced rather than extended.

## Verification

- `apps/geodata/tests/entities_flow.rs`: `the_filters_narrow_and_combine` registers a slug in
  the fake `core` and asserts the filter narrows to three entities; a slug nobody registered
  returns an empty page with `200`.
- `apps/geodata/src/programmes.rs` has a unit test for the case-insensitive match.
- `python3 tools/check_diagrams.py` compiles the Structurizr model, which now carries
  `geodata -> core "Reads the category vocabulary and the programme slugs, cached 5 minutes"`.
