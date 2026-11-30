<script>
  // Activate a place (mockup `participant-03`).
  //
  // One screen for the whole lifecycle, because an operator in a field has one hand free: if
  // there is an open activation it is shown — timer, counters, the log, the form — and if
  // there is not, the screen is the way to start one.
  //
  // Starting requires a **verified** callsign. The list comes from `GET /v1/me/callsigns`, and
  // an unverified one is not offered. The service refuses it anyway (403); the screen says so
  // before the request rather than after it.
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError, listCallsigns } from '../api.js'
  import {
    BANDS,
    MODES,
    byBand,
    close,
    elapsed,
    list as listActivations,
    logQso,
    newClientQsoId,
    read,
    start,
    uniqueCallsigns,
    validWorkedCallsign,
  } from '../activations.js'

  let { route } = $props()

  // ── state ──────────────────────────────────────────────────────────────────

  let callsigns = $state(null)
  let activation = $state(null)
  let qsos = $state([])
  let loading = $state(true)
  let problem = $state(null)
  let notice = $state(null)
  let now = $state(Date.now())

  // The start form.
  let selectedCallsign = $state('')
  let starting = $state(false)

  // The logging form.
  let worked = $state('')
  let band = $state('20M')
  let mode = $state('SSB')
  let rstSent = $state('59')
  let rstReceived = $state('59')
  let logging = $state(false)
  let pendingClientId = $state(null)
  let formError = $state(null)

  const timer = $derived(activation ? elapsed(activation.startedAt, now) : '00:00:00')
  const bands = $derived(byBand(qsos))
  const unique = $derived(uniqueCallsigns(qsos))
  // Summed from the rows, not read from the activation: every row carries the points the
  // service scored, so the total is exact and does not need a second request after each
  // contact. `activation.points` is the service's own figure and is right whenever it is read
  // back — it was the screen showing a stale one that was wrong.
  const points = $derived(qsos.reduce((sum, qso) => sum + (qso.points ?? 0), 0))
  const verifiedCallsigns = $derived((callsigns ?? []).filter((entry) => entry.status === 'VERIFIED'))

  // One tick a second, only while an activation is open. The elapsed figure itself is computed
  // from `startedAt`, so a throttled timer delays a repaint and never skews a timestamp.
  $effect(() => {
    if (!activation || activation.status !== 'active') return
    const handle = setInterval(() => (now = Date.now()), 1000)
    return () => clearInterval(handle)
  })

  $effect(() => {
    void boot()
  })

  async function boot() {
    loading = true
    problem = null
    try {
      const [mine, open] = await Promise.all([
        listCallsigns().catch(() => ({ items: [] })),
        listActivations({ status: 'active' }).catch(() => ({ items: [] })),
      ])
      callsigns = mine?.items ?? []
      const running = (open?.items ?? [])[0]
      if (running) {
        // The list carries the summary; the log comes from the detail read.
        const detail = await read(running.id)
        activation = detail.activation
        qsos = detail.qsos ?? []
      }
      const first = (callsigns ?? []).find((entry) => entry.status === 'VERIFIED')
      if (first) selectedCallsign = first.value
    } catch (error) {
      problem = describe(error, 'The activation could not be read.')
    } finally {
      loading = false
    }
  }

  function describe(error, fallback) {
    if (error instanceof NetworkError) {
      return 'The service could not be reached. Check your connection.'
    }
    if (error instanceof ApiError) return error.message
    return fallback
  }

  // ── start ──────────────────────────────────────────────────────────────────

  async function begin(event) {
    event.preventDefault()
    const entityId = route.params.get('entity')
    const programmeId = route.params.get('programme')
    if (!entityId || !programmeId) {
      problem =
        'Open a place from the catalogue and use “Activate here” — the activation needs to know which place.'
      return
    }
    starting = true
    problem = null
    try {
      activation = await start({ callsign: selectedCallsign, entityId, programmeId })
      qsos = []
    } catch (error) {
      problem = describe(error, 'The activation could not be started.')
    } finally {
      starting = false
    }
  }

  // ── log a contact ──────────────────────────────────────────────────────────

  async function submitQso(event) {
    event.preventDefault()
    formError = null
    if (!validWorkedCallsign(worked)) {
      formError = 'A callsign is 3 to 20 letters, digits or slashes.'
      return
    }

    // The id belongs to this submit. A retry re-sends the same one, so the service answers
    // with the row it already wrote instead of creating a second contact.
    pendingClientId ??= newClientQsoId()
    logging = true
    try {
      const qso = await logQso(activation.id, {
        clientQsoId: pendingClientId,
        workedCallsign: worked.trim().toUpperCase(),
        band,
        mode,
        rstSent,
        rstReceived,
        workedAt: new Date().toISOString(),
      })
      // The service answers the row it holds — this one, or the one an earlier attempt
      // wrote. Either way the log holds one entry for this contact.
      if (!qsos.some((entry) => entry.id === qso.id)) qsos = [qso, ...qsos]
      notice = `${qso.workedCallsign} on ${qso.band} logged.`
      worked = ''
      pendingClientId = null
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) {
        formError = 'That activation has already been closed.'
      } else {
        formError = describe(error, 'The contact could not be logged.')
      }
      // The client id is kept: the next press is a retry, not a new contact.
    } finally {
      logging = false
    }
  }

  // ── close ──────────────────────────────────────────────────────────────────

  async function finish() {
    problem = null
    try {
      activation = await close(activation.id)
      notice = 'Activation closed. It is in your record now.'
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) {
        problem = 'That activation was already closed — the log is final.'
      } else {
        problem = describe(error, 'The activation could not be closed.')
      }
    }
  }
