import { describe, expect, it } from 'vitest'

import { matchLines, pointOf, stateClass } from './mapGeometry.js'

describe('pointOf', () => {
  it('reads a GeoJSON Point as [lat, lon], the order Leaflet takes', () => {
    // GeoJSON is [lon, lat]; Leaflet is [lat, lon]. Getting this backwards puts a Spanish place
    // in the Indian Ocean, which is visible but only after somebody looks.
    expect(pointOf({ type: 'Point', coordinates: [-5.37, 36.76] })).toEqual([36.76, -5.37])
  })

  it('answers null for a geometry it cannot use rather than a point at zero', () => {
    expect(pointOf(null)).toBeNull()
    expect(pointOf({})).toBeNull()
    expect(pointOf({ coordinates: [] })).toBeNull()
    expect(pointOf({ coordinates: ['a', 'b'] })).toBeNull()
    expect(pointOf({ coordinates: [Number.NaN, 1] })).toBeNull()
  })
})

describe('stateClass', () => {
  it('names the class the legend names', () => {
    expect(stateClass('valid')).toBe('pin-valid')
    expect(stateClass('duplicate')).toBe('pin-duplicate')
    expect(stateClass('invalid')).toBe('pin-invalid')
    expect(stateClass('promoted')).toBe('pin-promoted')
    expect(stateClass('rejected')).toBe('pin-rejected')
  })

  it('draws an unknown state as valid rather than not at all', () => {
    // A candidate nobody can see is a candidate nobody reviews.
    expect(stateClass('something-new')).toBe('pin-valid')
    expect(stateClass(undefined)).toBe('pin-valid')
  })
})

describe('matchLines', () => {
  const candidates = [
    { id: 'c1', state: 'valid', centroid: { coordinates: [-8.2151, 41.7342] } },
    { id: 'c2', state: 'valid', centroid: { coordinates: [-8.3, 41.8] } },
  ]

  it('draws an unresolved match between the two centroids', () => {
    const lines = matchLines(candidates, [
      {
        candidateId: 'c1',
        resolution: 'unresolved',
        candidateCentroid: { coordinates: [-8.2151, 41.7342] },
        entityCentroid: { coordinates: [-8.2167, 41.7333] },
      },
    ])
    expect(lines).toHaveLength(1)
    expect(lines[0].from).toEqual([41.7342, -8.2151])
    expect(lines[0].to).toEqual([41.7333, -8.2167])
  })

  it('does not draw a decided match', () => {
    // A merged row is history, and a line for it would suggest the decision is still open.
    for (const resolution of ['merge', 'new', 'skip']) {
      expect(
        matchLines(candidates, [
          {
            candidateId: 'c1',
            resolution,
            candidateCentroid: { coordinates: [-8.2, 41.7] },
            entityCentroid: { coordinates: [-8.2, 41.7] },
          },
        ]),
      ).toHaveLength(0)
    }
  })

  it('falls back to the candidate row when the conflation carries no centroid of its own', () => {
    const lines = matchLines(candidates, [
      { candidateId: 'c2', resolution: 'unresolved', entityCentroid: { coordinates: [-8.3, 41.8] } },
    ])
    expect(lines).toHaveLength(1)
    expect(lines[0].from).toEqual([41.8, -8.3])
  })

  it('skips a row whose far end is unknown, rather than drawing a line to nowhere', () => {
    // A row names an entity that was deleted after the match was proposed. A line to the
    // origin would claim a match that is not there.
    expect(
      matchLines(candidates, [
        { candidateId: 'c1', resolution: 'unresolved', candidateCentroid: { coordinates: [-8.2, 41.7] } },
      ]),
    ).toHaveLength(0)
  })
})
