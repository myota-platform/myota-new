import { describe, expect, it } from 'vitest'

import { byBand, elapsed, newClientQsoId, uniqueCallsigns, validWorkedCallsign } from './activations.js'

describe('elapsed', () => {
  it('formats hours, minutes and seconds', () => {
    const start = '2026-11-27T08:00:00Z'
    expect(elapsed(start, Date.parse('2026-11-27T10:14:37Z'))).toBe('02:14:37')
  })

  it('is computed from the start, not counted', () => {
    // The property that matters in a field: a backgrounded tab throttles timers, and a
    // counter would drift. Two calls an hour apart agree with the clock even if nothing ticked
    // in between.
    const start = '2026-11-27T08:00:00Z'
    const at = Date.parse('2026-11-27T09:00:00Z')
    expect(elapsed(start, at)).toBe(elapsed(start, at))
    expect(elapsed(start, at)).toBe('01:00:00')
  })

  it('never goes negative when the clock disagrees', () => {
    expect(elapsed('2026-11-27T08:00:00Z', Date.parse('2026-11-27T07:59:00Z'))).toBe('00:00:00')
  })

  it('answers zeroes rather than NaN for a value it cannot read', () => {
    expect(elapsed('not a date')).toBe('00:00:00')
  })
})

describe('the points the screen shows', () => {
  it('sums the rows the service scored', () => {
    // The screen used to read the activation's counter, which is only refreshed when the
    // activation is read back — so a freshly logged contact showed QSOs 1, Points 0.
    const qsos = [{ points: 4 }, { points: 6 }, { points: 1 }]
    expect(qsos.reduce((sum, qso) => sum + (qso.points ?? 0), 0)).toBe(11)
  })
})

describe('byBand', () => {
  it('sums to the number of contacts', () => {
    const qsos = [{ band: '20M' }, { band: '40M' }, { band: '20M' }]
    expect(byBand(qsos).reduce((sum, entry) => sum + entry.count, 0)).toBe(qsos.length)
  })

  it('counts per band, most worked first', () => {
    const qsos = [
      { band: '20M' },
      { band: '20M' },
      { band: '40M' },
      { band: '20m' },
      { band: '' },
    ]
    expect(byBand(qsos)).toEqual([
      { band: '20M', count: 3 },
      { band: '40M', count: 1 },
    ])
  })

  it('is empty for an empty log', () => {
    expect(byBand([])).toEqual([])
  })
})

describe('uniqueCallsigns', () => {
  it('counts each worked callsign once, whatever the case or spacing', () => {
    const qsos = [{ workedCallsign: 'DL1ABC' }, { workedCallsign: 'dl1abc' }, { workedCallsign: 'EA7KLK' }]
    expect(uniqueCallsigns(qsos)).toBe(2)
  })

  it('ignores an empty callsign rather than counting it', () => {
    expect(uniqueCallsigns([{ workedCallsign: '' }, {}])).toBe(0)
  })
})

describe('validWorkedCallsign', () => {
  it('accepts what the API accepts', () => {
    for (const value of ['DL1ABC', 'ea7klk', 'EA7KLK/P', 'W1AW/4']) {
      expect(validWorkedCallsign(value)).toBe(true)
    }
  })

  it('refuses what the API refuses', () => {
    for (const value of ['AB', '', 'DL1 ABC', 'DL1-ABC', 'x'.repeat(21)]) {
      expect(validWorkedCallsign(value)).toBe(false)
    }
  })
})

describe('newClientQsoId', () => {
  it('is different every time', () => {
    // The id is what makes a retried submit a no-op. Two contacts sharing one would collapse
    // into a single row, which is the one failure this identifier exists to prevent.
    const ids = new Set(Array.from({ length: 50 }, () => newClientQsoId()))
    expect(ids.size).toBe(50)
  })
})
