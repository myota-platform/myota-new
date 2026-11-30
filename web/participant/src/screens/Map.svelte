<script>
  // The map (mockup `participant-02`).
  //
  // It draws the published catalogue on a viewport: a graticule of degrees, one pin per place
  // at its centroid, and a sheet for the pin you select. There is no tile server and no
  // mapping library here — see `src/geo.js` for why — so what the screen claims is exactly
  // what `GET /v1/entities?bbox=…` answered.
  //
  // ## Keyboard
  //
  // The map is a focusable region. Arrow keys pan; `+` and `-` zoom; Tab moves through the
  // pins; Enter or Space opens the sheet, which is a `<dialog>` and therefore traps focus and
  // closes on Escape. A screen where the only way to select a place is a mouse is a screen
  // half the people who plan a hill walk cannot use.
  import Link from '../lib/Link.svelte'
  import PlaceList from '../lib/PlaceList.svelte'
  import { ApiError, NetworkError } from '../api.js'
  import { centroidOf, searchPlaces, typeLabel } from '../catalogue.js'
  import {
    bboxOf,
    boundsOf,
    centred,
    formatCoordinate,
    formatLatitude,
    formatLongitude,
    graticule,
    linePosition,
    panned,
    project,
    viewport,
    zoomed,
  } from '../geo.js'

  let view = $state(viewport())
  let places = $state([])
  let loading = $state(true)
  let problem = $state(null)
  let selected = $state(null)
  let selectedId = $state(null)
  let sheet = $state(null)
  let map = $state(null)

  const lines = $derived(graticule(view))
  const pins = $derived(
    places
      .map((place) => ({ place, point: centroidOf(place) }))
      .filter((entry) => entry.point)
      .map((entry) => ({ ...entry, position: project(entry.point.lon, entry.point.lat, view) }))
      .filter((entry) => entry.position),
  )

  let inflight = null

  // One request per viewport change: a pan or a zoom is the only thing that changes the
  // question, and the answer is the list the bounding box describes.
  $effect(() => {
    const box = bboxOf(view)
    void load(box)
  })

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

  let closeButton = $state(null)

  function open(place) {
    selected = place
    selectedId = place.id
    sheet?.showModal()
    // Focus the first control rather than the dialog: a ring around the whole card says
    // "the card has focus", which is not something a person can act on.
    closeButton?.focus()
  }

  function close() {
    sheet?.close()
    const returning = selectedId
    selected = null
    // Focus goes back to the pin that opened the sheet, which is where the person was. After
    // `close` the dialog is no longer modal, so the pin can take focus back.
    if (returning) map?.querySelector(`[data-place="${returning}"]`)?.focus()
  }

  function onMapKeydown(event) {
    // Only when the map itself has focus: an arrow key pressed on a pin must not pan, because
    // the person is trying to move between pins.
    if (event.target !== event.currentTarget) return

    const moves = {
      ArrowLeft: 'left',
      ArrowRight: 'right',
      ArrowUp: 'up',
      ArrowDown: 'down',
    }
    if (moves[event.key]) {
      event.preventDefault()
      view = panned(view, moves[event.key])
      return
    }
    if (event.key === '+' || event.key === '=') {
      event.preventDefault()
      view = zoomed(view, 'in')
      return
    }
    if (event.key === '-' || event.key === '_') {
      event.preventDefault()
      view = zoomed(view, 'out')
    }
  }

  function fit() {
    // The catalogue spans Spain and beyond; "fit" is the whole country, which is the only
    // answer that does not depend on where the person happens to be.
    view = viewport({ lon: -4, lat: 39.5, span: 12 })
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

<div
  class="map"
  bind:this={map}
  role="application"
  aria-label="Map of published places. Arrow keys pan, plus and minus zoom, Tab moves between places."
  tabindex="0"
  onkeydown={onMapKeydown}
>
  <!-- The graticule. Decorative: the coordinates are repeated in each pin's label and in the
       detail sheet, so a screen reader gets the facts without parsing a grid. -->
  <svg class="art" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
    <rect x="0" y="0" width="100" height="100" fill="#eef0e6" />
    {#each lines.lon as value (value)}
      {@const left = linePosition('lon', value, view)}
      {#if left !== null}
        <line x1={left} y1="0" x2={left} y2="100" stroke="#dfe4d5" stroke-width="0.15" />
      {/if}
    {/each}
    {#each lines.lat as value (value)}
      {@const top = linePosition('lat', value, view)}
      {#if top !== null}
        <line x1="0" y1={top} x2="100" y2={top} stroke="#dfe4d5" stroke-width="0.15" />
      {/if}
    {/each}
  </svg>

  {#each pins as { place, point, position } (place.id)}
    <button
      class="map-pin pin-button {place.underReview ? 'warn' : ''}"
      style="left:{position.left}%;top:{position.top}%"
      type="button"
      data-place={place.id}
      aria-label="{place.name}, {typeLabel(place.entityTypeCode)}, {formatCoordinate(point)}{place.underReview
        ? ', record under review'
        : ''}"
      onclick={() => open(place)}
    ></button>
  {/each}

  <div class="map-controls">
    <button type="button" aria-label="Zoom in" onclick={() => (view = zoomed(view, 'in'))}>+</button>
    <button type="button" aria-label="Zoom out" onclick={() => (view = zoomed(view, 'out'))}>−</button>
    <button type="button" aria-label="Show the whole catalogue" onclick={fit}>⤢</button>
  </div>

  <div class="map-legend" aria-hidden="true">
    <div class="row"><span class="d" style="background:var(--sage)"></span>Eligible</div>
    <div class="row"><span class="d" style="background:var(--ochre)"></span>Under review</div>
  </div>

  <p class="map-status tiny" role="status" aria-live="polite">
    {#if loading}
      Reading places in this viewport…
    {:else}
      {pins.length} place{pins.length === 1 ? '' : 's'} in this viewport
    {/if}
  </p>
</div>

<!-- Where this viewport is. A graticule with no numbers is a grid; with four, it is a place
     on Earth — and one strip reads better than four labels competing with the legend. -->
<p class="map-bounds tiny" aria-hidden="true">
  {formatLatitude(boundsOf(view).minLat)} – {formatLatitude(boundsOf(view).maxLat)}
  · {formatLongitude(boundsOf(view).maxLon)} – {formatLongitude(boundsOf(view).minLon)}
  <span class="faint">· span {view.span < 1 ? view.span.toFixed(2) : view.span.toFixed(0)}°</span>
</p>

<dialog
  bind:this={sheet}
  class="sheet-dialog"
  aria-labelledby="sheet-title"
  onclose={() => (selectedId = null)}
>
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
        <button
          class="btn-soft btn-line"
          type="button"
          onclick={() => {
            view = centred(view, point.lon, point.lat)
            close()
          }}
        >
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
    <span class="pill-count">{pins.length}</span>
  </div>
  <div class="card-body">
    {#if pins.length === 0 && !loading}
      <p class="tx" style="margin:0">
        No published place falls inside this viewport. Pan towards land, or
        <button class="btn-soft btn-line" type="button" onclick={fit}>
          show the whole catalogue
        </button>.
      </p>
    {:else}
      <PlaceList items={pins.map((entry) => entry.place)} />
    {/if}
  </div>
</section>

<style>
  /* The dialog is the design system's sheet, promoted to a real dialog so focus is trapped and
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
  /* The dialog element itself takes focus when it opens, and the browser draws its focus ring
     around the whole card — noise, not a control. Focus is moved to the Close button below,
     which shows its own ring. */
  .sheet-dialog:focus {
    outline: none;
  }
  .sheet-dialog::backdrop {
    background: rgba(52, 42, 32, 0.32);
  }

  /* A pin is a button, so it keeps the pin's shape and loses the browser's chrome. The
     design system's pin is 13 px, which is a fine mark and a poor target: on a phone that is
     smaller than a fingertip. The visual size grows a little and the hit area grows a lot,
     through a transparent outline rather than by moving the pin. */
  .pin-button {
    padding: 0;
    cursor: pointer;
    width: 17px;
    height: 17px;
    border-width: 2.5px;
  }
  .pin-button::after {
    content: '';
    position: absolute;
    inset: -14px;
    border-radius: 50%;
  }
  .pin-button:focus-visible {
    outline: 3px solid var(--sage-ink);
    outline-offset: 3px;
  }

  /* The map is the point of this screen, so it gets the height: a 340 px box with nine pins
     in it is a diagram, not a map. */
  .map {
    min-height: 520px;
  }
  @media (max-width: 760px) {
    .map {
      min-height: 420px;
    }
  }

  .map-bounds {
    margin: 8px 2px 0;
    color: var(--ink-3);
    font-variant-numeric: tabular-nums;
  }
  .faint {
    color: var(--ink-3);
    opacity: 0.75;
  }

  .map-status {
    position: absolute;
    right: 14px;
    bottom: 14px;
    z-index: 3;
    margin: 0;
    background: rgba(255, 253, 249, 0.94);
    border-radius: var(--r-ctl);
    padding: 6px 11px;
    box-shadow: var(--sh-1);
    color: var(--ink-2);
  }
</style>
