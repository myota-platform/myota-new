<script setup>
// The review map: an import run's candidates over OpenStreetMap tiles, with a line from each
// proposed match's imported position to the place it may already be.
//
// ## Why the geometry arrives as a prop
//
// `GET /v1/imports/{runId}/conflations` carries the candidate's centroid, the matched entity's
// centroid and its name (P7's sibling change in `geodata`). Nothing here fetches: the review
// screen loads a run once, and the map draws what it was given. A map that made its own
// requests would be a second place where "which run am I looking at" can disagree.
//
// ## Markers are buttons
//
// Leaflet's marker is a `<div>`; a keyboard cannot reach it. Each marker is a `divIcon` whose
// content is a real `<button>`, so Tab walks the pins, Enter selects one, and the table and the
// map stay in step in both directions.
//
// ## Lifecycle
//
// Vue and Leaflet disagree about who owns the DOM: Leaflet wants a stable element it can mutate
// forever, Vue wants to re-render. The split here is the standard one — Vue renders one empty
// `<div>`, Leaflet owns everything inside it, and `watch` pushes prop changes into the map
// imperatively. Nothing in this component is reactive markup.
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import L from 'leaflet'
import 'leaflet/dist/leaflet.css'

import { TILE_ATTRIBUTION, TILE_MAX_ZOOM, TILE_MIN_ZOOM, TILE_URL } from '../mapTiles.js'
import { matchLines, pointOf, stateClass } from '../mapGeometry.js'

const props = defineProps({
  /** Import candidates: `{ id, name, state, centroid }`. */
  candidates: { type: Array, default: () => [] },
  /** Conflation rows: `{ candidateId, entityCentroid, entityName, score, resolution }`. */
  conflations: { type: Array, default: () => [] },
  /** The candidate whose row is selected, or null. */
  selectedId: { type: String, default: null },
})

const emit = defineEmits(['select'])

/** Where the map opens when there is nothing to fit: Spain, the catalogue's centre of mass. */
const HOME = { lat: 39.5, lon: -4, zoom: 6 }

const container = ref(null)
let map = null
/** Markers by candidate id, so a refetch moves a pin rather than replacing the map. */
const markers = new Map()
let lines = null

onMounted(() => {
  map = L.map(container.value, {
    center: [HOME.lat, HOME.lon],
    zoom: HOME.zoom,
    minZoom: TILE_MIN_ZOOM,
    maxZoom: TILE_MAX_ZOOM,
    zoomControl: false,
    attributionControl: true,
    worldCopyJump: true,
  })
  L.control.zoom({ position: 'topright' }).addTo(map)
  L.tileLayer(TILE_URL, {
    attribution: TILE_ATTRIBUTION,
    maxZoom: TILE_MAX_ZOOM,
    minZoom: TILE_MIN_ZOOM,
  }).addTo(map)
  lines = L.layerGroup().addTo(map)

  draw()
})

onBeforeUnmount(() => {
  map?.remove()
  map = null
  markers.clear()
  lines = null
})

watch(() => [props.candidates, props.conflations], draw, { deep: true })
watch(
  () => props.selectedId,
  (id) => {
    for (const [candidateId, marker] of markers) {
      marker
        .getElement()
        ?.querySelector('button')
        ?.classList.toggle('is-selected', candidateId === id)
    }
    const chosen = id ? markers.get(id) : null
    if (chosen) map?.panTo(chosen.getLatLng(), { animate: true, duration: 0.4 })
  },
)

function escapeAttribute(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;')
}

