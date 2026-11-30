// The basemap, from one file.
//
// The tile URL, the attribution and the zoom ceiling are not environment variables on purpose.
// A `VITE_TILE_URL` that changed the map but not the Content-Security-Policy in `nginx.conf`
// would produce a map that fails silently in the browser — the policy blocks the tile request
// and the user sees an empty grid — and the two would drift the first time somebody changed
// one. Both front ends read this file, `tools/check_csp.py` reads it too and asserts that each
// app's `img-src` names exactly this host, so changing the tile provider is one edit that
// cannot leave the policy behind.
//
// The default is the OpenStreetMap tile server under its usage policy: attribution always
// visible, no bulk prefetch, zoom capped at 19. A deployment above hobby volume changes this
// file to a paid or self-hosted provider — see ADR-0019.

import tiles from '../../../libs/ui-map/tiles.json'

/** The raster tile template, with `{z}`, `{x}` and `{y}`. */
export const TILE_URL = tiles.url

/** The attribution Leaflet displays on the map. HTML, as Leaflet expects. */
export const TILE_ATTRIBUTION = tiles.attribution

/** The deepest zoom the tile server serves. Asking for more returns `404`s. */
export const TILE_MAX_ZOOM = tiles.maxZoom

/** The shallowest zoom worth drawing: below this one tile is the whole planet. */
export const TILE_MIN_ZOOM = tiles.minZoom

/** The host the tiles come from, for a policy check or a diagnostic. */
export function tileHost() {
  try {
    return new URL(TILE_URL).host
  } catch {
    return ''
  }
}
