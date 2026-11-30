import { describe, expect, it } from 'vitest'

import { decide } from './guard.js'

const open = { name: 'home', path: '/', requiresSession: false }
const guarded = { name: 'activate', path: '/activate', requiresSession: true }

describe('decide', () => {
  it('renders a public screen for anybody, even before the session is read', () => {
    expect(decide(open, { loaded: false, authenticated: false })).toEqual({ action: 'render' })
    expect(decide(open, { loaded: true, authenticated: true })).toEqual({ action: 'render' })
  })

  it('waits rather than guessing while the session is being read', () => {
    // The alternative is a redirect to /login on every reload, which then has to bounce back
    // once the cookie turns out to be valid — a visible flicker on a slow connection.
    expect(decide(guarded, { loaded: false, authenticated: false })).toEqual({ action: 'wait' })
  })

  it('renders a private screen for a signed-in participant', () => {
    expect(decide(guarded, { loaded: true, authenticated: true })).toEqual({ action: 'render' })
  })

  it('sends an anonymous visitor to sign in, remembering the screen', () => {
    expect(decide(guarded, { loaded: true, authenticated: false })).toEqual({
      action: 'redirect',
      to: '/login?next=%2Factivate',
    })
  })
})
