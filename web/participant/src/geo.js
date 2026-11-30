// Turning coordinates into positions on a rectangle, and back.
//
// The map is not a tile renderer. It is an equirectangular projection of a viewport — which
// is what a graticule of longitude and latitude lines already looks like at the scale of one
// country — with pins placed by percentage. That keeps the screen honest: it shows where the
// catalogue says a place is, and it does so without a tile server, a raster cache, or a
// mapping library that would need a network policy and a licence key.
//
// The projection is deliberately *not* Web Mercator. At the latitudes this platform serves
// the difference is under a percent, and an equirectangular viewport keeps the arithmetic
// small enough to read: a pin's position is its coordinate's distance from the corner divided
// by the span.

/** A viewport, in degrees, with a zoom level for the controls. */
export function viewport({ lon = -4, lat = 39.5, span = 12 } = {}) {
  return { lon, lat, span }
}

/** The bounding box a viewport covers, as `minLon,minLat,maxLon,maxLat`. */
export function boundsOf(view) {
  const halfLon = view.span / 2
  // Latitude is compressed by the cosine of the mid-latitude; without it a country drawn at
  // 40°N looks stretched, and a pin sits visibly away from the place it names.
  const halfLat = (view.span / 2) * Math.cos((view.lat * Math.PI) / 180)
  const clamp = (value, low, high) => Math.min(high, Math.max(low, value))
  return {
    minLon: clamp(view.lon - halfLon, -180, 180),
    maxLon: clamp(view.lon + halfLon, -180, 180),
    minLat: clamp(view.lat - halfLat, -85, 85),
    maxLat: clamp(view.lat + halfLat, -85, 85),
  }
}

/** The `bbox` query value for a viewport. */
export function bboxOf(view) {
  const { minLon, minLat, maxLon, maxLat } = boundsOf(view)
  return [minLon, minLat, maxLon, maxLat].map((value) => value.toFixed(4)).join(',')
}

/**
 * Where a coordinate sits inside a viewport, as percentages.
 *
 * Returns `null` outside the box, so a caller can skip drawing it rather than clamping a pin
 * onto the edge — a pin on the edge claims a place is at the boundary of the view, which is a
 * different and wrong statement.
 */
export function project(lon, lat, view) {
  // `Number.isFinite` rather than a range check: every comparison against `NaN` is false, so
  // a missing coordinate would sail through `< minLon || > maxLon` and come back as a pin at
  // `NaN%` — which a browser quietly drops, and a test cannot see.
  if (!Number.isFinite(lon) || !Number.isFinite(lat)) return null
  const { minLon, maxLon, minLat, maxLat } = boundsOf(view)
  if (maxLon <= minLon || maxLat <= minLat) return null
  if (lon < minLon || lon > maxLon || lat < minLat || lat > maxLat) return null
  return {
    left: ((lon - minLon) / (maxLon - minLon)) * 100,
    // Latitude grows northwards and a rectangle grows downwards.
    top: (1 - (lat - minLat) / (maxLat - minLat)) * 100,
  }
}

/** Zoom in or out by one step, clamped to the range the controls offer. */
export function zoomed(view, direction) {
  const factor = direction === 'in' ? 1 / 2 : 2
  const span = Math.min(180, Math.max(0.05, view.span * factor))
  return { ...view, span }
}

/** Pans by a fraction of the current span. Arrow keys move by a quarter of the screen. */
export function panned(view, direction, fraction = 0.25) {
  const step = view.span * fraction
  const { minLat, maxLat } = boundsOf(view)
  const lon = view.lon
  const lat = view.lat
  switch (direction) {
    case 'left':
      return { ...view, lon: lon - step }
    case 'right':
      return { ...view, lon: lon + step }
    case 'up':
      return { ...view, lat: lat + (maxLat - minLat) * fraction }
    case 'down':
      return { ...view, lat: lat - (maxLat - minLat) * fraction }
    default:
      return view
  }
}

/** Centres the viewport on a point, keeping the current zoom. */
export function centred(view, lon, lat) {
  return { ...view, lon, lat }
}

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
export function formatCoordinate({ lon, lat }) {
  if (typeof lon !== 'number' || typeof lat !== 'number') return ''
  const ns = lat >= 0 ? 'N' : 'S'
  const ew = lon >= 0 ? 'E' : 'W'
  return `${Math.abs(lat).toFixed(4)}° ${ns}, ${Math.abs(lon).toFixed(4)}° ${ew}`
}

/** The graticule lines a viewport should draw, at a step that keeps them a sensible number. */
export function graticule(view) {
  const { minLon, maxLon, minLat, maxLat } = boundsOf(view)
  const step = niceStep(view.span)
  const lines = { lon: [], lat: [] }
  for (let value = Math.ceil(minLon / step) * step; value <= maxLon; value += step) {
    lines.lon.push(Number(value.toFixed(6)))
  }
  for (let value = Math.ceil(minLat / step) * step; value <= maxLat; value += step) {
    lines.lat.push(Number(value.toFixed(6)))
  }
  return lines
}

/** A step from the 1-2-5 series, so lines land on round numbers of degrees. */
function niceStep(span) {
  const target = span / 6
  const magnitude = 10 ** Math.floor(Math.log10(target))
  const normalised = target / magnitude
  if (normalised <= 1) return magnitude
  if (normalised <= 2) return 2 * magnitude
  if (normalised <= 5) return 5 * magnitude
  return 10 * magnitude
}

/** The position of a graticule value inside the viewport, as a percentage. */
export function linePosition(kind, value, view) {
  const { minLon, maxLon, minLat, maxLat } = boundsOf(view)
  if (kind === 'lon') {
    return maxLon > minLon ? ((value - minLon) / (maxLon - minLon)) * 100 : null
  }
  return maxLat > minLat ? (1 - (value - minLat) / (maxLat - minLat)) * 100 : null
}
