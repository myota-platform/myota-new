// The vocabulary merge, tested where it can go wrong.
//
// Three behaviours matter and each would fail quietly: a code that exists only on a
// programme must still be offered, a code on several programmes must appear once, and a
// programme's geometry policy must reach the entry rather than being dropped on the floor
// — a summit that is an area in one programme would otherwise be offered as a point.

import { describe, expect, it } from 'vitest'

import { STARTER_CATEGORIES, asEntityTypeSet, knownCategories } from './categories.js'

function programme(name, entityTypes) {
  return { id: name, name, entityTypes }
}

describe('knownCategories', () => {
  it('offers the starter vocabulary when no programme exists yet', () => {
    const offered = knownCategories([])
    expect(offered.map((entry) => entry.code)).toEqual(
      STARTER_CATEGORIES.map((entry) => entry.code).sort(),
    )
  })

  it('offers a code that only one programme uses', () => {
    const offered = knownCategories([programme('glaciers', [{ code: 'glacier', label: 'Glacier' }])])
    expect(offered.some((entry) => entry.code === 'glacier')).toBe(true)
    expect(offered.find((entry) => entry.code === 'glacier').label).toBe('Glacier')
  })

  it('collapses a code that several programmes use into one entry, keeping the starter label', () => {
    const offered = knownCategories([
      programme('a', [{ code: 'summit', label: 'SOTA summit' }]),
      programme('b', [{ code: 'summit', label: 'Peak' }]),
    ])
    const summits = offered.filter((entry) => entry.code === 'summit')
    expect(summits).toHaveLength(1)
    expect(summits[0].label).toBe('Summit')
  })

  it('takes a programme geometry policy for a code the starter list does not describe', () => {
    const offered = knownCategories([
      programme('a', [{ code: 'glacier', label: 'Glacier', geometryPolicy: { allowed: ['Polygon'] } }]),
    ])
    expect(offered.find((entry) => entry.code === 'glacier').geometryPolicy).toEqual({
      allowed: ['Polygon'],
    })
  })

  it('keeps the starter policy for a code the starter list already describes', () => {
    // A programme may draw a summit as an area, and its own row keeps that policy. The
    // drop-down still proposes the platform's default: one programme's choice should not
    // silently become every programme's default.
    const offered = knownCategories([
      programme('a', [{ code: 'summit', label: 'Summit', geometryPolicy: { allowed: ['Polygon'] } }]),
    ])
    expect(offered.find((entry) => entry.code === 'summit').geometryPolicy).toEqual({
      allowed: ['Point'],
    })
  })

  it('returns the list in code order, so the drop-down does not reshuffle between loads', () => {
    const codes = knownCategories([
      programme('a', [{ code: 'zebra', label: 'Zebra' }]),
      programme('b', [{ code: 'aardvark', label: 'Aardvark' }]),
    ]).map((entry) => entry.code)
    expect(codes).toEqual([...codes].sort())
  })

  it('survives a programme whose entity types are missing or malformed', () => {
    expect(() => knownCategories([{ id: 'x', name: 'x' }])).not.toThrow()
    expect(knownCategories([{ id: 'x', name: 'x', entityTypes: [null, {}] }])).toHaveLength(
      STARTER_CATEGORIES.length,
    )
  })
})

describe('asEntityTypeSet', () => {
  it('sends only the fields the endpoint accepts, and omits an absent policy', () => {
    const body = asEntityTypeSet([
      { code: 'glacier', label: 'Glacier', status: 'active' },
      { code: 'summit', label: 'Summit', geometryPolicy: { allowed: ['Point'] } },
    ])
    expect(body).toEqual([
      { code: 'glacier', label: 'Glacier' },
      { code: 'summit', label: 'Summit', geometryPolicy: { allowed: ['Point'] } },
    ])
  })
})
