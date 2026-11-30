<script>
  // A path that is not a screen. Reachable by typing, by a stale bookmark, or by a link in an
  // old email whose screen has since been renamed.
  import Link from '../lib/Link.svelte'
</script>

<section class="hero">
  <span class="tagline">404</span>
  <h1>There is nothing at this address.</h1>
  <p class="lede">
    The link may be from an older version of the platform, or mistyped. Nothing has gone wrong
    with your account.
  </p>
  <div class="row" style="margin-top:20px">
    <Link href="/" className="go">Go to Discover</Link>
    <Link href="/account" className="btn-soft btn-line">Your account</Link>
  </div>
</section>
