<script>
  // The card the account screens sit in: sign-in, registration, recovery, reset, and the
  // pages an email link opens.
  //
  // One component rather than the same nine lines in seven files, because the whole point of
  // the auth screens is that they look like one flow. `icon` names one of a handful of glyphs
  // rather than accepting markup: a component that `{@html}`-s a prop is a component that
  // injects whatever the next caller passes it.
  import Link from './Link.svelte'

  /** 0 for no progress bar; otherwise how many of three steps are done. */
  let { title, icon = null, steps = 0, children } = $props()
</script>

<div class="auth-wrap">
  <!-- A div, not a main: the application already renders the one <main> this document is
       allowed, and a second one is invalid HTML that screen readers have to guess about. -->
  <div class="auth-card">
    <Link href="/" className="auth-mark">
      <span class="leaf" aria-hidden="true">M</span>MyOTA
    </Link>

    {#if steps > 0}
      <div class="row" style="gap:5px;margin-bottom:26px" aria-label={`Step ${steps} of 3`}>
        {#each [1, 2, 3] as step (step)}
          <span
            style="height:4px;flex:1;border-radius:2px;background:{step <= steps
              ? 'var(--clay)'
              : 'var(--sand-2)'}"
          ></span>
        {/each}
      </div>
    {/if}

    {#if icon}
      <div class="auth-ico" aria-hidden="true">
        <svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7">
          {#if icon === 'mail'}
            <rect x="3" y="5" width="18" height="14" rx="2.5" />
            <path d="M3.5 7.5 12 13l8.5-5.5" />
          {:else if icon === 'lock'}
            <rect x="4" y="10" width="16" height="10" rx="2.5" />
            <path d="M8 10V7a4 4 0 0 1 8 0v3" />
          {:else if icon === 'check'}
            <circle cx="12" cy="12" r="9" />
            <path d="M8 12.5l2.5 2.5L16 9.5" />
          {:else if icon === 'warn'}
            <circle cx="12" cy="12" r="9" />
            <path d="M12 7.5v5.5" />
            <path d="M12 16.5v.5" />
          {/if}
        </svg>
      </div>
    {/if}

    <h1>{title}</h1>
    {@render children()}
  </div>
</div>
