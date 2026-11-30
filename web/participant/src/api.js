// The API client.
//
// The same three rules the console follows, for the same reasons:
//
//   1. **No token in storage.** The refresh credential is an HttpOnly cookie the script
//      cannot read; the access token lives in this module's memory and dies with the tab.
//      `localStorage` is readable by any script that gets injected — a cross-site scripting
//      bug would become a stolen participant session, which on this platform means somebody
//      else's callsign history.
//   2. **One refresh attempt, then give up.** A 401 triggers a single refresh and a single
//      retry. Retrying in a loop turns an expired session into a request storm.
//   3. **Relative paths only.** `/v1/...` on this origin. An absolute URL in a bundle is how
//      a build ends up quietly pointing at somebody else's server.
//
// The difference from the console is the audience: these calls carry a `participant`
// session, and the gateway refuses it on `/v1/admin/**`. Nothing here calls an admin route.

import { session } from './session.svelte.js'

/** Where the API lives. Empty means "this origin". */
const API_BASE = import.meta.env.VITE_API_BASE ?? ''

/** The access token, in memory only. */
let accessToken = null

/** The one refresh in flight, so ten parallel 401s make one request. */
let refreshInFlight = null

/** The session is gone and the caller should be sent to the sign-in page. */
export class Unauthorized extends Error {
  constructor() {
    super('the session is not valid')
    this.name = 'Unauthorized'
  }
}

/** The API could not be reached at all. Not the same as "not signed in". */
export class NetworkError extends Error {
  constructor(cause) {
    super('the API is unreachable')
    this.name = 'NetworkError'
    this.cause = cause
  }
}

/** A response that was not 2xx and not a lost session. */
export class ApiError extends Error {
  constructor(status, problem) {
    super(problem?.detail ?? problem?.title ?? `the API answered ${status}`)
    this.name = 'ApiError'
    this.status = status
    this.problem = problem
    /** The problem's `type`, e.g. `about:blank#email-unverified`. */
    this.type = problem?.type ?? null
  }

  /** Whether this is the "confirm your address first" refusal. */
  get emailUnverified() {
    return this.status === 403 && (this.type ?? '').endsWith('#email-unverified')
  }
}

async function problemOf(response) {
  try {
    return await response.json()
  } catch {
    return null
  }
}

/**
 * Exchanges the session cookie for an access token.
 *
 * Resolves to the session view, or to `null` when there is no session. A network failure
 * throws instead of returning null: an app that shows the sign-in page because the API is
 * unreachable is an app that loses what the person was doing.
 */
export async function refresh() {
  if (refreshInFlight) return refreshInFlight

  refreshInFlight = (async () => {
    let response
    try {
      response = await fetch(`${API_BASE}/v1/auth/refresh`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { accept: 'application/json' },
      })
    } catch (cause) {
      refreshInFlight = null
      throw new NetworkError(cause)
    }

    if (response.status === 401 || response.status === 403) {
      session.clear()
      accessToken = null
      refreshInFlight = null
      return null
    }
    if (!response.ok) {
      refreshInFlight = null
      throw new ApiError(response.status, await problemOf(response))
    }

    const view = await response.json()
    accessToken = view.accessToken ?? null
    session.adopt(view)
    refreshInFlight = null
    return view
  })()

  return refreshInFlight
}

/**
 * Calls the API, refreshing once on 401.
 *
 * The retry is exactly one, and only after a refresh succeeded — otherwise a dead session
 * would be retried against an endpoint that will keep refusing it.
 */