/** Redraws markers and match lines from the current props. */
function draw() {
  if (!map) return
  const seen = new Set()

  for (const candidate of props.candidates) {
    const position = pointOf(candidate.centroid)
    if (!position) continue
    seen.add(candidate.id)

    const label = `${candidate.name ?? candidate.sourceFeatureId ?? 'Candidate'} — ${candidate.state}`
    const icon = L.divIcon({
      className: 'pin-wrap',
      html: `<button type="button" class="leaflet-pin ${stateClass(candidate.state)}" data-candidate="${escapeAttribute(
        candidate.id,
      )}" aria-label="${escapeAttribute(label)}"></button>`,
      // 40 px, not 16: the mark sits at the centre of a fingertip-sized target, and the anchor
      // is the pin's tip — the coordinate — rather than the middle of the mark.
      iconSize: [40, 40],
      iconAnchor: [20, 40],
    })

    const existing = markers.get(candidate.id)
    if (existing) {
      existing.setLatLng(position)
      existing.setIcon(icon)
      continue
    }
    const marker = L.marker(position, { icon, keyboard: false, title: candidate.name ?? '' }).addTo(map)
    // The listener is on the wrapper, which is the 40 px target — a click on its empty area
    // selects too, and Enter on the focused button bubbles here.
    marker.getElement()?.addEventListener('click', (event) => {
      event.preventDefault()
      emit('select', candidate.id)
    })
    markers.set(candidate.id, marker)
  }

  for (const [id, marker] of markers) {
    if (seen.has(id)) continue
    marker.remove()
    markers.delete(id)
  }

  // The selection is applied here as well as by the watcher: a component mounted with a
  // selection already set never sees the prop *change*, so a watcher alone would leave the
  // first render unmarked.
  for (const [candidateId, marker] of markers) {
    marker
      .getElement()
      ?.querySelector('button')
      ?.classList.toggle('is-selected', candidateId === props.selectedId)
  }

  lines.clearLayers()
  for (const line of matchLines(props.candidates, props.conflations)) {
    L.polyline([line.from, line.to], {
      color: '#c05f3c',
      weight: 2,
      opacity: 0.75,
      dashArray: '6 6',
      interactive: false,
    }).addTo(lines)
  }
}

/** Frames every candidate, or returns to the default view when there are none. */
function fitAll() {
  if (!map) return
  const points = props.candidates.map((candidate) => pointOf(candidate.centroid)).filter(Boolean)
  if (points.length === 0) {
    map.setView([HOME.lat, HOME.lon], HOME.zoom)
    return
  }
  map.fitBounds(L.latLngBounds(points).pad(0.2), { maxZoom: 13 })
}

defineExpose({ fitAll })
</script>

<template>
  <div class="map-frame">
    <div ref="container" class="map" aria-label="Map of the run's candidates"></div>
    <button class="btn btn-ghost map-fit" type="button" @click="fitAll">Fit to run</button>
    <div class="map-legend">
      <span><i class="d pin-valid" aria-hidden="true"></i>Valid</span>
      <span><i class="d pin-duplicate" aria-hidden="true"></i>Possible duplicate</span>
      <span><i class="d pin-invalid" aria-hidden="true"></i>Invalid</span>
      <span><i class="d pin-promoted" aria-hidden="true"></i>Promoted</span>
    </div>
  </div>
</template>

<style scoped>
.map-frame {
  position: relative;
  margin-bottom: 16px;
}

/* The design system's `.map` gives the box its size, radius and shadow; Leaflet needs the
   box to be positioned and to have a height before it draws anything. */
.map {
  position: relative;
  min-height: 380px;
}

.map-fit {
  position: absolute;
  right: 10px;
  top: 84px;
  z-index: 500;
  font-size: 12.5px;
  padding: 5px 11px;
  background: rgba(255, 253, 249, 0.96);
}

.map-legend {
  position: absolute;
  left: 12px;
  bottom: 12px;
  z-index: 500;
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
  background: rgba(255, 253, 249, 0.94);
  border-radius: var(--r-ctl);
  padding: 7px 12px;
  box-shadow: var(--sh-1);
  font-size: 12px;
  color: var(--ink-2);
}

.map-legend span {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  white-space: nowrap;
}

.map-legend .d {
  width: 9px;
  height: 9px;
  border-radius: 50%;
  display: inline-block;
}

/* The swatches carry the pin colours. The rules live here rather than in the shared
   stylesheet because the pin rules there are scoped to `.leaflet-pin` — a swatch is not a pin,
   and the first version of this legend rendered four invisible dots for exactly that reason
   (the smoke counted the legend text and saw it, while the colours were absent). */
.map-legend .d.pin-valid {
  background: var(--sage);
}
.map-legend .d.pin-duplicate {
  background: var(--ochre);
}
.map-legend .d.pin-invalid {
  background: var(--clay);
}
.map-legend .d.pin-promoted {
  background: #7d9ab3;
}

@media (max-width: 760px) {
  .map {
    min-height: 300px;
  }
}
</style>
