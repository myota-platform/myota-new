import { describe, expect, it } from 'vitest'

import { TILE_ATTRIBUTION, TILE_MAX_ZOOM, TILE_URL, TILE_MIN_ZOOM, tileHost } from './mapTiles.js'
import tiles from '../../../libs/ui-map/tiles.json'

describe('the basemap configuration', () => {
  it('comes from the one file both front ends read', () => {
    // Not an environment variable: the Content-Security-Policy in `nginx.conf` names the tile
    // host literally, and an override that changed the URL but not the policy would give an
    // empty map with no error. `tools/check_csp.py` compares the policy against this file.
    expect(TILE_URL).toBe(tiles.url)
    expect(TILE_ATTRIBUTION).toBe(tiles.attribution)
    expect(TILE_MAX_ZOOM).toBe(tiles.maxZoom)
    expect(TILE_MIN_ZOOM).toBe(tiles.minZoom)
  })

  it('is a template Leaflet can expand', () => {
    expect(TILE_URL).toContain('{z}')
    expect(TILE_URL).toContain('{x}')
    expect(TILE_URL).toContain('{y}')
  })

  it('caps zoom at what the tile server serves', () => {
    // Beyond the server's maximum every tile is a 404, and Leaflet fills the screen with grey
    // squares that look like a network failure rather than a configuration mistake.
    expect(TILE_MAX_ZOOM).toBeLessThanOrEqual(19)
  })

  it('carries an attribution, which the licence requires', () => {
    expect(TILE_ATTRIBUTION).toMatch(/openstreetmap/i)
    expect(TILE_ATTRIBUTION).toMatch(/<a /)
  })

  it('reports the host the policy must allow', () => {
    expect(tileHost()).toBe('tile.openstreetmap.org')
  })
})
