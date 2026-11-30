<script>
  // One place, by id.
  //
  // This is the deep-linkable screen: a place can be quoted in a mail, bookmarked, or opened
  // from a pin's sheet. It reads `GET /v1/entities/{id}`, which returns the geometry and the
  // categories the list does not.
  //
  // The geometry is summarised, not drawn. Drawing an arbitrary polygon needs a projector and
  // a hit-test layer, and the screen's job today is to say what the catalogue holds: where the
  // place is, what it is, how big it is, and whether its record is settled.
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError } from '../api.js'
  import { centroidOf, loadPlace, typeLabel } from '../catalogue.js'
  import { formatCoordinate } from '../geo.js'

  let { route } = $props()

  const id = $derived(route.value ?? '')
  let place = $state(null)
  let loading = $state(true)
  let problem = $state(null)

  $effect(() => {
    if (id) void load(id)
  })

  async function load(entityId) {
    loading = true
    problem = null
    try {
      place = await loadPlace(entityId)
      if (place === null) loading = false
    } catch (error) {
      if (error instanceof ApiError && error.status === 404) {
        problem = 'That place is not in the published catalogue.'
      } else if (error instanceof NetworkError) {
        problem = 'The catalogue could not be reached. Check your connection.'
      } else if (error instanceof ApiError) {
        problem = error.message
      } else {
        problem = 'The place could not be read.'
      }
      place = null
    } finally {
      loading = false
    }
  }

  /** How many points the geometry holds, so a polygon's size is stated rather than implied. */
  function vertexCount(geometry) {
    if (!geometry?.coordinates) return 0
    const walk = (value) => (Array.isArray(value[0]) ? value.reduce((sum, part) => sum + walk(part), 0) : 1)
    return walk(geometry.coordinates)
  }

  const point = $derived(place ? centroidOf(place) : null)
  const vertices = $derived(place ? vertexCount(place.geometry) : 0)
</script>

{#if loading}
  <p class="quiet" role="status">Reading the place…</p>
{:else if problem}
  <section class="hero">
    <span class="tagline">Not available</span>
    <h1>That place is not on this map.</h1>
    <p class="lede">{problem}</p>
    <div class="row" style="margin-top:20px">
      <Link href="/map" className="go">Back to the map</Link>
      <Link href="/" className="btn-soft btn-line">The list</Link>
    </div>
  </section>
{:else if place}
  <section class="hero">
    <span class="tagline">{typeLabel(place.entityTypeCode)} · {place.slug}</span>
    <h1>{place.name}</h1>
    <p class="lede">
      {point ? formatCoordinate(point) : 'No coordinates on record'}
      {#if place.elevationMetres !== null && place.elevationMetres !== undefined}
        · {Math.round(place.elevationMetres)} m
      {/if}
      {#if place.underReview}
        · <strong>record under review</strong>
      {/if}
    </p>
  </section>

  <div class="split">
    <section class="card">
      <div class="card-head"><h2>The record</h2></div>
      <div class="card-body">
        <dl class="dl">
          <dt>Reference</dt><dd class="mono tiny">{place.slug}</dd>
          <dt>Type</dt><dd>{typeLabel(place.entityTypeCode)}</dd>
          <dt>Geometry</dt>
          <dd>
            {#if place.geometry}
              {place.geometry.type}{#if vertices > 1} · {vertices} points{/if}
            {:else}
              None on record
            {/if}
          </dd>
          <dt>Elevation</dt>
          <dd>
            {place.elevationMetres !== null && place.elevationMetres !== undefined
              ? `${Math.round(place.elevationMetres)} m`
              : '—'}
          </dd>
          <dt>Categories</dt>
          <dd>
            {#if place.categories?.length}
              {place.categories.map((category) => category.code).join(', ')}
            {:else}
              —
            {/if}
          </dd>
          <dt>Published</dt>
          <dd>{place.publishedAt ? new Date(place.publishedAt).toLocaleDateString() : '—'}</dd>
          <dt>Revision</dt><dd>{place.revision}</dd>
        </dl>
      </div>
    </section>

    <div class="stack">
      <section class="card">
        <div class="card-head"><h2>Work this place</h2></div>
        <div class="card-body">
          {#if place.underReview}
            <p class="tx" style="margin:0 0 12px">
              Its record is being questioned — somebody reviewing the catalogue asked for more
              information. It is still published and still counted, but check the boundary
              against the programme's own map before you travel.
            </p>
          {:else}
            <p class="tx" style="margin:0 0 12px">
              Start an activation here and log contacts as they happen. The place's name and
              elevation are captured now, so a later rename will not rewrite your log.
            </p>
            <Link
              href={`/activate?entity=${place.id}&programme=${place.programmeId}`}
              className="go"
            >
              Activate here
            </Link>
          {/if}
          <p class="tiny" style="margin:14px 0 0">
            Contacts are scored from band and mode. Awards — what the whole log adds up to —
            arrive with <strong>P6</strong>.
          </p>
        </div>
      </section>

      <section class="card">
        <div class="card-head"><h2>Where</h2></div>
        <div class="card-body">
          <p class="tx" style="margin:0 0 12px">
            {point ? formatCoordinate(point) : 'No coordinates on record'}
          </p>
          <Link href="/map" className="btn-soft btn-line">Find it on the map</Link>
        </div>
      </section>
    </div>
  </div>

  <p class="tiny" style="margin-top:20px">
    <Link href="/" style="font-weight:620">Back to the catalogue</Link>
  </p>
{/if}
