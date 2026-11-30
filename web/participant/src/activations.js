// The activation surface: start one, log contacts against it, close it.
//
// The API is `POST /v1/activations`, `POST /v1/activations/{id}/qsos`, `GET /v1/activations/{id}`
// and `POST /v1/activations/{id}/close`. Every call carries the participant's own token; the
// service answers 404 for an activation that is somebody else's, so this module never has to
// know who owns what.
//
// ## The client id
//
// Each contact is sent with a `clientQsoId` generated here, once, before the request. A retry
// — because the connection dropped, or because the person pressed the button twice — sends the
// same id and the service answers with the row it already wrote. That is why the id is
// generated when the form is submitted and kept until the submit succeeds, not regenerated on
// every attempt.
//
// ## The timer
//
// Elapsed time is computed from `startedAt`, not counted by a ticking variable: a counter
// drifts when the tab is backgrounded and a browser throttles timers, and a log entry stamped
// by a drifted counter is a log entry with the wrong time on it.

import { api } from './api.js'

/** The bands the logging screen offers first, in the order an operator sweeps them. */
export const BANDS = ['160M', '80M', '40M', '30M', '20M', '17M', '15M', '12M', '10M', '6M', '2M', '70CM']

/** The modes the logging screen offers first. */
export const MODES = ['CW', 'SSB', 'FM', 'FT8', 'FT4', 'RTTY', 'PSK', 'AM', 'DV']

/** One activation, as the API returns it. */
export async function start({ callsign, entityId, programmeId, startedAt }) {
  return api('/v1/activations', {
    method: 'POST',
    body: {
      callsign,
      entityId,
      programmeId,
      ...(startedAt ? { startedAt } : {}),
    },
  })
}

/** One activation with its log. */
export function read(id) {
  return api(`/v1/activations/${encodeURIComponent(id)}`)
}

/** The participant's own activations, newest first. */
export function list({ status } = {}) {
  const query = new URLSearchParams()
  if (status) query.set('status', status)
  const suffix = query.toString()
  return api(`/v1/activations${suffix ? `?${suffix}` : ''}`)
}

/** Ends an activation. A second call is a `409`, which the screen reports rather than hides. */
export function close(id, endedAt) {
  return api(`/v1/activations/${encodeURIComponent(id)}/close`, {
    method: 'POST',
    body: endedAt ? { endedAt } : {},
  })
}

/**
 * Logs one contact.
 *
 * The caller passes the `clientQsoId`; this does not generate one, because the identity
 * belongs to the form's submit and not to the request that carries it.
 */
export function logQso(id, contact) {
  return api(`/v1/activations/${encodeURIComponent(id)}/qsos`, {
    method: 'POST',
    body: contact,
  })
}

/** A client id for one contact. `crypto.randomUUID` is available in every browser this app serves. */
export function newClientQsoId() {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  // A browser without it still gets an id that is unique enough for one device's log.
  return `c-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`
}

/** Hours, minutes, seconds since `startedAt`, as `02:14:37`. */
export function elapsed(startedAt, now = Date.now()) {
  const started = new Date(startedAt).valueOf()
  if (Number.isNaN(started)) return '00:00:00'
  const total = Math.max(0, Math.floor((now - started) / 1000))
  const hours = Math.floor(total / 3600)
  const minutes = Math.floor((total % 3600) / 60)
  const seconds = total % 60
  return [hours, minutes, seconds].map((value) => String(value).padStart(2, '0')).join(':')
}

/**
 * The log grouped by band, most worked first.
 *
 * Counted from the contacts the screen holds, not from the activation's counters: the
 * counters are the service's answer to "how many", and the breakdown needs the rows.
 */
export function byBand(qsos) {
  const counts = new Map()
  for (const qso of qsos) {
    const band = String(qso.band ?? '').toUpperCase()
    if (!band) continue
    counts.set(band, (counts.get(band) ?? 0) + 1)
  }
  return [...counts.entries()]
    .map(([band, count]) => ({ band, count }))
    .sort((left, right) => right.count - left.count || left.band.localeCompare(right.band))
}

/** How many distinct worked callsigns the log holds. */
export function uniqueCallsigns(qsos) {
  return new Set(qsos.map((qso) => String(qso.workedCallsign ?? '').toUpperCase()).filter(Boolean)).size
}

/** Whether a worked callsign looks like one the API will accept: 3–20 characters, no spaces. */
export function validWorkedCallsign(value) {
  const trimmed = String(value ?? '').trim().toUpperCase()
  return trimmed.length >= 3 && trimmed.length <= 20 && /^[A-Z0-9/]+$/.test(trimmed)
}
