<script>
  // One anchor, with the one behaviour every link in this app needs.
  //
  // The application is a single page, so a plain `<a href>` would reload it: the session
  // would be re-read from the cookie, the scroll position lost, and the screen would flash.
  // This intercepts the click and asks the history API instead.
  //
  // It intercepts *only* a plain left click. Ctrl-click, middle-click, Shift-click and
  // "open in a new tab" all fall through to the browser, because a link that refuses to be
  // opened in a new tab has broken a promise the shape of the element makes.
  import { navigate } from '../navigation.js'

  let { href, current = false, className = '', children, ...rest } = $props()

  function onclick(event) {
    if (event.defaultPrevented) return
    if (event.button !== 0) return
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    navigate(href)
  }
</script>

<a {href} {onclick} aria-current={current ? 'page' : undefined} class={className} {...rest}>
  {@render children()}
</a>
