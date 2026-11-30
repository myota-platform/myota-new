// Turning a coordinate into something a person can read.
//
// There used to be more here — an equirectangular projection, a graticule table, pan and zoom
// arithmetic — because the map was a hand-drawn SVG. P7 replaced it with Leaflet over
// OpenStreetMap tiles; Leaflet owns the projection and the viewport now, so those functions are
// gone rather than kept as dead weight with tests that would need updating forever.
//
// What remains is the formatting the detail sheet, the place page and the list still use.

/** A latitude with its hemisphere, to two decimal places: an edge label, not a fix. */
export function formatLatitude(value) {
  if (!Number.isFinite(value)) return ''
  return `${Math.abs(value).toFixed(2)}° ${value >= 0 ? 'N' : 'S'}`
}

/** A longitude with its hemisphere. `-4` is `4.00° W`, and `2` is `2.00° E`. */
export function formatLongitude(value) {
  if (!Number.isFinite(value)) return ''
  return `${Math.abs(value).toFixed(2)}° ${value >= 0 ? 'E' : 'W'}`
}

/** A readable coordinate, to four decimal places — about eleven metres at this latitude. */
export function formatCoordinate({ lon, lat } = {}) {
  if (!Number.isFinite(lon) || !Number.isFinite(lat)) return ''
  const ns = lat >= 0 ? 'N' : 'S'
  const ew = lon >= 0 ? 'E' : 'W'
  return `${Math.abs(lat).toFixed(4)}° ${ns}, ${Math.abs(lon).toFixed(4)}° ${ew}`
}
