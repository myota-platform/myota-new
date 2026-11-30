<script>
  // A list of places, shared by Discover and the map's "nearby" panel.
  //
  // A list rather than a table: a table at 390 px has to either scroll sideways or drop
  // columns, and both hide the thing a person is looking for. Each row is one anchor, so the
  // whole row is the target and a keyboard reaches it as one element.
  import Link from './Link.svelte'
  import { centroidOf, typeLabel } from '../catalogue.js'
  import { formatCoordinate } from '../geo.js'

  let { items } = $props()
</script>

<ul class="places">
  {#each items as place (place.id)}
    {@const point = centroidOf(place)}
    <li>
      <Link href={`/place/${place.id}`} className="place">
        <div class="place-top">
          <h3>{place.name}</h3>
          {#if place.underReview}
            <span class="chip alert">Under review</span>
          {/if}
        </div>
        <div class="where">
          {typeLabel(place.entityTypeCode)}
          {#if point}
            · {formatCoordinate(point)}
          {/if}
        </div>
        <div class="chips">
          <span class="chip">{typeLabel(place.entityTypeCode)}</span>
          {#if place.underReview}
            <span class="chip alert">Record questioned</span>
          {:else}
            <span class="chip hot">Eligible</span>
          {/if}
        </div>
      </Link>
    </li>
  {/each}
</ul>

<style>
  .places {
    list-style: none;
    margin: 0;
    padding: 0;
  }
</style>
