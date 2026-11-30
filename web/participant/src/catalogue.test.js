import { describe, expect, it, vi } from 'vitest'

import { Serial, centroidOf, pinState, searchPlaces, typeLabel } from './catalogue.js'

function json(status, body) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

describe('searchPlaces', () => {
  it('sends the filters the API declares, and nothing it would refuse', async () => {
    const fetchMock = vi.fn(async () => json(200, { items: [], nextCursor: null }))
    vi.stubGlobal('fetch', fetchMock)

    await searchPlaces({ q: 'grazalema', bbox: '-5.5,36.6,-5.2,36.9', limit: 10 })

    const url = fetchMock.mock.calls[0][0]
    expect(url).toContain('/v1/entities?')
    expect(url).toContain('q=grazalema')
    expect(url).toContain('bbox=-5.5%2C36.6%2C-5.2%2C36.9')
    expect(url).toContain('limit=10')
    // `status` is not sent: the API defaults to published and refuses anything else to a
    // participant, so asking would be a 401 for a screen that only wants the public list.
    expect(url).not.toContain('status=')
    vi.unstubAllGlobals()
  })

  it('reports a cancelled request as null rather than as a failure', async () => {
    // A debounced search aborts the request it superseded, and a screen that showed
    // "cancelled" while somebody typed would flicker on every keystroke.
    const abort = new DOMException('aborted', 'AbortError')
    vi.stubGlobal('fetch', vi.fn(async () => Promise.reject(abort)))

    expect(await searchPlaces({ q: 'x' })).toBeNull()
    vi.unstubAllGlobals()
  })

  it('surfaces a real failure', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => json(500, { title: 'boom', detail: 'the catalogue is down' })))

    const failure = await searchPlaces({ q: 'x' }).catch((error) => error)
    expect(failure.message).toContain('catalogue is down')
    vi.unstubAllGlobals()
  })
})

describe('Serial', () => {
  it('tells the newest request from every older one', () => {
    // The property the list and map depend on: the answer for "gra" must not overwrite the
    // answer for "graz" when it arrives second.
    const serial = new Serial()
    const first = serial.next()
    const second = serial.next()
    expect(serial.isCurrent(first)).toBe(false)
    expect(serial.isCurrent(second)).toBe(true)
  })
})

describe('typeLabel', () => {
  it('turns a code into words', () => {
    expect(typeLabel('summit')).toBe('Summit')
    expect(typeLabel('protected_area')).toBe('Protected area')
    expect(typeLabel('')).toBe('Place')
    expect(typeLabel(undefined)).toBe('Place')
  })
})

describe('centroidOf', () => {
  it('reads a GeoJSON point', () => {
    expect(centroidOf({ centroid: { type: 'Point', coordinates: [-5.37, 36.76] } })).toEqual({
      lon: -5.37,
      lat: 36.76,
    })
  })

  it('answers null for a place with none, rather than a point at zero', () => {
    // `{lon: 0, lat: 0}` is a real place in the Gulf of Guinea; a missing coordinate must not
    // become one.
    expect(centroidOf({})).toBeNull()
    expect(centroidOf({ centroid: null })).toBeNull()
    expect(centroidOf({ centroid: { coordinates: [] } })).toBeNull()
    expect(centroidOf({ centroid: { coordinates: ['a', 'b'] } })).toBeNull()
  })
})

describe('pinState', () => {
  it('marks a questioned record differently and still draws it', () => {
    expect(pinState({ underReview: true })).toBe('warn')
    expect(pinState({ underReview: false })).toBe('eligible')
    expect(pinState({})).toBe('eligible')
  })
})
