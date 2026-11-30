<script>
  // The map (mockup `participant-02`).
  //
  // Leaflet draws the published catalogue over OpenStreetMap raster tiles; the data is still
  // `GET /v1/entities?bbox=`, asked for the viewport the map is showing. The screen keeps what
  // P4 built on top of it — the detail sheet, the list of places in view, the keyboard path —
  // and drops the hand-drawn graticule, which is now the basemap's job.
  //
  // ## Keyboard
  //
  // The map container is focusable (Leaflet's keyboard handler), so arrow keys pan and `+`/`-`
  // zoom. Each pin is a real `<button>`, so Tab walks them and Enter opens the sheet; the sheet
  // is a `<dialog>`, so focus is trapped and Escape closes it and returns focus to the pin.
  import Link from '../lib/Link.svelte'
  import MapCanvas from '../lib/MapCanvas.svelte'
  import PlaceList from '../lib/PlaceList.svelte'
  import { ApiError, NetworkError } from '../api.js'
  import { centroidOf, searchPlaces, typeLabel } from '../catalogue.js'
  import { formatCoordinate } from '../geo.js'

  let places = $state([])
  let loading = $state(true)
  let problem = $state(null)
  let selected = $state(null)
  let selectedId = $state(null)
  let sheet = $state(null)
  let canvas = $state(null)
  let closeButton = $state(null)

  let inflight = null

  async function load(bbox) {
    inflight?.abort()
    inflight = new AbortController()
    loading = true
    problem = null
    try {
      const page = await searchPlaces({ bbox, limit: 100, signal: inflight.signal })
      if (page === null) return
      places = page.items
    } catch (error) {
      problem =
        error instanceof NetworkError
          ? 'The map data could not be reached. Check your connection.'
          : error instanceof ApiError
            ? error.message
            : 'The map data could not be read.'
      places = []
    } finally {
      loading = false
    }
  }

  function open(place) {
    selected = place
    selectedId = place.id
    sheet?.showModal()
    // Focus the first control rather than the dialog: a ring around the whole card says "the
    // card has focus", which is not something a person can act on.
    closeButton?.focus()
  }

  function close() {
    sheet?.close()
    selected = null
  }

  /** Focus goes back to the pin that opened the sheet, which is where the person was. */
  function returned() {
    selectedId = null
  }

  function centreOn(point) {
    canvas?.centreOn(point.lon, point.lat)
    close()
  }
</script>

<section class="hero">
  <span class="tagline">The catalogue on a map</span>
  <h1>Every published place, <em>one viewport</em> at a time.</h1>
  <p class="lede">
    Pan and zoom to change what the list asks for. A place whose record is still being
    questioned is drawn in ochre and never hidden — you need to know that before you climb the
    hill, not after.
  </p>
</section>

