import { describe, expect, it } from 'vitest'

import { NOT_FOUND, ROUTES, loginPath, match, safeNext } from './router.js'

describe('match', () => {
  it('finds every route in the table', () => {
    for (const route of ROUTES) {
      expect(match(route.path).name).toBe(route.name)
    }
  })

  it('treats a trailing slash as the same screen', () => {
    // The trailing slash is the difference between a bookmarked link working and a 404, and
    // it is invisible in a browser's address bar.
    expect(match('/login/').name).toBe('login')
    expect(match('/login///').name).toBe('login')
  })

  it('treats an empty path as the home screen', () => {
    expect(match('').name).toBe('home')
    expect(match('/').name).toBe('home')
  })

  it('answers an unknown path with the not-found route', () => {
    expect(match('/nope').name).toBe(NOT_FOUND.name)
    expect(match('/login/extra').name).toBe(NOT_FOUND.name)
  })

  it('carries the query string as parameters', () => {
    const route = match('/reset', '?token=abc123')
    expect(route.params.get('token')).toBe('abc123')
  })

  it('ignores a query on a route that takes none', () => {
    expect(match('/login', '?next=%2Faccount').params.get('next')).toBe('/account')
  })

  it('reads a place id from the path, and nothing deeper', () => {
    const route = match('/place/8f3c1e00-0000-4000-8000-000000000001')
    expect(route.name).toBe('place')
    expect(route.value).toBe('8f3c1e00-0000-4000-8000-000000000001')
    expect(match('/place').name).toBe('place')
    expect(match('/place/a/b').name).toBe('not-found')
  })

  it('decodes a percent-encoded segment', () => {
    expect(match('/place/a%20b').value).toBe('a b')
  })

  it('marks exactly the screens that need a session', () => {
    const guarded = ROUTES.filter((route) => route.requiresSession).map((route) => route.name)
    expect(guarded.sort()).toEqual(['account', 'activate'])
  })

  it('keeps the three email links on the paths the API builds', () => {
    // These are the strings `apps/core/src/email.rs` formats into every message. A rename
    // here breaks mail that is already in an inbox, so the test states them literally.
    expect(match('/verify').name).toBe('verify')
    expect(match('/reset').name).toBe('reset')
    expect(match('/email/confirm').name).toBe('email-confirm')
    expect(match('/email/revert').name).toBe('email-revert')
  })
})

describe('safeNext', () => {
  it('keeps a local path', () => {
    expect(safeNext('/account')).toBe('/account')
    expect(safeNext('/map?lat=1')).toBe('/map?lat=1')
  })

  it('refuses anything that leaves the origin', () => {
    // `//evil.example` is protocol-relative: a browser follows it off-site, which is the
    // shape that slips past a check for "starts with a slash".
    expect(safeNext('//evil.example')).toBe('/')
    expect(safeNext('https://evil.example')).toBe('/')
    expect(safeNext('/\\evil.example')).toBe('/')
    expect(safeNext('javascript:alert(1)')).toBe('/')
  })

  it('falls back to the home screen for nothing at all', () => {
    expect(safeNext(null)).toBe('/')
    expect(safeNext(undefined)).toBe('/')
    expect(safeNext('')).toBe('/')
  })
})

describe('loginPath', () => {
  it('remembers where the visitor was going', () => {
    expect(loginPath('/activate')).toBe('/login?next=%2Factivate')
  })

  it('does not add a `next` for the home screen', () => {
    expect(loginPath('/')).toBe('/login')
    expect(loginPath('')).toBe('/login')
  })
})
