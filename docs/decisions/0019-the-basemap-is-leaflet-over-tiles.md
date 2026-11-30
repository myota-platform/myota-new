# ADR-0019 — The basemap is Leaflet over a configured tile server, not a hand-drawn viewport

**Status:** accepted · 2026-11-30
**Provenance:** directed — P7 (#49) and A13 (#50) ask for "leaflet and public OpenStreetMap
tile servers" in both front ends. The tile source as configuration, the CSP rule, the lazy
loading and the failure behaviour are chosen here.

## Context

P4 shipped a map that was not a map: an equirectangular projection over a graticule of degree
lines, drawn with `src/geo.js` and absolutely-positioned pins. It was honest — it showed exactly
where the catalogue said a place was, with no coastline to imply an authority the platform did
not have — and it was visibly not a map:

- No geography. An empty space where the sea should be is indistinguishable from no data.
- Latitude was compressed by `cos(mid-latitude)`, correct at the centre and increasingly wrong
  towards the edges of the viewport.
- Zoom and pan were ours to maintain, and the arithmetic had its own bugs (a `NaN` that a
  browser silently dropped; a hemisphere label derived from `Math.abs`).

The console had no map at all. A reviewer deciding whether an imported feature is the same
place as an existing entity did it by reading two coordinate pairs, while the mockup
(`docs/ui/styles/04-organic/admin-02-geodata-review.html`) draws the screen that would settle
it in one look.

Three constraints shaped the answer:

1. **Both apps run under a strict CSP** with `script-src 'self'` and a hand-audited `connect-src`
   (`tools/check_csp.py`). A CDN `<script>` or a tile host that drifts from the policy fails
   silently in the browser.
2. **Neither app should pay for a map it is not showing.** Leaflet is ~45 KB gzipped, about half
   the participant app's JavaScript.
3. **The tile server is a third-party dependency** with a usage policy, and the platform's CSP
   is a per-image literal — two things that drift the moment one of them is a build-time
   variable.

## Decision

**Leaflet, bundled from npm, over raster tiles from a host named in one repository file.**

- **`libs/ui-map/tiles.json`** holds the tile URL, the attribution, the zoom floor and ceiling.
  Both front ends import it (`src/mapTiles.js`); `tools/check_csp.py` reads it and fails the
  build if either app's `img-src` names a different host. **It is deliberately not an
  environment variable**: `VITE_TILE_URL` could change the map without changing the policy, and
  the result is an empty grid with no error a person could act on.
- **The default is `tile.openstreetmap.org`**, under its usage policy: attribution visible on
  the map (Leaflet's attribution control, populated from the same file), no bulk prefetch,
  `maxZoom: 19`, and one tile layer with no subdomain rotation. A deployment above hobby volume
  changes `tiles.json` and `nginx.conf`'s `img-src` in one commit — the check makes the second
  edit mandatory rather than optional.
- **Leaflet is bundled, never loaded from a CDN**, so `script-src 'self'` stays untouched. Its
  stylesheet needs `style-src 'unsafe-inline'` — Leaflet positions markers and panes through
  `style` attributes — which both apps already allowed for the design system's templates.
- **It is code-split.** The participant map is a dynamic import from the `/map` route; the
  console's `MapPanel` is a `defineAsyncComponent`. A sign-in screen on a phone does not
  download a mapping library.
- **Markers are buttons.** Leaflet's marker is a `<div>` and is not in the tab order. Each
  marker here is a `divIcon` whose content is a real `<button>` with a `data-*` id and an
  `aria-label` naming the place, so Tab walks the pins and Enter opens the sheet — the behaviour
  P4's map had, kept rather than lost to the library. Arrow keys pressed on a pin are stopped
  from reaching Leaflet's keyboard handler; arrows on the map container still pan.
- **The map does not fetch.** Both components are given their data. The participant screen asks
  `GET /v1/entities?bbox=…` for `map.getBounds().toBBoxString()`, which is `minLon,minLat,maxLon,maxLat`
  — the order the contract declares, so no projection arithmetic is left to get wrong. The
  console draws what the run's candidates and conflations already returned.
- **The review map's far end is a contract addition.** `GET /v1/imports/{runId}/conflations`
  now carries `candidateCentroid`, `entityCentroid` and `entityName`. The public entity read
  refuses an unpublished entity, which is most of what a review is about, so the screen could
  not otherwise draw the place a proposed match points at.

## Alternatives

- **Keep the hand-drawn viewport.** Honest, and rejected: it is not a map, and the maintenance
  is a projection plus a graticule plus keyboard panning, rewritten every time somebody wants a
  coastline.
- **MapLibre GL and vector tiles.** A better long-term basemap and a much larger dependency with
  a WebGL requirement; the platform's own `/v1/tiles/*.mvt` endpoint remains the data path for
  entity geometry, and a vector basemap can replace the raster one without touching either
  screen.
- **A tile proxy in `geodata`.** Would keep the CSP at `'self'` and turn a public read into our
  bandwidth bill and our cache to invalidate. Rejected: the tile server is a third party, and
  pretending otherwise moves the dependency without removing it.
- **A build-time `VITE_TILE_URL`.** Rejected above: it separates the map from the policy that
  permits it.
- **Self-hosted tiles now.** A disk, a style, an update pipeline and OSM's planet file on a
  single node that is already 76 % full. The configuration point exists so this can happen
  later without touching the components.

## Consequences

Gains:

- Both screens show real geography, with a correct projection at every zoom and a scale that
  comes from the basemap rather than from an approximation.
- `src/geo.js` shrank from a projection module to three formatters; the arithmetic that had bugs
  is gone rather than fixed.
- The review screen can answer "is this the same place?" by looking, which is the question the
  screen exists for.

**Cost**

- **A third-party dependency in the request path**, with a usage policy to respect and a
  failure mode (tiles blocked, or the provider down) that leaves a usable but empty map. The
  attribution is not decoration; it is the licence.
- **The policy reaches into our own headers.** The tile server requires a `Referer` from web
  pages and answers a client that strips it with a `200` whose body reads "403 Access blocked" —
  a placeholder image, so nothing errors and the map simply has no map on it. Both apps served
  `Referrer-Policy: no-referrer` (chosen for the email-token URLs) and were blocked for it
  until P8/A14; they now serve `strict-origin`, and `tools/check_referrer.py` fails the build on
  either a policy that strips the Referer or one that sends more than the origin. This is the
  general shape of the cost: **a tile policy can constrain a header that has nothing to do with
  maps**, and the constraint is invisible in every test that only checks that an image decoded.
- **~45 KB gzipped per user who opens a map**, plus a tile request per pan. The code splitting
  bounds who pays it; nothing bounds the tile traffic except `maxZoom` and the user's patience.
- **A CSP edit that must travel with the tile edit.** The check makes the pair mandatory, but a
  deployment that bypasses `make verify` can still ship a policy that blocks its own basemap.
- **Leaflet's own CSS is bundled**, including marker images the app never uses because every
  marker is a `divIcon`. A few kilobytes of dead asset for a stylesheet that is otherwise right.
- **The static mockups still draw the old map.** They are design references, not screenshots of
  the running app; `docs/ui/styles/04-organic/participant-02-map.html` shows a shoreline the
  real map now provides from tiles.

## Verification

- `tools/check_referrer.py` and `tools/test_check_referrer.py`: both apps serve a policy that
  sends the origin cross-origin and nothing more, and the test refuses `no-referrer` — the
  value that was actually deployed and blocked — by name.
- Both live smokes assert that no tile response carries an `x-blocked` header, which is the
  signal the tile server puts on a placeholder; asserting that an image decoded is not enough,
  because the placeholder decodes.
- `web/participant/src/mapTiles.test.js` and `web/admin/src/mapGeometry.test.js`: the tile file
  is the source of the configuration, the URL is a Leaflet template, the zoom ceiling is within
  the server's, the attribution names OpenStreetMap, and a GeoJSON point becomes `[lat, lon]`.
- `web/participant/src/lib/MapCanvas.test.js` and `web/admin/src/components/MapPanel.test.js`:
  one button per place, `data-*` and `aria-label` present, a questioned record drawn
  differently, a click reporting the place, a missing coordinate drawn nowhere.
- `tools/check_csp.py`: both apps' `img-src` name exactly the host in `tiles.json`; the
  participant's `connect-src` stays `'self'`; the console keeps its one storage origin.
- `apps/geodata/tests/imports_flow.rs`: a conflation row carries both centroids and the matched
  entity's name, on the list and on the decision's answer.
