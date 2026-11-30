// The basemap, from one file.
//
// The tile URL, the attribution and the zoom ceiling are not environment variables on purpose.
// A `VITE_TILE_URL` that changed the map but not the Content-Security-Policy in `nginx.conf`
// would produce a map that fails silently — the policy blocks the tile request and the
// reviewer sees an empty grid with no error — and the two would drift the first time somebody
// changed one. Both front ends read this file, and `tools/check_csp.py` reads it too and
// asserts that each app's `img-src` names exactly this host.
//
// The default is the OpenStreetMap tile server under its usage policy: attribution always
// visible, no bulk prefetch, zoom capped at 19. A deployment above hobby volume changes
// `libs/ui-map/tiles.json` to a paid or self-hosted provider — see ADR-0019.

import tiles from '../../../libs/ui-map/tiles.json'

/** The raster tile template, with `{z}`, `{x}` and `{y}`. */
export const TILE_URL = tiles.url

/** The attribution Leaflet displays on the map. HTML, as Leaflet expects. */
export const TILE_ATTRIBUTION = tiles.attribution

/** The deepest zoom the tile server serves. */
export const TILE_MAX_ZOOM = tiles.maxZoom

/** The shallowest zoom worth drawing. */
export const TILE_MIN_ZOOM = tiles.minZoom
