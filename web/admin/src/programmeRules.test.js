// The composition helpers, tested where they decide something.
//
// Three behaviours carry the feature: what a composer may offer, what a request body looks
// like, and how a stored policy reads. Each would fail quietly — a rule offered that the
// server refuses, a body carrying a stray field, a legacy version rendered as if it were a
// composition.

import { describe, expect, it } from 'vitest'

import {
  availableRules,
  composeItems,
  composedItems,
  defaultParams,
  describeRule,
  newItem,
  unknownRules,
} from './programmeRules.js'

const CATALOGUE = [
  {
    id: 'activation.minimum_qsos',
    group: 'activation',
    label: 'Minimum contacts',
    description: 'An activation needs this many contacts.',
    provenance: 'POTA',
    excludes: [],
    params: [{ name: 'count', label: 'Contacts', kind: 'integer', default: 10, minimum: 1, maximum: 1000 }],
  },
  {
    id: 'activation.utc_day_window',
    group: 'activation',
    label: 'One UTC day',
    provenance: 'POTA',
    excludes: ['activation.max_duration_hours'],
    params: [],
  },
  {
    id: 'activation.max_duration_hours',
    group: 'activation',
    label: 'Maximum duration',
    provenance: 'SOTA',
    excludes: ['activation.utc_day_window'],
    params: [{ name: 'hours', label: 'Hours', kind: 'integer', default: 24, minimum: 1, maximum: 48 }],
  },
  {
    id: 'qso.allowed_bands',
    group: 'qso',
    label: 'Bands',
    provenance: 'SOTA',
    excludes: [],
    params: [
      { name: 'bands', label: 'Bands that count', kind: 'band_list', default: ['40m', '20m'], options: ['160m', '40m', '20m', '2m'] },
    ],
  },
]

describe('availableRules', () => {
  it('offers every rule when nothing is chosen', () => {
    expect(availableRules(CATALOGUE, []).map((spec) => spec.id)).toEqual(CATALOGUE.map((spec) => spec.id))
  })

  it('never offers a rule that is already chosen', () => {
    const offered = availableRules(CATALOGUE, [{ rule: 'activation.minimum_qsos' }])
    expect(offered.map((spec) => spec.id)).not.toContain('activation.minimum_qsos')
  })

  it('never offers a rule the chosen one excludes, in either direction', () => {
    const offered = availableRules(CATALOGUE, [{ rule: 'activation.utc_day_window' }])
    expect(offered.map((spec) => spec.id)).not.toContain('activation.max_duration_hours')

    const reverse = availableRules(CATALOGUE, [{ rule: 'activation.max_duration_hours' }])
    expect(reverse.map((spec) => spec.id)).not.toContain('activation.utc_day_window')
  })
})

describe('newItem and defaultParams', () => {
  it('fills the catalogue defaults, so adding a rule asks no question', () => {
    const spec = CATALOGUE[0]
    expect(defaultParams(spec)).toEqual({ count: 10 })
    expect(newItem(spec)).toEqual({ rule: 'activation.minimum_qsos', params: { count: 10 } })
  })

  it('omits params entirely for a rule that takes none', () => {
    expect(newItem(CATALOGUE[1])).toEqual({ rule: 'activation.utc_day_window' })
  })

  it('copies list defaults rather than sharing them', () => {
    const first = defaultParams(CATALOGUE[3])
    const second = defaultParams(CATALOGUE[3])
    first.bands.push('2m')
    expect(second.bands).toEqual(['40m', '20m'])
  })
})

describe('composeItems', () => {
  it('sends only rule and params, and drops an empty params object', () => {
    expect(
      composeItems([
        { rule: 'activation.minimum_qsos', params: { count: 10 } },
        { rule: 'activation.utc_day_window', params: {} },
      ]),
    ).toEqual({
      items: [{ rule: 'activation.minimum_qsos', params: { count: 10 } }, { rule: 'activation.utc_day_window' }],
    })
  })
})

describe('composedItems', () => {
  it('returns the items of a composed policy', () => {
    expect(composedItems({ items: [{ rule: 'activation.utc_day_window' }] })).toEqual([
      { rule: 'activation.utc_day_window' },
    ])
  })

  it('returns null for a policy written before the catalogue, rather than inventing one', () => {
    expect(composedItems({ duplicateWindowDays: 1 })).toBeNull()
    expect(composedItems(null)).toBeNull()
  })
})

describe('describeRule', () => {
  it('reads a parameterised rule as one line', () => {
    expect(describeRule({ rule: 'activation.minimum_qsos', params: { count: 10 } }, CATALOGUE)).toBe(
      'Minimum contacts: 10',
    )
  })

  it('falls back to the catalogue default when a policy omitted it', () => {
    expect(describeRule({ rule: 'activation.max_duration_hours' }, CATALOGUE)).toBe('Maximum duration: 24')
  })

  it('joins a list', () => {
    expect(describeRule({ rule: 'qso.allowed_bands', params: { bands: ['40m', '20m'] } }, CATALOGUE)).toBe(
      'Bands: 40m, 20m',
    )
  })

  it('names a rule the catalogue no longer has instead of rendering it blank', () => {
    expect(describeRule({ rule: 'qso.retired_rule' }, CATALOGUE)).toBe('qso.retired_rule')
  })
})

describe('unknownRules', () => {
  it('lists the chosen rules the catalogue does not carry', () => {
    expect(
      unknownRules(CATALOGUE, [{ rule: 'activation.minimum_qsos' }, { rule: 'qso.gone' }]),
    ).toEqual(['qso.gone'])
  })
})
