<script>
  // Discover.
  //
  // Signed out, this is the front door: what the platform is, and the two things a visitor
  // can do about it today. Signed in, it is the catalogue screen — whose data arrives with
  // P3 and P4, so the search is present but honest about being empty rather than filled with
  // invented places.
  import Link from '../lib/Link.svelte'
  import { session } from '../session.svelte.js'
</script>

{#if session.authenticated}
  <section class="hero">
    <span class="tagline">Welcome back, {session.displayName ?? 'operator'}</span>
    <h1>Find a place worth <em>activating</em>.</h1>
    <p class="lede">
      Your account is live, and so is the catalogue API. The screens that draw it arrive with
      P4; what is here today is real, and what is not says so.
    </p>
  </section>

  <div class="search">
    <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
      <circle cx="11" cy="11" r="7" /><path d="M16.5 16.5L21 21" />
    </svg>
    <label class="sr-only" for="place-search">Search places</label>
    <input id="place-search" type="search" placeholder="Search a place, a reference or a callsign" disabled />
    <button class="go" type="button" disabled>Search</button>
  </div>

  <div class="card">
    <div class="card-head">
      <h2>Places</h2>
    </div>
    <div class="card-body">
      <p class="tx" style="margin:0">
        The catalogue is live on the API — places, their geometry and the programmes they
        belong to — and this screen lists it with <strong>P4</strong>. Until then the search
        above is deliberately disabled rather than answering from invented data.
      </p>
      <p class="tiny" style="margin:12px 0 0">
        You are signed in as {session.email ?? 'a participant'}. Your
        <Link href="/account">account</Link> is live today.
      </p>
    </div>
  </div>
{:else}
  <section class="hero">
    <span class="tagline">Outdoor activation, without the paperwork</span>
    <h1>Find a place worth <em>activating</em>.</h1>
    <p class="lede">
      Hills, lighthouses and protected areas with the rules that govern them, the awards
      they count towards, and a log that keeps your own history straight.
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
            Each programme publishes its rules — how many contacts, which window, which
            bands — and the platform applies them.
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
{/if}