{#if problem}
  <p class="problem" role="alert">{problem}</p>
{/if}

<div class="map-frame">
  <MapCanvas bind:this={canvas} {places} {selectedId} onselect={open} onbounds={load} />
  <button class="map-fit btn-soft btn-line" type="button" onclick={() => canvas?.fitAll()}>
    Show every place
  </button>
  <!-- The pins carry two states and the screen has to say which is which: an ochre pin is a
       place whose record is being questioned, and a colour with no legend is decoration. -->
  <div class="map-legend">
    <span><i class="d eligible" aria-hidden="true"></i>Eligible</span>
    <span><i class="d review" aria-hidden="true"></i>Under review</span>
  </div>
  <p class="map-status tiny" role="status" aria-live="polite">
    {#if loading}
      Reading places in this viewport…
    {:else}
      {places.length} place{places.length === 1 ? '' : 's'} in this viewport
    {/if}
  </p>
</div>

<dialog bind:this={sheet} class="sheet-dialog" aria-labelledby="sheet-title" onclose={returned}>
  {#if selected}
    {@const point = centroidOf(selected)}
    <div class="row" style="margin-bottom:8px">
      <span class="chip">{typeLabel(selected.entityTypeCode)}</span>
      {#if selected.underReview}
        <span class="chip alert">Record under review</span>
      {:else}
        <span class="chip hot">Eligible</span>
      {/if}
    </div>
    <h2
      id="sheet-title"
      style="font-size:19px;font-weight:680;letter-spacing:-.02em;margin:0 0 3px"
    >
      {selected.name}
    </h2>
    <p class="tiny" style="margin:0 0 14px">
      {point ? formatCoordinate(point) : 'No coordinates on record'}
    </p>
    <dl class="dl" style="font-size:13.5px">
      <dt>Reference</dt><dd class="mono tiny">{selected.slug}</dd>
      <dt>Type</dt><dd>{typeLabel(selected.entityTypeCode)}</dd>
      <dt>Revision</dt><dd>{selected.revision}</dd>
      <dt>Updated</dt><dd>{new Date(selected.updatedAt).toLocaleDateString()}</dd>
    </dl>
    <p class="tiny" style="margin:12px 0 0">
      Activations and their history arrive with <strong>P5</strong>. The catalogue knows where
      a place is; it does not yet know who worked it.
    </p>
    <div class="row" style="margin-top:16px">
      <button class="btn-soft btn-line" type="button" bind:this={closeButton} onclick={close}>
        Close
      </button>
      {#if point}
        <button class="btn-soft btn-line" type="button" onclick={() => centreOn(point)}>
          Centre here
        </button>
      {/if}
      <span class="grow"></span>
      <Link href={`/place/${selected.id}`} className="go">Open the place</Link>
    </div>
  {/if}
</dialog>

<section class="card" style="margin-top:18px">
  <div class="card-head">
    <h2>In this viewport</h2>
    <span class="spacer"></span>
    <span class="pill-count">{places.length}</span>
  </div>
  <div class="card-body">
    {#if places.length === 0 && !loading}
      <p class="tx" style="margin:0">
        No published place falls inside this viewport. Pan towards land, or
        <button class="btn-soft btn-line" type="button" onclick={() => canvas?.fitAll()}>
          show the whole catalogue
        </button>.
      </p>
    {:else}
      <PlaceList items={places} />
    {/if}
  </div>
</section>

<style>
  .map-frame {
    position: relative;
  }

  /* Top-left, because Leaflet's zoom stack is top-right and its attribution is bottom-right:
     the two free corners are the only places a control can sit without covering something the
     map needs to show. */
  .map-fit {
    position: absolute;
    left: 12px;
    top: 12px;
    z-index: 500;
    font-size: 12.5px;
    padding: 6px 12px;
    background: rgba(255, 253, 249, 0.96);
  }

  /* Bottom-left, opposite the attribution. */
  .map-status {
    position: absolute;
    left: 14px;
    bottom: 14px;
    z-index: 500;
    margin: 0;
    background: rgba(255, 253, 249, 0.94);
    border-radius: var(--r-ctl);
    padding: 6px 11px;
    box-shadow: var(--sh-1);
    color: var(--ink-2);
  }

  /* Above the status chip, same corner, so the two read as one block of map chrome. */
  .map-legend {
    position: absolute;
    left: 14px;
    bottom: 52px;
    z-index: 500;
    display: flex;
    flex-direction: column;
    gap: 5px;
    background: rgba(255, 253, 249, 0.94);
    border-radius: var(--r-ctl);
    padding: 8px 12px;
    box-shadow: var(--sh-1);
    font-size: 12px;
    color: var(--ink-2);
  }
  .map-legend span {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    white-space: nowrap;
  }
  .map-legend .d {
    width: 9px;
    height: 9px;
    border-radius: 50%;
    display: inline-block;
  }
  /* The same two colours the pins use; a legend that does not match is worse than none. */
  .map-legend .d.eligible {
    background: var(--sage);
  }
  .map-legend .d.review {
    background: var(--ochre);
  }

  /* The sheet is the design system's card promoted to a real dialog, so focus is trapped and
     Escape closes it without any key handling of our own. */
  .sheet-dialog {
    border: 0;
    border-radius: var(--r-lg);
    padding: 22px 24px;
    background: var(--card);
    color: var(--ink);
    box-shadow: var(--sh-3);
    max-width: min(460px, 92vw);
  }
  .sheet-dialog:focus {
    outline: none;
  }
  .sheet-dialog::backdrop {
    background: rgba(52, 42, 32, 0.32);
  }
</style>
