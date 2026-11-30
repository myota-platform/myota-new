// Awards, as the participant app reads them.
//
// Two shapes: a definition (what the award requires) and progress (how far this account has
// got). The server evaluates; nothing here scores anything. A client that recomputed a
// requirement would be a second answer to the same question, and the two would disagree the
// first time the rule vocabulary changed.

import { api } from './api.js'

/** The active awards, optionally for one programme. */
export function list({ programmeId } = {}) {
  const query = programmeId ? `?programmeId=${encodeURIComponent(programmeId)}` : ''
  return api(`/v1/awards${query}`)
}

/** One award's definition. */
export function read(awardId) {
  return api(`/v1/awards/${encodeURIComponent(awardId)}`)
}

/** The signed-in account's progress toward one award. */
export function progress(awardId) {
  return api(`/v1/awards/${encodeURIComponent(awardId)}/progress`)
}

/**
 * Requests an award.
 *
 * A `409` is meaningful twice over: `#award-not-satisfied` carries the progress that says what
 * is missing, and a plain conflict means the account already holds it. The caller tells them
 * apart by the problem's `type`.
 */
export function request(awardId, note) {
  return api(`/v1/awards/${encodeURIComponent(awardId)}/requests`, {
    method: 'POST',
    body: note ? { note } : {},
  })
}

/** The certificates this account holds. */
export function mine() {
  return api('/v1/awards/mine')
}

/** A short-lived download URL for one certificate. */
export function certificateUrl(issuanceId) {
  return api(`/v1/awards/mine/${encodeURIComponent(issuanceId)}`)
}

/** How far along one requirement is, as a percentage the card can draw. */
export function share(requirement) {
  if (!requirement || !requirement.need) return 0
  return Math.max(0, Math.min(100, (requirement.have / requirement.need) * 100))
}

/** Whether a progress document says the award has been earned. */
export function earned(progressDocument) {
  return Boolean(progressDocument?.satisfied)
}

/** The requirements, unmet first — the server already sorts them, and this keeps the order. */
export function requirements(progressDocument) {
  return progressDocument?.result?.requirements ?? []
}
