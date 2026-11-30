import { describe, expect, it } from 'vitest'

import { earned, requirements, share } from './awards.js'

const progress = {
  satisfied: false,
  result: {
    satisfied: false,
    requirements: [
      { rule: 'qso_count', have: 40, need: 100, met: false, label: '100 contacts logged' },
      { rule: 'distinct_entities', have: 12, need: 10, met: true, label: '10 different places' },
    ],
  },
}

describe('requirements', () => {
  it('reads the conditions the server evaluated', () => {
    expect(requirements(progress)).toHaveLength(2)
  })

  it('answers an empty list rather than throwing on a document that has none', () => {
    // The screen calls this for every award, including one whose progress read failed.
    expect(requirements(null)).toEqual([])
    expect(requirements({})).toEqual([])
    expect(requirements({ result: {} })).toEqual([])
  })
})

describe('share', () => {
  it('draws a partly met condition as a percentage', () => {
    expect(share({ have: 40, need: 100 })).toBe(40)
  })

  it('caps at 100 rather than overflowing the bar', () => {
    expect(share({ have: 120, need: 100 })).toBe(100)
  })

  it('is zero when there is nothing to measure', () => {
    // A rule with `need: 0` cannot be validated, so this is a guard rather than a case; the
    // alternative is a division by zero that renders `NaN%`.
    expect(share({ have: 5, need: 0 })).toBe(0)
    expect(share(null)).toBe(0)
  })
})

describe('earned', () => {
  it('is the server’s answer, not the client’s arithmetic', () => {
    expect(earned({ satisfied: true })).toBe(true)
    expect(earned(progress)).toBe(false)
    expect(earned(null)).toBe(false)
  })
})
