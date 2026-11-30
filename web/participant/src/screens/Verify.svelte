<script>
  // The page a confirmation link opens.
  //
  // It does **not** spend the token on load. Mail clients and corporate security scanners
  // fetch links before the recipient ever sees them; a page that confirms on GET would spend
  // the token for a human who never clicked, and the person would arrive to "this link has
  // already been used". The token is spent on a button press, which a prefetcher does not do.
  import AuthShell from '../lib/AuthShell.svelte'
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError, verifyEmail } from '../api.js'
  import { session } from '../session.svelte.js'

  let { route } = $props()

  const token = $derived(route.params.get('token') ?? '')
  let busy = $state(false)
  let confirmed = $state(null)
  let problem = $state(null)

  async function confirm() {
    busy = true
    problem = null
    try {
      confirmed = await verifyEmail(token)
    } catch (error) {
      if (error instanceof NetworkError) {
        problem = 'The service could not be reached. Check your connection and try again.'
      } else if (error instanceof ApiError) {
        problem = error.message
      } else {
        problem = 'The address could not be confirmed.'
      }
    } finally {
      busy = false
    }
  }
</script>

{#if confirmed}
  <AuthShell title="Your address is confirmed" icon="check" steps={3}>
    <p class="sub">
      {confirmed.email} is now the address on your account. You can sign in and start
      exploring.
    </p>
    {#if session.authenticated}
      <Link href="/" className="go wide" style="text-align:center">Go to Discover</Link>
    {:else}
      <Link href="/login" className="go wide" style="text-align:center">Sign in</Link>
    {/if}
    <p class="tiny" style="margin:18px 0 0">
      A welcome message is on its way. It has no link in it — we do not mail links nobody asked
      for.
    </p>
  </AuthShell>
{:else if !token}
  <AuthShell title="This link is incomplete" icon="warn">
    <p class="sub">
      The address it came from is missing the part that identifies the confirmation. Open the
      link in the email again, or sign in and ask for a new one.
    </p>
    <Link href="/login" className="go wide" style="text-align:center">Go to sign in</Link>
  </AuthShell>
{:else}
  <AuthShell title="Confirm your address" icon="mail" steps={3}>
    <p class="sub">
      One press finishes the account: it proves you can read the mailbox you registered with.
    </p>

    {#if problem}
      <p class="problem" role="alert">{problem}</p>
      <p class="tiny" style="margin:0 0 14px">
        Links expire after 24 hours and work once. Sign in and ask for another from the
        confirmation screen.
      </p>
      <Link href="/login" className="btn-soft btn-line wide" style="text-align:center">
        Go to sign in
      </Link>
    {:else}
      <button class="go wide" type="button" onclick={confirm} disabled={busy}>
        {busy ? 'Confirming…' : 'Confirm my address'}
      </button>
    {/if}
  </AuthShell>
{/if}
