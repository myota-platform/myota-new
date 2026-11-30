import { beforeEach, describe, expect, it, vi } from 'vitest'

// The module under test keeps its token in module scope, which is the point — so every test
// imports a fresh copy rather than reaching in to reset it.
async function freshApi() {
  vi.resetModules()
  return import('./api.js')
}

function json(status, body) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

beforeEach(() => {
  localStorage.clear()
  sessionStorage.clear()
  vi.unstubAllGlobals()
})

describe('refresh', () => {
  it('answers null and clears the session when the cookie is not valid', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => json(401, { title: 'unauthorized' })))
    const { refresh } = await freshApi()
    const { session } = await import('./session.svelte.js')

    expect(await refresh()).toBeNull()
    expect(session.authenticated).toBe(false)
  })

  it('adopts the session and keeps the token out of any storage', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => json(200, { accountId: 'a1', sessionId: 's1', accessToken: 'token-1' })),
    )
    const { refresh } = await freshApi()
    const { session } = await import('./session.svelte.js')

    const view = await refresh()
    expect(view.accountId).toBe('a1')
    expect(session.authenticated).toBe(true)
    // The refresh credential is an HttpOnly cookie and the access token is a module
    // binding. Nothing may be written to storage: both are readable by injected script.
    expect(localStorage.length).toBe(0)
    expect(sessionStorage.length).toBe(0)
  })
})

describe('api', () => {
  it('retries once after a successful refresh, with the new token', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(json(401, { title: 'expired' }))
      .mockResolvedValueOnce(json(200, { accountId: 'a1', sessionId: 's1', accessToken: 'new' }))
      .mockResolvedValueOnce(json(200, { id: 'a1', email: 'ea@example.org' }))
    vi.stubGlobal('fetch', fetchMock)
    const { api } = await freshApi()

    const me = await api('/v1/me')

    expect(fetchMock).toHaveBeenCalledTimes(3)
    expect(me.email).toBe('ea@example.org')
    expect(fetchMock.mock.calls[2][1].headers.authorization).toBe('Bearer new')
  })

  it('throws Unauthorized after one refresh, not in a loop', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(json(401, { title: 'expired' }))
      .mockResolvedValueOnce(json(401, { title: 'no cookie' }))
    vi.stubGlobal('fetch', fetchMock)
    const { api, Unauthorized } = await freshApi()

    await expect(api('/v1/me')).rejects.toBeInstanceOf(Unauthorized)
    // One request, one refresh attempt. A retry loop turns an ended session into a storm.
    expect(fetchMock).toHaveBeenCalledTimes(2)
  })

  it('surfaces a failed request as an ApiError carrying the problem', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        json(400, {
          type: 'about:blank#validation-failed',
          title: 'Request validation failed',
          detail: 'A password needs at least 12 characters; this one has 10.',
        }),
      ),
    )
    const { login, ApiError } = await freshApi()

    const failure = await login('ea@example.org', 'short').catch((error) => error)
    expect(failure).toBeInstanceOf(ApiError)
    expect(failure.message).toContain('at least 12 characters')
  })
})

describe('login', () => {
  it('adopts the session and writes nothing to storage', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => json(200, { accountId: 'a1', sessionId: 's1', accessToken: 'token' })),
    )
    const { login } = await freshApi()
    const { session } = await import('./session.svelte.js')

    await login('ea@example.org', 'a-long-enough-password')

    expect(session.authenticated).toBe(true)
    expect(localStorage.length).toBe(0)
    expect(sessionStorage.length).toBe(0)
  })

  it('marks the unconfirmed-address refusal so the screen can offer a resend', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        json(403, {
          type: 'about:blank#email-unverified',
          title: 'Confirm your address first',
          detail: 'Confirm your address first. The email has a link.',
        }),
      ),
    )
    const { login, ApiError } = await freshApi()

    const failure = await login('ea@example.org', 'a-long-enough-password').catch((error) => error)
    expect(failure).toBeInstanceOf(ApiError)
    expect(failure.emailUnverified).toBe(true)
  })
})
