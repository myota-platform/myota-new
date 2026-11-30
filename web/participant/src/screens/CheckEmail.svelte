<script>
  // "Check your email" — step 2 of registration, and the page a resent link comes from.
  //
  // The address is shown back because the most common failure at this step is a typo, and a
  // person who can see the address they typed can spot it. It is also the only place a
  // mistyped address can be noticed at all: the API will not tell the app that the address
  // already had an account.
  import AuthShell from '../lib/AuthShell.svelte'
  import Link from '../lib/Link.svelte'
  import { resendVerification } from '../api.js'

  let { route } = $props()

  const address = $derived(route.params.get('address') ?? '')
  let outcome = $state(null)
  let busy = $state(false)

  async function resend() {
    busy = true
    try {
      await resendVerification(address)
      outcome = 'sent'
    } catch {
      // Even this is not reported as a failure: the endpoint answers the same way whether or
      // not the address exists, and a screen that says "that failed" for an address that is
      // not registered would undo that.
      outcome = 'sent'
    } finally {
      busy = false
    }
  }
</script>

<AuthShell title="Check your email" icon="mail" steps={2}>
  <p class="sub">
    We sent a confirmation link to finish setting up your account. It expires in 24 hours.
  </p>

  {#if address}
    <div class="auth-addr">
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" style="color:var(--ink-3)" aria-hidden="true">
        <rect x="3" y="5" width="18" height="14" rx="2.5" /><path d="M3.5 7.5 12 13l8.5-5.5" />
      </svg>
      {address}
    </div>
  {/if}

  <div class="row">
    <a class="go" href="mailto:">Open my mail app</a>
    {#if address}
      <button class="btn-soft btn-line" type="button" onclick={resend} disabled={busy}>
        {busy ? 'Sending…' : 'Resend the link'}
      </button>
    {/if}
  </div>

  {#if outcome === 'sent'}
    <p class="tiny" role="status" style="margin:14px 0 0">
      A new link is on its way. It replaces any earlier one — only the newest works.
    </p>
  {/if}

  <p class="tiny" style="margin:20px 0 0;font-size:13px">
    Nothing after a few minutes? Check the spam folder, then resend — up to three times an
    hour. Wrong address? <Link href="/register" style="font-weight:620">Start over</Link>.
  </p>

  <hr style="border:0;border-top:1px solid var(--line);margin:22px 0 16px" />
  <p class="tiny" style="margin:0">
    You cannot sign in until the address is confirmed. If you mistyped it, this account
    will never be usable — register again with the address you meant.
  </p>
</AuthShell>
