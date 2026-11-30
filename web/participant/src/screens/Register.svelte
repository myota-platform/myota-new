<script>
  // Registration.
  //
  // The form checks what it can check honestly — a long-enough password, a matching
  // confirmation, a well-formed callsign — and lets the server refuse everything else. It
  // never decides the outcome: the API answers `202` whether or not the address is already
  // registered, and the screen says "check your email" either way, because a registration
  // form that says "that address already exists" is a way to enumerate accounts.
  import AuthShell from '../lib/AuthShell.svelte'
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError, register } from '../api.js'
  import { navigate } from '../navigation.js'
  import { MIN_LENGTH, matches, requirements, strength } from '../password.js'

  let email = $state('')
  let displayName = $state('')
  let callsign = $state('')
  let participationType = $state('OPERATOR')
  let password = $state('')
  let confirmation = $state('')
  let busy = $state(false)
  let problem = $state(null)
  let tried = $state(false)

  const rules = $derived(requirements(password))
  const bars = $derived(strength(password))

  const callsignProblem = $derived.by(() => {
    const value = callsign.trim().toUpperCase()
    if (!value) return null
    if (value.length < 3 || value.length > 10) return 'A callsign is 3 to 10 characters.'
    if (!/^[A-Z0-9/]+$/.test(value)) return 'A callsign is letters, digits or slashes.'
    return null
  })

  const ready = $derived(
    email.trim().length > 0 &&
      displayName.trim().length >= 2 &&
      [...password].length >= MIN_LENGTH &&
      callsignProblem === null &&
      matches(password, confirmation),
  )

  async function submit(event) {
    event.preventDefault()
    tried = true
    if (!ready) return
    busy = true
    problem = null
    try {
      await register({
        email: email.trim(),
        displayName: displayName.trim(),
        password,
        participationType,
        callsign: callsign.trim().toUpperCase() || null,
      })
      navigate(`/check-email?address=${encodeURIComponent(email.trim())}`)
    } catch (error) {
      if (error instanceof NetworkError) {
        problem = 'The service could not be reached. Check your connection and try again.'
      } else if (error instanceof ApiError) {
        problem = error.message
      } else {
        problem = 'The account could not be created.'
      }
    } finally {
      busy = false
    }
  }
</script>

<AuthShell title="Create your account" icon="check" steps={1}>
  <p class="sub">
    One account for discovering places, logging activations and earning awards. You can add a
    callsign now or later.
  </p>

  {#if problem}
    <p class="problem" role="alert">{problem}</p>
  {/if}

  <form onsubmit={submit}>
    <div class="field" style="margin-bottom:14px">
      <label for="email">Email address</label>
      <input
        class="inp"
        id="email"
        type="email"
        autocomplete="email"
        required
        bind:value={email}
        aria-describedby="email-hint"
      />
      <span class="tiny" id="email-hint">
        We send one confirmation link. Nothing else is mailed unless you ask for it.
      </span>
    </div>

    <div class="field" style="margin-bottom:14px">
      <label for="name">Display name</label>
      <input class="inp" id="name" autocomplete="nickname" required bind:value={displayName} />
    </div>

    <div class="field" style="margin-bottom:14px">
      <label for="callsign">Callsign <span class="tiny">(optional)</span></label>
      <input
        class="inp call"
        id="callsign"
        autocomplete="off"
        autocapitalize="characters"
        bind:value={callsign}
        aria-invalid={callsignProblem ? 'true' : undefined}
        aria-describedby={callsignProblem ? 'callsign-problem' : undefined}
      />
      {#if callsignProblem}
        <span class="tiny" id="callsign-problem" style="color:var(--clay)">{callsignProblem}</span>
      {/if}
    </div>

    <fieldset class="field" style="border:0;margin:0 0 14px;padding:0">
      <legend class="tiny" style="margin-bottom:6px">How do you take part?</legend>
      <div class="row" style="gap:18px">
        <label class="row" style="gap:7px">
          <input type="radio" name="participation" value="OPERATOR" bind:group={participationType} />
          I operate
        </label>
        <label class="row" style="gap:7px">
          <input type="radio" name="participation" value="SWL" bind:group={participationType} />
          I listen only
        </label>
      </div>
    </fieldset>

    <div class="field" style="margin-bottom:14px">
      <label for="password">Password</label>
      <input
        class="inp"
        id="password"
        type="password"
        autocomplete="new-password"
        required
        bind:value={password}
        aria-describedby="password-rules"
      />
      <div class="strength" aria-hidden="true">
        {#each [1, 2, 3, 4] as bar (bar)}
          <i class={bar <= bars ? 'good' : ''}></i>
        {/each}
      </div>
      <ul class="reqs" id="password-rules">
        {#each rules as rule (rule.id)}
          <li class={rule.checked && rule.met ? 'met' : ''}>
            {#if rule.checked && rule.met}
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.4" aria-hidden="true">
                <path d="M5 13l4 4L19 7" />
              </svg>
              <span class="sr-only">Met: </span>{rule.label}
            {:else}
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3.4" aria-hidden="true">
                <circle cx="12" cy="12" r="4" />
              </svg>
              {rule.label}{#if !rule.checked} <span class="tiny">— the server checks this one</span>{/if}
            {/if}
          </li>
        {/each}
      </ul>
    </div>

    <div class="field" style="margin-bottom:16px">
      <label for="confirmation">Confirm password</label>
      <input
        class="inp"
        id="confirmation"
        type="password"
        autocomplete="new-password"
        required
        bind:value={confirmation}
      />
      {#if tried && confirmation.length > 0 && !matches(password, confirmation)}
        <span class="tiny" style="color:var(--clay)">The two passwords do not match.</span>
      {/if}
    </div>

    <button class="go wide" type="submit" disabled={busy}>
      {busy ? 'Creating your account…' : 'Create account'}
    </button>
  </form>

  <p class="tiny" style="margin:18px 0 0">
    Already registered? <Link href="/login" style="font-weight:620">Sign in</Link>.
  </p>
</AuthShell>
