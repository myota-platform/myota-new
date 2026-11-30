<script>
  // The application shell: session boot, the guard, and the screen for the current path.
  //
  // The order matters and is the whole file:
  //
  //   1. Put the path in state and subscribe to history, so a link, Back, and a redirect all
  //      go through one update.
  //   2. Read the session once. A visitor with a live cookie gets a token before any private
  //      screen decides anything; without this step every reload would bounce a signed-in
  //      participant to the sign-in page and back.
  //   3. Ask the guard what to do, and redirect when it says so — with `replace`, so the
  //      blocked URL is not left in history to bounce on again.
  import { onMount } from 'svelte'

  import Header from './lib/Header.svelte'
  import { NetworkError, loadProfile, refresh } from './api.js'
  import { decide } from './guard.js'
  import { current, navigate, onChange } from './navigation.js'
  import { match } from './router.js'
  import { session } from './session.svelte.js'

  import Account from './screens/Account.svelte'
  import Activate from './screens/Activate.svelte'
  import Awards from './screens/Awards.svelte'
  import CheckEmail from './screens/CheckEmail.svelte'
  import EmailChange from './screens/EmailChange.svelte'
  import Home from './screens/Home.svelte'
  import Login from './screens/Login.svelte'
  import NotFound from './screens/NotFound.svelte'
  import Place from './screens/Place.svelte'
  import Recover from './screens/Recover.svelte'
  import Register from './screens/Register.svelte'
  import Reset from './screens/Reset.svelte'
  import Verify from './screens/Verify.svelte'

  /**
   * Screens loaded on demand, keyed by route name.
   *
   * The map is the only one, and the reason is Leaflet: it is ~45 KB gzipped, which is about
   * half of this app's JavaScript, and every sign-in on a phone in a field would pay for it to
   * reach a screen nobody has opened yet. Everything else stays in the entry chunk, because a
   * flash of "loading" on the front door is a worse trade than 2 KB.
   */
  const LAZY = {
    map: () => import('./screens/Map.svelte'),
  }

  /** The screen for each route name. One place to see the mapping. */
  const SCREENS = {
    home: Home,
    activate: Activate,
    awards: Awards,
    account: Account,
    place: Place,
    login: Login,
    register: Register,
    'check-email': CheckEmail,
    recover: Recover,
    reset: Reset,
    verify: Verify,
    'email-confirm': EmailChange,
    'email-revert': EmailChange,
    'not-found': NotFound,
  }

  /** Screens that get the site header and the page column; the rest are auth cards. */
  const CHROMED = new Set([
    'home',
    'map',
    'activate',
    'awards',
    'account',
    'place',
    'not-found',
  ])

  let where = $state(current())
  let trouble = $state(null)
  /** The map's component, once its chunk has arrived. */
  let mapScreen = $state(null)

  const route = $derived(match(where.path, where.search))
  const decision = $derived(decide(route, session))
  const Screen = $derived(SCREENS[route.name] ?? NotFound)

  onMount(() => {
    const stop = onChange((next) => {
      where = next
    })
    boot()
    return stop
  })

  /** Reads the session once, then the profile that the chrome shows. */
  async function boot() {
    if (session.loaded) return
    try {
      const view = await refresh()
      if (view) await loadProfile()
    } catch (error) {
      if (error instanceof NetworkError) {
        // Not signed out: unreachable. The guard treats an unreachable service as anonymous
        // for private screens, and says so here rather than showing an empty sign-in form
        // with no explanation.
        trouble = 'The service could not be reached. Check your connection and reload.'
      }
      session.clear()
    }
  }

  $effect(() => {
    if (decision.action === 'redirect') navigate(decision.to, { replace: true })
  })

  // The map's chunk is fetched when the route first asks for it, and the module registry
  // makes every later visit free.
  $effect(() => {
    if (route.name !== 'map' || mapScreen) return
    let live = true
    LAZY.map().then((module) => {
      if (live) mapScreen = module.default
    })
    return () => {
      live = false
    }
  })

  // The document title follows the screen: a tab that always says "MyOTA" is a tab you
  // cannot find among ten.
  $effect(() => {
    document.title = route.name === 'home' ? 'MyOTA' : `${route.title} · MyOTA`
  })
</script>

<svelte:head>
  <meta name="description" content="Discover, activate and earn awards on the MyOTA platform." />
</svelte:head>

<a class="skip" href="#main">Skip to content</a>

{#if trouble}
  <div class="page" role="alert" style="padding-bottom:0">
    <p class="problem">{trouble}</p>
  </div>
{/if}

{#if decision.action === 'render'}
  {#if CHROMED.has(route.name)}
    <Header {route} />
    <main id="main" class="page">
      {#if route.name === 'map'}
        {#if mapScreen}
          {@const Loaded = mapScreen}
          <Loaded {route} />
        {:else}
          <p class="quiet" role="status">Loading the map…</p>
        {/if}
      {:else}
        <Screen {route} />
      {/if}
    </main>
  {:else}
    <main id="main">
      <Screen {route} />
    </main>
  {/if}
{:else}
  <!-- The session is being read. Nothing is drawn rather than a spinner: the wait is one
       request, and a placeholder that flashes for eighty milliseconds is worse than a blank
       frame that does not. -->
  <p class="quiet" role="status">Checking your session…</p>
{/if}
