import { describe, expect, it } from 'vitest'

import { formatCoordinate, formatLatitude, formatLongitude } from './geo.js'

describe('formatLatitude', () => {
  it('names the hemisphere from the sign, so a southern place is not labelled north', () => {
    expect(formatLatitude(36.76)).toBe('36.76° N')
    expect(formatLatitude(-33.9)).toBe('33.90° S')
  })

  it('says nothing for a value that is not a number', () => {
    // The sheet and the place page both read coordinates the API may not have; a screen that
    // prints "NaN° N" looks broken for a reason nobody can see.
    expect(formatLatitude(Number.NaN)).toBe('')
    expect(formatLatitude(undefined)).toBe('')
    expect(formatLatitude(null)).toBe('')
  })
})

describe('formatLongitude', () => {
  it('does not label an eastern longitude west', () => {
    // The first version of this took `Math.abs()` and printed "W" unconditionally, which put
    // "2.00° W" on the east coast of Spain.
    expect(formatLongitude(-4)).toBe('4.00° W')
    expect(formatLongitude(2)).toBe('2.00° E')
  })

  it('says nothing for a value that is not a number', () => {
    expect(formatLongitude(Number.NaN)).toBe('')
  })
})

describe('formatCoordinate', () => {
  it('reads latitude first, in the order people say it', () => {
    expect(formatCoordinate({ lon: -5.37, lat: 36.76 })).toBe('36.7600° N, 5.3700° W')
    expect(formatCoordinate({ lon: 151.2, lat: -33.9 })).toBe('33.9000° S, 151.2000° E')
  })

  it('answers an empty string rather than “NaN” for a missing point', () => {
    expect(formatCoordinate({})).toBe('')
    expect(formatCoordinate()).toBe('')
    expect(formatCoordinate({ lon: 'x', lat: 1 })).toBe('')
  })
})
