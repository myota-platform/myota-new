<script>
  // Set a new password, from the link in a recovery email (mockup participant-06).
  //
  // The token comes from the query string and is spent when the form is submitted, never
  // when the page loads: a link scanner that prefetches the URL would otherwise burn the
  // token before the person clicked it.
  import AuthShell from '../lib/AuthShell.svelte'
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError, resetPassword } from '../api.js'
  import { MIN_LENGTH, matches, requirements, strength } from '../password.js'

  let { route } = $props()

  const token = $derived(route.params.get('token') ?? '')
  let password = $state('')
  let confirmation = $state('')
  let busy = $state(false)
  let problem = $state(null)
  let changed = $state(false)
  let tried = $state(false)

  const rules = $derived(requirements(password))
  const bars = $derived(strength(password))
  const ready = $derived([...password].length >= MIN_LENGTH && matches(password, confirmation))

  async function submit(event) {
    event.preventDefault()
    tried = true
    if (!ready) return
    busy = true
    problem = null
    try {
      await resetPassword(token, password)
      changed = true
    } catch (error) {
      if (error instanceof NetworkError) {
        problem = 'The service could not be reached. Check your connection and try again.'
      } else if (error instanceof ApiError) {
        problem = error.message
      } else {
        problem = 'The password could not be changed.'
      }
    } finally {
      busy = false
    }
  }
</script>

{#if changed}
  <AuthShell title="Password changed" icon="check">
    <p class="sub">
      That is the new password. Every device that was signed in has been signed out — including
      the one that asked for the reset.
    </p>
    <Link href="/login" className="go wide" style="text-align:center">Sign in</Link>
    <p class="tiny" style="margin:18px 0 0">
      If this was not you, recover the account again immediately — and change the password on
      the mailbox itself.
    </p>
  </AuthShell>
{:else if !token}
  <AuthShell title="This link is incomplete" icon="warn">
    <p class="sub">
      The address it came from is missing the part that identifies the request. Open the link
      in the email again, or ask for a new one.
    </p>
    <Link href="/recover" className="go wide" style="text-align:center">Send a new link</Link>
  </AuthShell>
{:else}
  <AuthShell title="Set a new password" icon="lock">
    <p class="sub">
      Choose something you have not used here before. The link you followed expires two hours
      after it was sent.
    </p>

    {#if problem}
      <p class="problem" role="alert">{problem}</p>
    {/if}

    <form onsubmit={submit}>
      <div class="field" style="margin-bottom:16px">
        <label for="password">New password</label>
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
        <label for="confirmation">Confirm</label>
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

      <div class="auth-note">
        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
          <circle cx="12" cy="12" r="9" /><path d="M12 8v5" /><path d="M12 16.5v.5" />
        </svg>
        <span>
          Saving a new password signs you out everywhere, including this device. You will sign
          in again with the new password.
        </span>
      </div>

      <button class="go wide" type="submit" disabled={busy}>
        {busy ? 'Saving…' : 'Save password'}
      </button>
    </form>

    <p class="tiny" style="margin:18px 0 0">
      If you did not request this, <Link href="/login" style="font-weight:620">close this page</Link>
      — nothing has changed yet, and the link will expire on its own.
    </p>
  </AuthShell>
{/if}
