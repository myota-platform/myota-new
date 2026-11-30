// The category vocabulary the console offers.
//
// A category is the join key between two services: `geodata` validates an entity's
// `category_code` against the programme rows `core` owns, through the API. That makes a
// category something a person must **choose**, not something a person types: a typo is a
// second vocabulary word that looks like a category, and the entity that carries it
// becomes unclassifiable in one programme while looking fine in the database.
//
// The vocabulary has no home yet — `programme_entity_type` rows are the only record of
// which codes exist. Issue #38 (A9) gives it one: a `category` table in `myota_core`, a
// `GET /v1/admin/categories` operation, and a screen to manage it. Until then this module
// is the interim seam, and it says so in the interface wherever the list is shown.
//
// Two parts:
//
//   1. `STARTER_CATEGORIES` — a small vocabulary this platform ships with, so a fresh
//      installation can create its first programme without inventing a code. When #38
//      lands, this array becomes the seed data and this module is deleted.
//   2. `knownCategories` — the starter list merged with every code already in use on a
//      loaded programme, so an operator who introduced `glacier` last month finds it in
//      the drop-down today instead of retyping it and getting `glacier-2` by accident.

/**
 * A starter vocabulary, not the truth.
 *
 * `geometryPolicy.allowed` is the geometry the category accepts by default. A programme
 * may narrow or widen it — a summit is a point in one programme and an area in another —
 * which is why the programme row keeps its own policy.
 */
export const STARTER_CATEGORIES = Object.freeze([
  { code: 'summit', label: 'Summit', geometryPolicy: { allowed: ['Point'] } },
  { code: 'region', label: 'Region', geometryPolicy: { allowed: ['MultiPolygon'] } },
  { code: 'park', label: 'Park', geometryPolicy: { allowed: ['Polygon', 'MultiPolygon'] } },
  { code: 'island', label: 'Island', geometryPolicy: { allowed: ['Polygon', 'MultiPolygon'] } },
  { code: 'lake', label: 'Lake', geometryPolicy: { allowed: ['Polygon', 'MultiPolygon'] } },
  { code: 'trail', label: 'Trail', geometryPolicy: { allowed: ['LineString', 'MultiLineString'] } },
  { code: 'lighthouse', label: 'Lighthouse', geometryPolicy: { allowed: ['Point'] } },
  { code: 'castle', label: 'Castle', geometryPolicy: { allowed: ['Point'] } },
])

/** The fields the API takes for an entity type, and nothing else. */
function asChoice(entry) {
  return {
    code: entry.code,
    label: entry.label ?? entry.code,
    ...(entry.geometryPolicy ? { geometryPolicy: entry.geometryPolicy } : {}),
  }
}

/**
 * Every category this installation knows, keyed by code, sorted for a stable list.
 *
 * The starter entry wins where it exists — label and geometry policy both. A label is the
 * platform's word for the concept, and one programme's phrasing should not rename it
 * everywhere; the policy is the platform's default, and one programme drawing a summit as
 * an area should not silently make that every programme's default. A programme's policy is
 * used only for a code the starter list does not describe, so an installation that
 * invented `glacier` still gets a sensible entry.
 *
 * A code that appears on several programmes appears **once**. That is the whole point:
 * choosing from a list collapses the variants that typing creates.
 */
export function knownCategories(programmes = []) {
  const byCode = new Map(STARTER_CATEGORIES.map((entry) => [entry.code, asChoice(entry)]))

  for (const programme of programmes) {
    for (const entityType of programme.entityTypes ?? []) {
      if (!entityType?.code) continue
      const existing = byCode.get(entityType.code)
      if (!existing) {
        byCode.set(entityType.code, asChoice(entityType))
        continue
      }
      if (!existing.geometryPolicy && entityType.geometryPolicy) {
        byCode.set(entityType.code, { ...existing, geometryPolicy: entityType.geometryPolicy })
      }
    }
  }

  return [...byCode.values()].sort((left, right) => left.code.localeCompare(right.code))
}

/**
 * A category, ready for `PUT /v1/admin/programmes/{id}/entity-types`.
 *
 * The endpoint replaces the whole set, so every entry travels on every change — a
 * removed code stops being valid for new entities, and the ones that stay keep their
 * programme-specific geometry policy.
 */
export function asEntityTypeSet(categories) {
  return categories.map(asChoice)
}
