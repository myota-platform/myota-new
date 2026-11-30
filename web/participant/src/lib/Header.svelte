<script>
  // The site header: brand, the four sections, and who is signed in.
  //
  // The links are the routes the app answers, taken from the table in `router.js` rather
  // than typed here, so a renamed route cannot leave a dead link behind. `nav: true` on a
  // route is the opt-in; a screen like /reset is reachable but is not a place to browse to.
  import Link from './Link.svelte'
  import { ROUTES } from '../router.js'
  import { session } from '../session.svelte.js'

  let { route } = $props()

  const sections = ROUTES.filter((candidate) => candidate.nav)
</script>

<header class="hdr">
  <div class="hdr-in">
    <Link href="/" className="brand">
      <span class="leaf" aria-hidden="true">M</span>MyOTA
    </Link>

    <nav aria-label="Main">
      {#each sections as section (section.name)}
        <Link href={section.path} current={route.name === section.name}>{section.title}</Link>
      {/each}
    </nav>

    {#if session.authenticated}
      <Link href="/account" className="who">
        <span class="face" aria-hidden="true">{session.initials}</span>
        {session.displayName ?? 'Account'}
      </Link>
    {:else}
      <Link href="/login" className="who">
        <span class="face" aria-hidden="true">→</span>
        Sign in
      </Link>
    {/if}
  </div>
</header>
