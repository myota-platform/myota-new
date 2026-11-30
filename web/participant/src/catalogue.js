// The published catalogue, as the app reads it.
//
// Two endpoints, both anonymous: `GET /v1/entities` and `GET /v1/entities/{id}`. The API has
// already decided what a participant may see — drafts and in-review entities are a `404` —
// so this module filters nothing and grants nothing. It shapes, and it keeps the last answer
// from an older request from overwriting a newer one.
//
// ## Latest answer wins
//
// A search box fires a request per keystroke once the debounce has settled, and two requests
// can return out of order: the answer for "gra" can land after the answer for "graz". A naive
// `await` chain paints the stale list. Every call here takes a token from `Serial` and drops
// its own result if a newer call has started.

import { api } from './api.js'

/** A place as the list returns it: no geometry, by design. */
export function isPlace(value) {
  return typeof value === 'object' && value !== null && typeof value.id === 'string'
}

/**
 * Keeps the newest request's answer.
 *
 * One instance per screen, because two screens searching at once should not cancel each
 * other.
 */
export class Serial {
  #issued = 0

  /** A fresh token. Hold it, do the work, then ask `isCurrent`. */
  next() {
    this.#issued += 1
    return this.#issued
  }

  /** Whether `token` is still the newest one issued. */
  isCurrent(token) {
    return token === this.#issued
  }
}

/**
 * Searches the published catalogue.
 *
 * `signal` aborts the request when the field changes again; the abort is reported as
 * `null` rather than as an error, because a cancelled keystroke is not a failure and a
 * screen that shows "cancelled" while somebody types is a screen that flickers.
 */
export async function searchPlaces({ q, bbox, programme, category, limit = 25, signal } = {}) {
  const query = new URLSearchParams()
  if (q) query.set('q', q)
  if (bbox) query.set('bbox', bbox)
  if (programme) query.set('programme', programme)
  if (category) query.set('category', category)
  query.set('limit', String(limit))

  try {
    return await api(`/v1/entities?${query}`, { signal, retry: false })
  } catch (error) {
    if (error?.name === 'AbortError') return null
    throw error
  }
}

/** One place, with its geometry and categories. */
export async function loadPlace(id, { signal } = {}) {
  try {
    return await api(`/v1/entities/${encodeURIComponent(id)}`, { signal, retry: false })
  } catch (error) {
    if (error?.name === 'AbortError') return null
    throw error
  }
}

/**
 * A short label for an entity type code.
 *
 * The code is the programme's (`summit`, `park`, `lighthouse`). The API does not send a label
 * with an entity — the vocabulary lives in `core` and is fetched by `geodata` for validation —
 * so this is a display fallback: the code with underscores turned into spaces and the first
 * letter raised. A code nobody has seen still reads as words, which is the point.
 */
export function typeLabel(code) {
  if (!code) return 'Place'
  const words = String(code).replace(/[_-]+/g, ' ')
  return words.charAt(0).toUpperCase() + words.slice(1)
}

/** The pin class for a place: a questioned record is drawn differently, never hidden. */
export function pinState(place) {
  return place?.underReview ? 'warn' : 'eligible'
}

/** A place's coordinates from its centroid, or `null` when it has none. */
export function centroidOf(place) {
  const coordinates = place?.centroid?.coordinates
  if (!Array.isArray(coordinates) || coordinates.length < 2) return null
  const [lon, lat] = coordinates
  if (typeof lon !== 'number' || typeof lat !== 'number') return null
  return { lon, lat }
}
