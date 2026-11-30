// Composing a programme policy from the rule catalogue.
//
// A policy is `{ items: [{ rule, params }] }`, where every `rule` is an id from
// `GET /v1/admin/programme-rules`. The catalogue is the single source of truth for what a
// rule is called, what it does, which parameters it takes and what they may hold — the same
// arrangement the category picker uses, and for the same reason: a screen that carries its
// own copy of the vocabulary drifts from the validator the first time one side changes.
//
// Everything here is pure so the component stays about rendering, and so the rules that
// matter — which rules may be offered, what a composed policy looks like — are testable
// without a browser.

/**
 * A plain deep copy of JSON-shaped data.
 *
 * `structuredClone` looks right and throws `DataCloneError` on a Vue reactive proxy, which
 * is exactly what a catalogue held in a `ref` hands out. That was found by correcting a
 * draft in a browser: the click did nothing and the console showed a clone error.
 */
export function cloneJson(value) {
  return value === undefined ? undefined : JSON.parse(JSON.stringify(value))
}

/** The parameters a rule takes, filled with the catalogue's defaults. */
export function defaultParams(spec) {
  const params = {}
  for (const param of spec?.params ?? []) {
    if (param.default !== undefined) params[param.name] = cloneJson(param.default)
  }
  return params
}

/** One composable item for a catalogue rule, with its defaults. */
export function newItem(spec) {
  const params = defaultParams(spec)
  return Object.keys(params).length ? { rule: spec.id, params } : { rule: spec.id }
}

/**
 * The rules a composer may offer, given what is already chosen.
 *
 * Two exclusions, both because the pair is contradictory rather than complementary: a rule
 * already present, and a rule either side marks as mutually exclusive. Filtering here is
 * what makes "the composer never offers a rule that would be refused" true rather than
 * hopeful — the server refuses the same pairs.
 */
export function availableRules(catalogue, chosen) {
  const chosenIds = new Set(chosen.map((item) => item.rule))
  const blocked = new Set()
  for (const item of chosen) {
    const spec = catalogue.find((rule) => rule.id === item.rule)
    for (const excluded of spec?.excludes ?? []) blocked.add(excluded)
    blocked.add(item.rule)
  }
  return catalogue.filter((spec) => !blocked.has(spec.id) && !chosenIds.has(spec.id))
}

/** The request body for a draft: only the fields the endpoint takes. */
export function composeItems(chosen) {
  return {
    items: chosen.map((item) => {
      const params = item.params ?? {}
      return Object.keys(params).length ? { rule: item.rule, params } : { rule: item.rule }
    }),
  }
}

/**
 * The composed items of a stored policy, or `null` when it was written before the
 * catalogue existed.
 *
 * A published version is immutable history. One published before rules were composed keeps
 * whatever shape it had, and the screen shows that shape rather than pretending it is a
 * composition or silently dropping it.
 */
export function composedItems(rules) {
  return Array.isArray(rules?.items) ? rules.items : null
}

/**
 * A rule as one readable line: `Minimum contacts: 10`, `Bands: 40m, 20m`.
 *
 * Values come from the item, falling back to the catalogue default, so a policy that
 * omitted a parameter reads the way the server would apply it.
 */
export function describeRule(item, catalogue) {
  const spec = catalogue.find((rule) => rule.id === item?.rule)
  if (!spec) return item?.rule ?? 'unknown rule'
  const given = item.params ?? {}
  const parts = []
  for (const param of spec.params ?? []) {
    const value = given[param.name] ?? param.default
    if (value === undefined || value === null) continue
    parts.push(Array.isArray(value) ? value.join(', ') : String(value))
  }
  return parts.length ? `${spec.label}: ${parts.join(' · ')}` : spec.label
}

/** Whether every chosen rule is in the catalogue — the composer's own guard. */
export function unknownRules(catalogue, chosen) {
  const known = new Set(catalogue.map((spec) => spec.id))
  return chosen.map((item) => item.rule).filter((id) => !known.has(id))
}
