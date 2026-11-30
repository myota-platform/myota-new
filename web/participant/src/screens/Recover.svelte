<script>
  // Recover an account.
  //
  // The screen shows the same confirmation whether or not the address is registered. That is
  // the point of the flow: a recovery form that says "no account with that address" is an
  // account-enumeration oracle, and this platform's addresses are callsigns-adjacent.
  import AuthShell from '../lib/AuthShell.svelte'
  import Link from '../lib/Link.svelte'
  import { NetworkError, requestRecovery } from '../api.js'

  let email = $state('')
  let sent = $state(false)
  let busy = $state(false)
  let problem = $state(null)

  async function submit(event) {
    event.preventDefault()
    busy = true
    problem = null
    try {
      await requestRecovery(email.trim())
      sent = true
    } catch (error) {
      // A NetworkError is a real failure and is reported as one — it says nothing about
      // whether the address is registered.
      problem =
        error instanceof NetworkError
          ? 'The service could not be reached. Check your connection and try again.'
          : 'The request could not be sent. Try again in a moment.'
    } finally {
      busy = false
    }
  }
</script>

<AuthShell title="Recover your account" icon="lock">
  {#if sent}
    <p class="sub">
      If that address has an account, a link is on its way. It works for two hours and can be
      used once.
    </p>
    <div class="auth-note">
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
        <circle cx="12" cy="12" r="9" /><path d="M12 8v5" /><path d="M12 16.5v.5" />
      </svg>
      <span>
        Following the link sets a new password and signs you out everywhere, including any
        device you have lost.
      </span>
    </div>
    <p class="tiny" style="margin:0 0 14px">
      Nothing after a few minutes? Check the spam folder. You can
      <Link href="/recover" style="font-weight:620">ask again</Link> — three times an hour is
      the limit.
    </p>
    <Link href="/login" className="btn-soft btn-line wide" style="text-align:center">
      Back to sign in
    </Link>
  {:else}
    <p class="sub">
      Enter the address on your account. We will send a link that lets you set a new password.
    </p>

    {#if problem}
      <p class="problem" role="alert">{problem}</p>
    {/if}

    <form onsubmit={submit}>
      <div class="field" style="margin-bottom:16px">
        <label for="email">Email address</label>
        <input
          class="inp"
          id="email"
          type="email"
          autocomplete="email"
          required
          bind:value={email}
        />
      </div>
      <button class="go wide" type="submit" disabled={busy}>
        {busy ? 'Sending…' : 'Send the link'}
      </button>
    </form>

    <p class="tiny" style="margin:18px 0 0">
      Remembered it? <Link href="/login" style="font-weight:620">Sign in</Link>.
    </p>
  {/if}
</AuthShell>
