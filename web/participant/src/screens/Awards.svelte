<script>
  // Awards (mockup `participant-04`).
  //
  // Every active award, with this account's progress toward it. The server evaluates; the
  // screen draws. A requirement the log has not met says what is missing rather than only that
  // the award is unavailable — "6 of 10 places" is actionable, "not satisfied" is not.
  //
  // ## Why the progress calls are one per award
  //
  // `GET /v1/awards` lists definitions and `GET /v1/awards/{id}/progress` reads the stored
  // evaluation; there is no endpoint that returns both for a set. The list is bounded — a
  // programme has a handful of awards — so a request each is honest, and the alternative (a
  // projection the client assembles) is a second place for the rule vocabulary to live.
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError } from '../api.js'
  import { certificateUrl, list, mine, progress, request, requirements, earned, share } from '../awards.js'
  import { session } from '../session.svelte.js'

  let awards = $state(null)
  let certificates = $state([])
  let problems = $state({})
  let problem = $state(null)
  let notice = $state(null)
  let busy = $state(null)

  $effect(() => {
    if (session.authenticated && awards === null) void load()
  })

  async function load() {
    try {
      const [definitions, held] = await Promise.all([list(), mine().catch(() => ({ items: [] }))])
      const items = definitions?.items ?? []
      certificates = held?.items ?? []

      // One progress read per award, in parallel: each is a stored row, not an evaluation.
      const withProgress = await Promise.all(
        items.map(async (award) => {
          try {
            return { ...award, progress: await progress(award.id) }
          } catch (error) {
            return { ...award, progress: null, failure: describe(error) }
          }
        }),
      )
      awards = withProgress
    } catch (error) {
      problem = describe(error, 'The awards could not be read.')
      awards = []
    }
  }

  function describe(error, fallback = 'This could not be read.') {
    if (error instanceof NetworkError) return 'The service could not be reached.'
    if (error instanceof ApiError) return error.message
    return fallback
  }

  async function claim(award) {
    busy = award.id
    problem = null
    notice = null
    problems = { ...problems, [award.id]: null }
    try {
      const issuance = await request(award.id)
      certificates = [{ ...issuance, awardName: award.name, awardCode: award.code }, ...certificates]
      notice = `${award.name} is yours. The certificate is below.`
      void load()
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) {
        // `#award-not-satisfied` carries the progress; a plain conflict means it is already
        // held. The two are different sentences to a person.
        if ((error.type ?? '').endsWith('#award-not-satisfied')) {
          problems = { ...problems, [award.id]: 'Not yet — the log does not meet every condition.' }
        } else {
          problems = { ...problems, [award.id]: 'You already hold this award.' }
        }
      } else {
        problems = { ...problems, [award.id]: describe(error, 'The award could not be requested.') }
      }
    } finally {
      busy = null
    }
  }

  async function download(issuance) {
    try {
      const { url } = await certificateUrl(issuance.id)
      window.open(url, '_blank', 'noopener')
    } catch (error) {
      problem = describe(error, 'The certificate link could not be made.')
    }
  }

  function issuedFor(award) {
    return certificates.find((entry) => entry.awardId === award.id)
  }
</script>

<section class="hero">
  <span class="tagline">What the log adds up to</span>
  <h1>Awards</h1>
  <p class="lede">
    Progress is computed from closed activations and the contacts in them. An award is yours
    the moment the log meets every condition — there is nobody to approve arithmetic.
  </p>
</section>

{#if problem}
  <p class="problem" role="alert">{problem}</p>
{/if}
{#if notice}
  <p class="tiny" role="status">{notice}</p>
{/if}

{#if awards === null}
  <p class="quiet" role="status">Reading the awards…</p>
{:else if awards.length === 0}
  <section class="card">
    <div class="card-body">
      <p class="tx" style="margin:0">
        No award is active yet. Awards are defined by an administrator against a programme's
        rules; when one is published it appears here with the conditions it asks for.
      </p>
      <p class="tiny" style="margin:12px 0 0">
        <Link href="/" style="font-weight:620">Find a place</Link> and close an activation — the
        log is what every award is measured from.
      </p>
    </div>
  </section>
{:else}
  <div class="awards">
    {#each awards as award (award.id)}
      {@const held = issuedFor(award)}
      {@const conditions = requirements(award.progress)}
      <section class="card">
        <div class="card-head">
          <span class="medal" aria-hidden="true">
            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
              <circle cx="12" cy="9" r="5" />
              <path d="M9 13.5L7.5 21l4.5-2.6L16.5 21 15 13.5" />
            </svg>
          </span>
          <h2>{award.name}</h2>
          <span class="spacer"></span>
          {#if held}
            <span class="chip-status s-ok"><i></i>Earned</span>
          {:else if earned(award.progress)}
            <span class="chip-status s-run"><i></i>Ready</span>
          {:else}
            <span class="chip-status s-wait"><i></i>In progress</span>
          {/if}
        </div>
        <div class="card-body">
          <p class="tiny" style="margin:0 0 14px">
            {award.code} · version {award.version}
          </p>

          {#if conditions.length > 0}
            {#each conditions as condition (condition.rule)}
              <div class="m">
                <div class="m-row">
                  <span class={condition.met ? '' : 'muted'}>{condition.label}</span>
                  <span>{condition.have} / {condition.need}</span>
                </div>
                <div class="track">
                  <i style="width:{share(condition)}%"></i>
                </div>
              </div>
            {/each}
          {:else}
            <p class="tx" style="margin:0">
              Progress has not been evaluated yet. Closing an activation asks for one.
            </p>
          {/if}

          {#if problems[award.id]}
            <p class="problem" role="alert" style="margin-top:14px">{problems[award.id]}</p>
          {/if}

          <div class="row" style="margin-top:16px">
            {#if held}
              <button class="btn-soft btn-line" type="button" onclick={() => download(held)}>
                Download the certificate
              </button>
            {:else if earned(award.progress)}
              <button class="go" type="button" disabled={busy === award.id} onclick={() => claim(award)}>
                {busy === award.id ? 'Issuing…' : 'Claim it'}
              </button>
            {:else}
              <button class="btn-soft btn-line" type="button" disabled>
                Close an activation to make progress
              </button>
            {/if}
          </div>
        </div>
      </section>
    {/each}
  </div>
{/if}

{#if certificates.length > 0}
  <section class="card" style="margin-top:18px">
    <div class="card-head">
      <h2>Your certificates</h2>
      <span class="spacer"></span>
      <span class="pill-count">{certificates.length}</span>
    </div>
    <div class="card-body">
      <div class="rows">
        {#each certificates as issuance (issuance.id)}
          <div class="row-item">
            <div class="grow">
              <div>{issuance.awardName ?? issuance.awardCode ?? 'Award'}</div>
              <div class="muted">
                issued {new Date(issuance.issuedAt).toLocaleDateString()}
              </div>
            </div>
            <button class="btn-soft btn-line end" type="button" onclick={() => download(issuance)}>
              Download
            </button>
          </div>
        {/each}
      </div>
      <p class="tiny" style="margin:14px 0 0">
        Each download is a link that works for ten minutes. The certificate itself is in the
        platform's records store, not in a database.
      </p>
    </div>
  </section>
{/if}

<p class="tiny" style="margin-top:22px">
  <Link href="/activate" style="font-weight:620">Your activations</Link> ·
  <Link href="/" style="font-weight:620">Find a place</Link>
</p>
