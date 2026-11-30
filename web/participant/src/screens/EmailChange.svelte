<script>
  // The pages two address-change links open: the confirmation sent to the new address, and
  // the notice sent to the old one.
  //
  // They are one component because they are the same page with opposite verbs, and because
  // the two tokens are deliberately symmetric: either one can be pressed first, and whichever
  // is pressed kills the other. The email that carries each link says which it is; a page
  // that looked identical but did the other thing would be a trap.
  //
  // Like the verification page, nothing happens on load. A scanner that prefetches the URL
  // must not move an account, in either direction.
  import AuthShell from '../lib/AuthShell.svelte'
  import Link from '../lib/Link.svelte'
  import { ApiError, NetworkError, confirmEmailChange, revertEmailChange } from '../api.js'

  let { route } = $props()

  const confirming = $derived(route.name === 'email-confirm')
  const token = $derived(route.params.get('token') ?? '')

  let busy = $state(false)
  let done = $state(null)
  let problem = $state(null)

  async function act() {
    busy = true
    problem = null
    try {
      done = confirming ? await confirmEmailChange(token) : await revertEmailChange(token)
    } catch (error) {
      if (error instanceof NetworkError) {
        problem = 'The service could not be reached. Check your connection and try again.'
      } else if (error instanceof ApiError) {
        problem = error.message
      } else {
        problem = 'The change could not be completed.'
      }
    } finally {
      busy = false
    }
  }
</script>

{#if done}
  <AuthShell
    title={confirming ? 'Address changed' : 'Change cancelled'}
    icon="check"
  >
    {#if confirming}
      <p class="sub">
        {done.email ?? 'The new address'} is now the address on your account, and it is
        verified.
      </p>
      <p class="tiny" style="margin:0 0 16px">
        The old address was told the change had already happened. The link it carried no
        longer does anything.
      </p>
    {:else}
      <p class="sub">
        Your account keeps the address it had. The confirmation link that would have moved it
        has been cancelled with it.
      </p>
      <p class="tiny" style="margin:0 0 16px">
        If you did not ask for the change, change the password on this account — somebody with
        your session tried to move it.
      </p>
    {/if}
    <Link href={confirming ? '/account' : '/'} className="go wide" style="text-align:center">
      {confirming ? 'Go to your account' : 'Go to Discover'}
    </Link>
  </AuthShell>
{:else if !token}
  <AuthShell title="This link is incomplete" icon="warn">
    <p class="sub">
      The address it came from is missing the part that identifies the request. Open the link
      in the email again.
    </p>
  </AuthShell>
{:else}
  <AuthShell
    title={confirming ? 'Confirm your new address' : 'Cancel the address change'}
    icon={confirming ? 'mail' : 'warn'}
  >
    {#if confirming}
      <p class="sub">
        Pressing the button moves the account to this address and marks it verified. Until then
        nothing has changed.
      </p>
    {:else}
      <p class="sub">
        Somebody asked to move this account to a new address. Pressing the button keeps the
        account where it is and cancels the request.
      </p>
    {/if}

    {#if problem}
      <p class="problem" role="alert">{problem}</p>
      <p class="tiny" style="margin:0">
        Links expire after two hours and work once. If this one has been used, nothing more
        needs doing — the change either happened or was cancelled.
      </p>
    {:else}
      <button class="go wide" type="button" onclick={act} disabled={busy}>
        {busy
          ? 'Working…'
          : confirming
            ? 'Move my account here'
            : 'Keep my current address'}
      </button>
    {/if}
  </AuthShell>
{/if}
