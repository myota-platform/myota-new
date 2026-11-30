<script>
  // The account screen: who you are, where you are signed in, and the two changes that are
  // worth making from here.
  //
  // This is the only participant screen that is complete today, because it is the only one
  // whose data exists: `/v1/me`, the session list and the address-change request all shipped
  // with P1. Everything here is a call to an endpoint that already answers.
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError, listSessions, loadProfile, logout, revokeSession, api } from '../api.js'
  import { navigate } from '../navigation.js'
  import { session } from '../session.svelte.js'

  let sessions = $state(null)
  let problem = $state(null)
  let busy = $state(false)

  let newAddress = $state('')
  let password = $state('')
  let changeSent = $state(false)
  let changeProblem = $state(null)
  let changing = $state(false)

  $effect(() => {
    // Runs once the guard has decided there is a session; `sessions === null` keeps it from
    // refetching on every state change.
    if (session.authenticated && sessions === null) void load()
  })

  async function load() {
    try {
      await loadProfile().catch(() => {})
      const list = await listSessions()
      sessions = list?.items ?? []
    } catch (error) {
      if (error instanceof NetworkError) {
        problem = 'The service could not be reached. Reload to try again.'
      } else if (error instanceof ApiError) {
        problem = error.message
      }
      sessions = []
    }
  }

  async function end() {
    busy = true
    await logout()
    busy = false
    navigate('/', { replace: true })
  }

  async function endElsewhere(id) {
    try {
      await revokeSession(id)
      sessions = (sessions ?? []).filter((entry) => entry.id !== id)
    } catch (error) {
      problem = error instanceof ApiError ? error.message : 'That session could not be ended.'
    }
  }

  function when(value) {
    if (!value) return ''
    const date = new Date(value)
    return Number.isNaN(date.valueOf()) ? '' : date.toLocaleString()
  }

  async function requestChange(event) {
    event.preventDefault()
    changing = true
    changeProblem = null
    try {
      await api('/v1/auth/email/change', {
        method: 'POST',
        body: { newEmail: newAddress.trim(), password },
      })
      changeSent = true
      newAddress = ''
      password = ''
    } catch (error) {
      if (error instanceof NetworkError) {
        changeProblem = 'The service could not be reached. Try again.'
      } else if (error instanceof ApiError) {
        changeProblem = error.message
      } else {
        changeProblem = 'The change could not be requested.'
      }
    } finally {
      changing = false
    }
  }
</script>

<section class="hero">
  <span class="tagline">Signed in as {session.participationType === 'SWL' ? 'listener' : 'operator'}</span>
  <h1>{session.displayName ?? 'Your account'}</h1>
  <p class="lede">
    {session.email ?? ''} — one identity for the catalogue, your activations and your awards.
  </p>
</section>

{#if problem}
  <p class="problem" role="alert">{problem}</p>
{/if}

<div class="split">
  <div class="stack">
    <section class="card">
      <div class="card-head">
        <h2>Where you are signed in</h2>
        <span class="spacer"></span>
        <span class="pill-count">{sessions?.length ?? '–'}</span>
      </div>
      <div class="card-body">
        {#if sessions === null}
          <p class="quiet" role="status">Reading your sessions…</p>
        {:else if sessions.length === 0}
          <p class="tx" style="margin:0">No open sessions. That should be impossible on this screen.</p>
        {:else}
          <div class="rows">
            {#each sessions as entry (entry.id)}
              <div class="row-item">
                <div class="grow">
                  <div>
                    {entry.userAgent || 'Unknown device'}
                    {#if entry.current}<span class="chip hot" style="margin-left:8px">This device</span>{/if}
                  </div>
                  <div class="muted">
                    {entry.remoteAddr || 'unknown address'} · last seen {when(entry.lastSeenAt)}
                  </div>
                </div>
                {#if !entry.current}
                  <button class="btn-soft btn-danger end" type="button" onclick={() => endElsewhere(entry.id)}>
                    End
                  </button>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </div>
    </section>

    <section class="card">
      <div class="card-head"><h2>Change your address</h2></div>
      <div class="card-body">
        {#if changeSent}
          <p class="tx" style="margin:0">
            Confirmation sent. A link went to the new address and a notice, with a cancel link,
            went to {session.email ?? 'the old one'}. Nothing changes until the new address
            confirms.
          </p>
        {:else}
          <p class="tx" style="margin:0 0 14px">
            Moving the account needs the current password, and both addresses are told.
          </p>
          {#if changeProblem}
            <p class="problem" role="alert">{changeProblem}</p>
          {/if}
          <form onsubmit={requestChange}>
            <div class="field" style="margin-bottom:12px">
              <label for="new-address">New address</label>
              <input class="inp" id="new-address" type="email" autocomplete="email" required bind:value={newAddress} />
            </div>
            <div class="field" style="margin-bottom:14px">
              <label for="current-password">Current password</label>
              <input class="inp" id="current-password" type="password" autocomplete="current-password" required bind:value={password} />
            </div>
            <button class="btn-soft btn-line" type="submit" disabled={changing}>
              {changing ? 'Sending…' : 'Send the confirmation'}
            </button>
          </form>
        {/if}
      </div>
    </section>
  </div>

  <div class="stack">
    <section class="card">
      <div class="card-head"><h2>Your details</h2></div>
      <div class="card-body">
        <div class="rows facts">
          <div class="row-item">
            <span class="grow muted">Name</span>
            <span>{session.displayName ?? '—'}</span>
          </div>
          <div class="row-item">
            <span class="grow muted">Address</span>
            <span>{session.email ?? '—'}</span>
          </div>
          <div class="row-item">
            <span class="grow muted">Takes part as</span>
            <span>{session.participationType === 'SWL' ? 'Listener' : 'Operator'}</span>
          </div>
        </div>
        <p class="tiny" style="margin:14px 0 0">
          A callsign is added when the catalogue arrives — it belongs to the places you work,
          not to the account itself.
        </p>
      </div>
    </section>

    <section class="card">
      <div class="card-head"><h2>Leave</h2></div>
      <div class="card-body">
        <p class="tx" style="margin:0 0 12px">
          Signing out ends this session only. If you think somebody else is signed in, sign out
          and end their session above first.
        </p>
        <button class="btn-soft btn-danger" type="button" onclick={end} disabled={busy}>
          {busy ? 'Signing out…' : 'Sign out'}
        </button>
      </div>
    </section>

    <p class="tiny">
      <Link href="/" style="font-weight:620">Back to Discover</Link>
    </p>
  </div>
</div>