</script>

{#if loading}
  <p class="quiet" role="status">Reading your activation…</p>
{:else if activation}
  <section class="hero" style="padding:28px 34px">
    <div class="row" style="align-items:flex-start">
      <div>
        <div class="row" style="margin-bottom:8px">
          {#if activation.status === 'active'}
            <span class="live"><i></i>Live</span>
          {:else}
            <span class="chip">Closed</span>
          {/if}
          <span class="tiny">{activation.callsign} · {activation.entityName}</span>
        </div>
        <h1 style="font-size:clamp(1.6rem, 3vw, 2.2rem)">
          {activation.status === 'active' ? 'On the air' : 'Activation closed'}
        </h1>
      </div>
      <span class="grow"></span>
      <div style="text-align:right">
        <div class="timer">{timer}</div>
        <div class="tiny">elapsed</div>
      </div>
      {#if activation.status === 'active'}
        <button class="btn-soft btn-danger" type="button" onclick={finish}>Stop activation</button>
      {/if}
    </div>
  </section>

  {#if problem}
    <p class="problem" role="alert">{problem}</p>
  {/if}
  {#if notice}
    <p class="tiny" role="status">{notice}</p>
  {/if}

  <section class="kpis" style="margin-bottom:20px">
    <div class="card kpi tint-good">
      <div class="k">QSOs</div>
      <div class="v">{qsos.length}</div>
    </div>
    <div class="card kpi">
      <div class="k">Unique callsigns</div>
      <div class="v">{unique}</div>
    </div>
    <div class="card kpi">
      <div class="k">Bands</div>
      <div class="v">{bands.length}</div>
    </div>
    <div class="card kpi">
      <div class="k">Points</div>
      <div class="v">{points}</div>
    </div>
  </section>

  <div class="split split--wide">
    <div class="stack">
      {#if activation.status === 'active'}
        <section class="card">
          <div class="card-head">
            <h2>Log a QSO</h2>
            <span class="spacer"></span>
            <span class="tiny">Enter submits</span>
          </div>
          <div class="card-body">
            {#if formError}
              <p class="problem" role="alert">{formError}</p>
            {/if}
            <form class="qso-grid" onsubmit={submitQso}>
              <div class="field wide">
                <label for="worked">Worked callsign</label>
                <input
                  class="inp call"
                  id="worked"
                  autocomplete="off"
                  autocapitalize="characters"
                  bind:value={worked}
                  aria-invalid={worked.length > 0 && !validWorkedCallsign(worked)
                    ? 'true'
                    : undefined}
                />
              </div>
              <div class="field">
                <label for="band">Band</label>
                <select class="sel" id="band" bind:value={band}>
                  {#each BANDS as value (value)}<option>{value}</option>{/each}
                </select>
              </div>
              <div class="field">
                <label for="mode">Mode</label>
                <select class="sel" id="mode" bind:value={mode}>
                  {#each MODES as value (value)}<option>{value}</option>{/each}
                </select>
              </div>
              <div class="field">
                <label for="rst-sent">RST sent</label>
                <input class="inp" id="rst-sent" maxlength="8" bind:value={rstSent} />
              </div>
              <div class="field">
                <label for="rst-received">RST received</label>
                <input class="inp" id="rst-received" maxlength="8" bind:value={rstReceived} />
              </div>
              <div class="wide">
                <button class="go wide" type="submit" disabled={logging}>
                  {logging ? 'Logging…' : 'Log contact'}
                </button>
              </div>
            </form>
          </div>
        </section>
      {/if}

      <section class="card">
        <div class="card-head">
          <h2>Recent contacts</h2>
          <span class="spacer"></span>
          <span class="pill-count">{qsos.length}</span>
        </div>
        <div class="card-body">
          {#if qsos.length === 0}
            <p class="tx" style="margin:0">
              Nothing logged yet. The first contact you log appears here, newest first.
            </p>
          {:else}
            <div class="scrollx">
              <table class="tight">
                <thead>
                  <tr>
                    <th scope="col">Callsign</th>
                    <th scope="col">Band</th>
                    <th scope="col">Mode</th>
                    <th scope="col" class="hide-sm">RST</th>
                    <th scope="col">Points</th>
                    <th scope="col" class="hide-sm">Time</th>
                  </tr>
                </thead>
                <tbody>
                  {#each qsos as qso (qso.id)}
                    <tr>
                      <td><strong>{qso.workedCallsign}</strong></td>
                      <td>{qso.band}</td>
                      <td>{qso.mode}</td>
                      <td class="hide-sm">{qso.rstSent ?? '—'}/{qso.rstReceived ?? '—'}</td>
                      <td class="num">{qso.points}</td>
                      <td class="hide-sm num">
                        {new Date(qso.workedAt).toLocaleTimeString([], {
                          hour: '2-digit',
                          minute: '2-digit',
                        })}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        </div>
      </section>
    </div>

    <div class="stack">
      <section class="card">
        <div class="card-head"><h2>Bands</h2></div>
        <div class="card-body">
          {#if bands.length === 0}
            <p class="tx" style="margin:0">No contacts yet.</p>
          {:else}
            {#each bands as entry (entry.band)}
              <div class="m">
                <div class="m-row">
                  <span>{entry.band}</span>
                  <span>{entry.count}</span>
                </div>
                <div class="track">
                  <i style="width:{(entry.count / bands[0].count) * 100}%"></i>
                </div>
              </div>
            {/each}
          {/if}
        </div>
      </section>

      <section class="card">
        <div class="card-head"><h2>The place</h2></div>
        <div class="card-body">
          <dl class="dl">
            <dt>Name</dt><dd>{activation.entityName}</dd>
            <dt>Activation</dt><dd class="mono tiny">{activation.id}</dd>
            <dt>Started</dt><dd>{new Date(activation.startedAt).toLocaleString()}</dd>
            {#if activation.endedAt}
              <dt>Ended</dt><dd>{new Date(activation.endedAt).toLocaleString()}</dd>
            {/if}
          </dl>
          <p class="tiny" style="margin:12px 0 0">
            The name and elevation were captured when this started, so a later rename in the
            catalogue will not rewrite this log.
          </p>
          <p class="tiny" style="margin:12px 0 0">
            <Link href={`/place/${activation.entityId}`} style="font-weight:620">
              Open the place
            </Link>
          </p>
        </div>
      </section>
    </div>
  </div>
{:else}
  <section class="hero">
    <span class="tagline">Nothing running</span>
    <h1>Start an activation.</h1>
    <p class="lede">
      Pick the place from the catalogue first — the activation captures its name and elevation
      as they are today, and an activation that did not know where it was would be a contact
      list with no hill on it.
    </p>
    <div class="row" style="margin-top:20px">
      <Link href="/" className="go">Find a place</Link>
      <Link href="/map" className="btn-soft btn-line">Open the map</Link>
    </div>
  </section>

  {#if problem}
    <p class="problem" role="alert">{problem}</p>
  {/if}

  {#if route.params.get('entity')}
    <section class="card">
      <div class="card-head"><h2>Start here</h2></div>
      <div class="card-body">
        {#if verifiedCallsigns.length === 0}
          <p class="tx" style="margin:0 0 12px">
            No verified callsign on this account, so an activation cannot be attributed to you
            yet. A callsign is verified when the reviewer has checked the evidence supplied
            with it.
          </p>
          <p class="tiny" style="margin:0">
            Added one already? <Link href="/account" style="font-weight:620">Your account</Link>
            lists the claims and their state.
          </p>
        {:else}
          <form onsubmit={begin}>
            <div class="field" style="margin-bottom:14px">
              <label for="start-callsign">Operating as</label>
              <select class="sel" id="start-callsign" bind:value={selectedCallsign}>
                {#each verifiedCallsigns as entry (entry.id)}
                  <option value={entry.value}>{entry.value}</option>
                {/each}
              </select>
            </div>
            <button class="go" type="submit" disabled={starting}>
              {starting ? 'Starting…' : 'Start the activation'}
            </button>
          </form>
        {/if}
      </div>
    </section>
  {/if}
{/if}
