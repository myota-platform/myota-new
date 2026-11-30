<script>
  // Sign in.
  //
  // Three outcomes, and the screen distinguishes them because a person needs to act
  // differently on each: a session (go where they were going), a wrong password (try
  // again), and "your address is not confirmed" — which the API answers with a `403` and
  // `#email-unverified` rather than a `401`, precisely so this screen can offer a resend
  // instead of leaving someone to guess why their password "stopped working".
  import AuthShell from '../lib/AuthShell.svelte'
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError, loadProfile, login, resendVerification } from '../api.js'
  import { navigate } from '../navigation.js'
  import { safeNext } from '../router.js'

  let { route } = $props()

  const next = $derived(safeNext(route.params.get('next')))

  let email = $state('')
  let password = $state('')
  let busy = $state(false)
  let problem = $state(null)
  let unverified = $state(false)
  let resent = $state(false)

  async function submit(event) {
    event.preventDefault()
    busy = true
    problem = null
    unverified = false
    try {
      await login(email.trim(), password)
      // The profile is what the header greets with; a failure here does not undo the
      // sign-in, so it must not turn a successful login into an error screen.
      await loadProfile().catch(() => {})
      navigate(next)
    } catch (error) {
      if (error instanceof ApiError && error.emailUnverified) {
        unverified = true
      } else if (error instanceof NetworkError) {
        problem = 'The service could not be reached. Check your connection and try again.'
      } else if (error instanceof ApiError) {
        problem = error.message
      } else {
        problem = 'Sign-in could not be completed.'
      }
    } finally {
      busy = false
    }
  }

  async function resend() {
    resent = false
    try {
      await resendVerification(email.trim())
    } finally {
      // The endpoint answers the same way whether or not the address exists, so the screen
      // says the same thing either way.
      resent = true
    }
  }
</script>

<AuthShell title="Sign in" icon="lock">
  <p class="sub">Welcome back. Use the address you registered with.</p>

  {#if problem}
    <p class="problem" role="alert">{problem}</p>
  {/if}

  {#if unverified}
    <div class="auth-note" role="status">
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
        <circle cx="12" cy="12" r="9" /><path d="M12 8v5" /><path d="M12 16.5v.5" />
      </svg>
      <span>
        That address has not been confirmed yet. The email has a link; we can send another.
      </span>
    </div>
    {#if resent}
      <p class="tiny" role="status" style="margin:0 0 12px">
        A new link is on its way. It replaces any earlier one.
      </p>
    {:else}
      <button class="btn-soft btn-line wide" type="button" onclick={resend} style="margin-bottom:12px">
        Resend the confirmation link
      </button>
    {/if}
  {/if}

  <form onsubmit={submit}>
    <div class="field" style="margin-bottom:14px">
      <label for="email">Email address</label>
      <input
        class="inp"
        id="email"
        name="email"
        type="email"
        autocomplete="username"
        required
        bind:value={email}
      />
    </div>

    <div class="field" style="margin-bottom:8px">
      <label for="password">Password</label>
      <input
        class="inp"
        id="password"
        name="password"
        type="password"
        autocomplete="current-password"
        required
        bind:value={password}
      />
    </div>

    <p class="tiny" style="margin:0 0 18px">
      <Link href="/recover" style="font-weight:620">Forgotten your password?</Link>
    </p>

    <button class="go wide" type="submit" disabled={busy}>
      {busy ? 'Signing in…' : 'Sign in'}
    </button>
  </form>

  <p class="tiny" style="margin:18px 0 0">
    No account yet? <Link href="/register" style="font-weight:620">Create one</Link> — it takes
    a minute and an email you can read.
  </p>
</AuthShell>
