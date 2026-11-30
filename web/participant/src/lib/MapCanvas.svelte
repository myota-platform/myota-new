<script>
  // The map canvas: Leaflet, the tile layer, and one marker per place.
  //
  // ## Why the component is thin
  //
  // Everything that can be computed without a DOM lives in `catalogue.js` and `mapTiles.js`,
  // so the parts that a test can check are not buried behind Leaflet. This file owns the
  // imperative part — creating the map, adding markers, emitting the bounds — and nothing
  // else.
  //
  // ## Markers are buttons
  //
  // Leaflet's marker is a `<div>`; a keyboard cannot reach it. Each marker here is a
  // `divIcon` whose content is a real `<button>`, so Tab walks the pins and Enter opens the
  // sheet, which is what the previous hand-drawn map did and what the screen promises. The
  // button also stops arrow keys from reaching the map: an arrow pressed on a pin is somebody
  // moving between pins, not panning.
  //
  // ## One request per viewport
  //
  // `moveend` fires for a pan, a zoom and a programmatic fly. It is debounced, and it reports
  // the bounds as `minLon,minLat,maxLon,maxLat` — the order the contract declares — through
  // `Leaflet`'s own `toBBoxString`, so there is no projection arithmetic here to get wrong.
  import L from 'leaflet'
  import 'leaflet/dist/leaflet.css'

  import { TILE_ATTRIBUTION, TILE_MAX_ZOOM, TILE_MIN_ZOOM, TILE_URL } from '../mapTiles.js'

  let {
    places = [],
    selectedId = null,
    onselect,
    onbounds,
    /** Where the map opens when it has nothing to fit. Spain, the catalogue's centre of mass. */
    centre = { lon: -4, lat: 39.5, zoom: 6 },
  } = $props()

  /** How long after the last `moveend` the bounds are reported. */
  const SETTLE_MS = 300

  let container = $state(null)
  let map = null
  let layer = null
  const markers = new Map()
  let settle = null

  $effect(() => {
    if (!container || map) return
    map = L.map(container, {
      center: [centre.lat, centre.lon],
      zoom: centre.zoom,
      minZoom: TILE_MIN_ZOOM,
      maxZoom: TILE_MAX_ZOOM,
      // The design system puts the controls top-right; Leaflet's default is top-left.
      zoomControl: false,
      attributionControl: true,
      worldCopyJump: true,
    })
    L.control.zoom({ position: 'topright' }).addTo(map)
    layer = L.tileLayer(TILE_URL, {
      attribution: TILE_ATTRIBUTION,
      maxZoom: TILE_MAX_ZOOM,
      minZoom: TILE_MIN_ZOOM,
      // No `{s}` subdomains: tile.openstreetmap.org advises against them, and a round-robin
      // across hosts is a browser connection trick this screen does not need.
      crossOrigin: false,
    }).addTo(map)

    map.on('moveend', () => {
      clearTimeout(settle)
      settle = setTimeout(() => onbounds?.(map.getBounds().toBBoxString()), SETTLE_MS)
    })

    // The first request comes from the map itself, so the screen never has to know the
    // starting viewport.
    onbounds?.(map.getBounds().toBBoxString())

    return () => {
      clearTimeout(settle)
      map?.remove()
      map = null
      markers.clear()
    }
  })

  // One marker per place, keyed by id so a refetch moves a pin instead of rebuilding the map.
  $effect(() => {
    if (!map) return
    const live = new Set()

    for (const place of places) {
      const point = place?.centroid?.coordinates
      if (!Array.isArray(point) || point.length < 2) continue
      const [lon, lat] = point
      if (!Number.isFinite(lon) || !Number.isFinite(lat)) continue

      live.add(place.id)
      const state = place.underReview ? 'warn' : ''
      const label = `${place.name}, ${place.entityTypeCode}${
        place.underReview ? ', record under review' : ''
      }`
      const icon = L.divIcon({
        className: 'pin-wrap',
        html: `<button type="button" class="leaflet-pin ${state}" data-place="${escapeAttribute(
          place.id,
        )}" aria-label="${escapeAttribute(label)}"></button>`,
        // 40 px, not 17: the mark is a fingertip-sized target's centre, and Leaflet positions
        // the wrapper by these numbers. The pin is painted at the bottom of the box, so
        // `iconAnchor` names the tip — the coordinate — rather than the middle of the mark.
        iconSize: [40, 40],
        iconAnchor: [20, 40],
      })

      const existing = markers.get(place.id)
      if (existing) {
        existing.setLatLng([lat, lon])
        existing.setIcon(icon)
        continue
      }
      const marker = L.marker([lat, lon], { icon, keyboard: false, title: place.name }).addTo(map)
      const element = marker.getElement()
      // The listener is on the wrapper, not the button: the wrapper is the 40 px target, and a
      // click on its empty area must select the place too. Enter on the focused button fires a
      // click that bubbles here, so one handler serves a mouse and a keyboard.
      element?.addEventListener('click', (event) => {
        event.preventDefault()
        onselect?.(place)
      })
      element?.querySelector('button')?.addEventListener('keydown', (event) => {
        // Arrow keys belong to the pins, not the map: Leaflet's keyboard handler would pan the
        // viewport while somebody is tabbing between places.
        if (event.key.startsWith('Arrow')) event.stopPropagation()
      })
      markers.set(place.id, marker)
    }

    for (const [id, marker] of markers) {
      if (live.has(id)) continue
      marker.remove()
      markers.delete(id)
    }
  })

  // A place selected from the list gets the pin's focus ring drawn, without stealing focus.
  $effect(() => {
    for (const [id, marker] of markers) {
      const button = marker.getElement()?.querySelector('button')
      if (!button) continue
      button.classList.toggle('is-selected', id === selectedId)
    }
  })

  /** Moves the camera. The sheet's "Centre here" and the list's selection both use this. */
  export function centreOn(lon, lat, zoom = map?.getZoom() ?? 12) {
    map?.flyTo([lat, lon], Math.max(zoom, 10), { duration: 0.6 })
  }

  /** Frames every place currently drawn, or the default view when there are none. */
  export function fitAll() {
    if (!map) return
    const points = places
      .map((place) => place?.centroid?.coordinates)
      .filter((point) => Array.isArray(point) && point.length >= 2)
      .map(([lon, lat]) => [lat, lon])
    if (points.length === 0) {
      map.setView([centre.lat, centre.lon], centre.zoom)
      return
    }
    map.fitBounds(L.latLngBounds(points).pad(0.15), { maxZoom: 13 })
  }

  /** Escapes a value for an HTML attribute. Attribute injection is still injection. */
  function escapeAttribute(value) {
    return String(value)
      .replaceAll('&', '&amp;')
      .replaceAll('<', '&lt;')
      .replaceAll('>', '&gt;')
      .replaceAll('"', '&quot;')
      .replaceAll("'", '&#39;')
  }
</script>

<div class="map" bind:this={container} aria-label="Map of published places"></div>

<style>
  /* The design system's `.map` gives the box its size, radius and shadow; these two rules are
     what Leaflet needs on top of it. */
  .map {
    /* Leaflet positions its panes absolutely; without this they escape the rounded corners. */
    position: relative;
    /* Leaflet draws nothing until it knows the box has a height. */
    min-height: 520px;
  }
  @media (max-width: 760px) {
    .map {
      min-height: 420px;
    }
  }
</style>
