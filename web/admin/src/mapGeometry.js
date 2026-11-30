// The arithmetic the review map does, without Leaflet.
//
// Kept out of the component so it can be tested directly: the rules below (which rows draw a
// line, where each end comes from, what colour a state is) are the ones that go wrong quietly —
// a line drawn to the wrong place looks like a plausible match, which is worse than no line.

/** A `[lat, lon]` pair from a GeoJSON Point, or null. */
export function pointOf(geometry) {
  const coordinates = geometry?.coordinates
  if (!Array.isArray(coordinates) || coordinates.length < 2) return null
  const [lon, lat] = coordinates
  if (!Number.isFinite(lon) || !Number.isFinite(lat)) return null
  return [lat, lon]
}

/** The pin class for a candidate's state. An unknown state is drawn as valid rather than not
 *  drawn — a candidate nobody can see is a candidate nobody reviews. */
export function stateClass(state) {
  return (
    {
      valid: 'pin-valid',
      duplicate: 'pin-duplicate',
      invalid: 'pin-invalid',
      promoted: 'pin-promoted',
      rejected: 'pin-rejected',
    }[state] ?? 'pin-valid'
  )
}

/**
 * The proposed matches worth drawing: unresolved, with both ends known.
 *
 * The near end is the conflation's own `candidateCentroid`; the fallback to the candidate row is
 * for a response produced before that field existed. The far end is `entityCentroid`, which is
 * absent when the row names no entity or the entity was deleted — and a line to nowhere would
 * claim a match that is not there.
 */
export function matchLines(candidates, conflations) {
  const byId = new Map(candidates.map((candidate) => [candidate.id, candidate]))
  const lines = []
  for (const row of conflations) {
    if (row.resolution !== 'unresolved') continue
    const from = pointOf(row.candidateCentroid) ?? pointOf(byId.get(row.candidateId)?.centroid)
    const to = pointOf(row.entityCentroid)
    if (!from || !to) continue
    lines.push({ candidateId: row.candidateId, from, to })
  }
  return lines
}
