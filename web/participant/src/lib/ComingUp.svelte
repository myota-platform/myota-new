<script>
  // A screen that is routed but not built.
  //
  // The alternative — a link that 404s, or a menu item that does nothing — is worse: a
  // participant who taps "Awards" and gets a blank page cannot tell a bug from a feature
  // that has not arrived. This says which screen it is, what will be on it, and which chunk
  // brings it.
  //
  // It carries the issue number on purpose. When the chunk lands, this component and its
  // three callers are deleted in the same change, and a reader of the diff can see exactly
  // what was replaced.
  import Link from './Link.svelte'

  let { title, what, issue } = $props()
</script>

<section class="hero">
  <span class="tagline">Not built yet</span>
  <h1>{title}</h1>
  <p class="lede">{what}</p>
</section>

<section class="card">
  <div class="card-body">
    <p class="tx" style="margin:0 0 6px">
      This screen arrives with <strong>{issue}</strong>. Everything the platform needs to
      answer it already exists — the catalogue, the session and the API — so the work is the
      screen itself.
    </p>
    <p class="tiny" style="margin:12px 0 0">
      In the meantime: <Link href="/">Discover</Link> and
      <Link href="/account">your account</Link> are live.
    </p>
  </div>
</section>
