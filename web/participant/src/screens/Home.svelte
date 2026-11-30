<script>
  // Discover.
  //
  // Mockup `participant-01`, with the catalogue P3 serves. Two states on purpose: a visitor
  // who is not signed in gets the front door, and a participant gets the list. The list is
  // the same component a search result lands in, so a screen with a query and a screen
  // without one cannot drift apart.
  //
  // The search is a `<form>` rather than a keystroke listener alone: Enter must work, the
  // field must be submittable with a keyboard, and a debounced request that fires without a
  // submit is a hint rather than a navigation.
  import Link from '../lib/Link.svelte'
  import PlaceList from '../lib/PlaceList.svelte'
  import { NetworkError, ApiError } from '../api.js'
  import { Serial, searchPlaces } from '../catalogue.js'
  import { session } from '../session.svelte.js'

  /** How long after the last keystroke the field asks the API. */
  const DEBOUNCE_MS = 250

  const serial = new Serial()

  let query = $state('')
  let places = $state(null)
  let busy = $state(false)
  let problem = $state(null)
  let nextCursor = $state(null)
  let timer = null
  let inflight = null

  // The first page, once, when the catalogue screen is reached. `null` means "not asked yet"
  // rather than "empty", so the status line can tell the two apart.
  $effect(() => {
    if (session.authenticated && places === null && !busy) void run('')
  })

  async function run(text, { append = false } = {}) {
    const token = serial.next()
    inflight?.abort()
    inflight = new AbortController()
    busy = true
    problem = null
    try {
      const page = await searchPlaces({
        q: text,
        limit: 25,
        signal: inflight.signal,
      })
      // A cancelled request answers `null`; an older request that resolves late is dropped
      // here rather than painted over a newer list.
      if (page === null || !serial.isCurrent(token)) return
      places = append ? [...(places ?? []), ...page.items] : page.items
      nextCursor = page.nextCursor ?? null
    } catch (error) {
      if (!serial.isCurrent(token)) return
      problem =
        error instanceof NetworkError
          ? 'The catalogue could not be reached. Check your connection and try again.'
          : error instanceof ApiError
            ? error.message
            : 'The catalogue could not be read.'
      if (!append) places = []
    } finally {
      if (serial.isCurrent(token)) busy = false
    }
  }

  function onInput(event) {
    query = event.currentTarget.value
    clearTimeout(timer)
    timer = setTimeout(() => run(query), DEBOUNCE_MS)
  }

  function onSubmit(event) {
    event.preventDefault()
    clearTimeout(timer)
    void run(query)
  }
</script>

{#if !session.authenticated}
  <section class="hero">
    <span class="tagline">Outdoor activation, without the paperwork</span>
    <h1>Find a place worth <em>activating</em>.</h1>
    <p class="lede">
      Hills, lighthouses and protected areas with the rules that govern them, the awards they
      count towards, and a log that keeps your own history straight.
    </p>
    <div class="row" style="margin-top:22px">
      <Link href="/register" className="go">Create an account</Link>
      <Link href="/login" className="btn-soft btn-line">Sign in</Link>
    </div>
  </section>

  <div class="split">
    <section class="card">
      <div class="card-head"><h2>What you get</h2></div>
      <div class="card-body">
        <div class="note info">
          <span class="ico" aria-hidden="true">1</span>
          <span class="tx">
            <span class="when">A catalogue you can trust</span>
            Every place has a source, a boundary and a reviewer. Nothing is on the map because
            somebody typed it.
          </span>
        </div>
        <div class="note info">
          <span class="ico" aria-hidden="true">2</span>
          <span class="tx">
            <span class="when">Rules, not folklore</span>
            Each programme publishes its rules — how many contacts, which window, which bands —
            and the platform applies them.
          </span>
        </div>
        <div class="note info">
          <span class="ico" aria-hidden="true">3</span>
          <span class="tx">
            <span class="when">Your history, in one place</span>
            Activations, contacts and awards stay with your account, not in a spreadsheet.
          </span>
        </div>
      </div>
    </section>

    <section class="card">
      <div class="card-head"><h2>Getting in</h2></div>
      <div class="card-body">
        <p class="tx" style="margin:0 0 12px">
          Registration is open. You will need an email address you can read, and a callsign if
          you operate under one — listening-only accounts do not need it.
        </p>
        <p class="tiny" style="margin:0">
          Sign-in is separate from the administration console. An account here can never see
          the catalogue's review queue, and an administrator account can never activate a
          place.
        </p>
      </div>
    </section>
  </div>
{:else}
  <section class="hero">
    <span class="tagline">Welcome back, {session.displayName ?? 'operator'}</span>
    <h1>A quiet ridge, <em>somewhere</em> on this list.</h1>
    <p class="lede">
      Every published place in the catalogue, with the ones whose record is still being
      questioned marked as such.
    </p>
  </section>

  <form class="search" onsubmit={onSubmit} role="search">
    <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
      <circle cx="11" cy="11" r="7" /><path d="M16.5 16.5L21 21" />
    </svg>
    <label class="sr-only" for="place-search">Search places</label>
    <input
      id="place-search"
      type="search"
      placeholder="Search a place by name"
      bind:value={query}
      oninput={onInput}
      autocomplete="off"
    />
    <button class="go" type="submit">Search</button>
  </form>

  <p class="tiny" role="status" aria-live="polite" style="margin:-10px 0 16px">
    {#if busy}
      Searching…
    {:else if places === null}
      Reading the catalogue…
    {:else if places.length === 0}
      Nothing in the catalogue matches{query ? ` “${query}”` : ''}.
    {:else}
      {places.length}{nextCursor ? '+' : ''} place{places.length === 1 ? '' : 's'}{query
        ? ` matching “${query}”`
        : ' in the catalogue'}.
    {/if}
  </p>

  {#if problem}
    <p class="problem" role="alert">{problem}</p>
  {/if}

  {#if places && places.length > 0}
    <PlaceList items={places} />

    {#if nextCursor}
      <button
        class="btn-soft btn-line"
        type="button"
        disabled={busy}
        onclick={() => run(query, { append: true })}
      >
        {busy ? 'Loading…' : 'Show more'}
      </button>
    {/if}
  {/if}

  <p class="tiny" style="margin-top:22px">
    The map draws these places on a viewport you can pan —
    <Link href="/map" style="font-weight:620">open the map</Link>.
  </p>
{/if}