export async function api(
  path,
  { method = 'GET', body, headers = {}, retry = true, signal } = {},
) {
  const request = {
    method,
    credentials: 'same-origin',
    headers: {
      accept: 'application/json',
      ...(body === undefined ? {} : { 'content-type': 'application/json' }),
      ...(accessToken ? { authorization: `Bearer ${accessToken}` } : {}),
      ...headers,
    },
  }
  if (body !== undefined) request.body = JSON.stringify(body)
  // A screen that searches on every keystroke aborts the request it has just superseded.
  // Without this the browser keeps the connection and the older answer can still land.
  if (signal) request.signal = signal

  let response
  try {
    response = await fetch(`${API_BASE}${path}`, request)
  } catch (cause) {
    // An aborted request is not an unreachable service. Wrapping it in `NetworkError` made a
    // debounced search report "the catalogue could not be reached" on every superseded
    // keystroke, which is both wrong and alarming — so the abort is rethrown as itself and
    // the caller decides that a cancellation is silence.
    if (cause?.name === 'AbortError') throw cause
    throw new NetworkError(cause)
  }

  if (response.status === 401 && retry) {
    const renewed = await refresh()
    if (renewed) return api(path, { method, body, headers, retry: false, signal })
    throw new Unauthorized()
  }

  if (response.status === 204) return null

  if (!response.ok) {
    throw new ApiError(response.status, await problemOf(response))
  }

  const contentType = response.headers.get('content-type') ?? ''
  return contentType.includes('json') ? response.json() : response.text()
}

/** Signs in with an address and password. On success the session is adopted. */
export async function login(email, password) {
  const view = await api('/v1/auth/login', {
    method: 'POST',
    body: { email, password },
    retry: false,
  })
  accessToken = view.accessToken ?? null
  session.adopt(view)
  return view
}

/** Signs out and forgets the session, whatever the API says. */
export async function logout() {
  try {
    await api('/v1/auth/logout', { method: 'POST', retry: false })
  } catch {
    // A failed sign-out still clears this tab. Refusing to sign out because the network is
    // down is the wrong failure, and the cookie is dropped by the server's response when it
    // does arrive.
  }
  accessToken = null
  session.clear()
}

/** Reads the profile and fills the session's display fields. */
export async function loadProfile() {
  const me = await api('/v1/me')
  session.profile(me)
  return me
}

/** Creates an account. The server answers 202 whether or not the address is new. */
export function register({ email, displayName, password, participationType, callsign }) {
  return api('/v1/auth/register', {
    method: 'POST',
    retry: false,
    body: {
      email,
      displayName,
      password,
      participationType,
      ...(callsign ? { callsign } : {}),
    },
  })
}

/** Spends a verification link's token. */
export function verifyEmail(token) {
  return api('/v1/auth/verify-email', { method: 'POST', body: { token }, retry: false })
}

/** Asks for another verification link. Always answers the same way. */
export function resendVerification(email) {
  return api('/v1/auth/verification/resend', { method: 'POST', body: { email }, retry: false })
}

/** Asks for a recovery link. Always answers the same way, whether or not the address exists. */
export function requestRecovery(email) {
  return api('/v1/auth/password/forgot', { method: 'POST', body: { email }, retry: false })
}

/** Spends a recovery link's token and sets a new password. Every session is revoked. */
export function resetPassword(token, password) {
  return api('/v1/auth/password/reset', {
    method: 'POST',
    retry: false,
    body: { token, password },
  })
}

/** Completes an address change, from the link sent to the new address. */
export function confirmEmailChange(token) {
  return api('/v1/auth/email/change/confirm', { method: 'POST', body: { token }, retry: false })
}

/** Cancels an address change, from the notice sent to the old address. */
export function revertEmailChange(token) {
  return api('/v1/auth/email/change/cancel', { method: 'POST', body: { token }, retry: false })
}

/** The account's callsigns, for the logging screen to choose from. */
export function listCallsigns() {
  return api('/v1/me/callsigns')
}

/** The account's open sessions, newest first. */
export function listSessions() {
  return api('/v1/auth/sessions')
}

/** Ends one session by id. */
export function revokeSession(sessionId) {
  return api(`/v1/auth/sessions/${encodeURIComponent(sessionId)}`, { method: 'DELETE' })
}
