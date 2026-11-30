import { describe, expect, it } from 'vitest'

import {
  bboxOf,
  boundsOf,
  formatCoordinate,
  formatLatitude,
  formatLongitude,
  graticule,
  linePosition,
  panned,
  project,
  viewport,
  zoomed,
} from './geo.js'

const SPAIN = viewport({ lon: -4, lat: 39.5, span: 12 })

describe('project', () => {
  it('puts the centre of the viewport at the centre of the box', () => {
    const point = project(SPAIN.lon, SPAIN.lat, SPAIN)
    expect(point.left).toBeCloseTo(50, 5)
    expect(point.top).toBeCloseTo(50, 5)
  })

  it('puts a western, northern point up and to the left', () => {
    const point = project(-6, 41, SPAIN)
    expect(point.left).toBeLessThan(50)
    expect(point.top).toBeLessThan(50)
  })

  it('refuses a coordinate outside the viewport rather than clamping it to the edge', () => {
    // A pin pinned to the edge says "this place is at the boundary of what you can see",
    // which is a different and wrong statement from "not here".
    expect(project(-30, 39.5, SPAIN)).toBeNull()
    expect(project(-4, 10, SPAIN)).toBeNull()
  })

  it('refuses a point with no numbers', () => {
    expect(project(Number.NaN, 39.5, SPAIN)).toBeNull()
    expect(project(undefined, 39.5, SPAIN)).toBeNull()
  })
})

describe('boundsOf', () => {
  it('compresses latitude by the cosine of the mid-latitude', () => {
    // Without this a country at 40°N is drawn stretched and a pin sits visibly away from the
    // place it names.
    const { minLat, maxLat, minLon, maxLon } = boundsOf(SPAIN)
    const height = maxLat - minLat
    const width = maxLon - minLon
    expect(height).toBeLessThan(width)
    expect(height).toBeCloseTo(width * Math.cos((39.5 * Math.PI) / 180), 5)
  })

  it('never leaves the planet', () => {
    const wild = boundsOf(viewport({ lon: 179, lat: 84, span: 60 }))
    expect(wild.maxLon).toBeLessThanOrEqual(180)
    expect(wild.maxLat).toBeLessThanOrEqual(85)
  })
})

describe('bboxOf', () => {
  it('formats four numbers with a dot, whatever the locale', () => {
    // The API parses this with Rust's `f64`, which expects a dot; `toLocaleString` would send
    // a comma and the request would be a 400 in half of Europe.
    const value = bboxOf(viewport({ lon: -5, lat: 36, span: 2 }))
    expect(value).toMatch(/^-?\d+\.\d+,-?\d+\.\d+,-?\d+\.\d+,-?\d+\.\d+$/)
  })
})

describe('zoom and pan', () => {
  it('halves and doubles the span, and stops at the limits', () => {
    expect(zoomed(SPAIN, 'in').span).toBe(6)
    expect(zoomed(SPAIN, 'out').span).toBe(24)
    expect(zoomed(viewport({ span: 0.05 }), 'in').span).toBe(0.05)
    expect(zoomed(viewport({ span: 180 }), 'out').span).toBe(180)
  })

  it('moves by a quarter of the span, in the direction asked', () => {
    const right = panned(SPAIN, 'right')
    expect(right.lon).toBeGreaterThan(SPAIN.lon)
    expect(panned(SPAIN, 'left').lon).toBeLessThan(SPAIN.lon)
    expect(panned(SPAIN, 'up').lat).toBeGreaterThan(SPAIN.lat)
    expect(panned(SPAIN, 'down').lat).toBeLessThan(SPAIN.lat)
  })

  it('does not move for a direction it does not know', () => {
    expect(panned(SPAIN, 'sideways')).toEqual(SPAIN)
  })
})

describe('graticule', () => {
  it('draws a handful of lines at round numbers of degrees', () => {
    const { lon, lat } = graticule(SPAIN)
    expect(lon.length).toBeGreaterThan(1)
    expect(lon.length).toBeLessThan(12)
    expect(lat.length).toBeGreaterThan(1)
    expect(lat.length).toBeLessThan(12)
    for (const value of lon) expect(Number.isInteger(value)).toBe(true)
  })

  it('places a line where project would place a point', () => {
    const left = linePosition('lon', boundsOf(SPAIN).minLon, SPAIN)
    expect(left).toBeCloseTo(0, 4)
    const top = linePosition('lat', boundsOf(SPAIN).maxLat, SPAIN)
    expect(top).toBeCloseTo(0, 4)
  })
})

describe('edge labels', () => {
  it('names the hemisphere from the sign, so an eastern longitude is not labelled west', () => {
    // The first version took `Math.abs()` and printed "W" unconditionally, which put "2.00° W"
    // on the east coast of Spain.
    expect(formatLongitude(-4)).toBe('4.00° W')
    expect(formatLongitude(2)).toBe('2.00° E')
    expect(formatLatitude(36.76)).toBe('36.76° N')
    expect(formatLatitude(-33.9)).toBe('33.90° S')
  })

  it('says nothing for a value that is not a number', () => {
    expect(formatLongitude(Number.NaN)).toBe('')
    expect(formatLatitude(undefined)).toBe('')
  })
})

describe('formatCoordinate', () => {
  it('names the hemispheres rather than using signs', () => {
    expect(formatCoordinate({ lon: -5.37, lat: 36.76 })).toBe('36.7600° N, 5.3700° W')
    expect(formatCoordinate({ lon: 151.2, lat: -33.9 })).toBe('33.9000° S, 151.2000° E')
  })

  it('says nothing rather than "NaN" for a missing point', () => {
    expect(formatCoordinate({})).toBe('')
  })
})
