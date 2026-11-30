// History, wrapped so the application has one way to move between screens.
//
// `pushState` does not fire an event, so a component that renders from `window.location`
// has no way to learn that it changed. This module publishes one — and listens for
// `popstate` — so there is exactly one channel and the back button behaves like a link.
//
// Everything here touches `window`, deliberately: it is the boundary between the browser
// and the application, and keeping it in one small module is what lets the router and the
// guard be pure functions with tests.

const EVENT = 'myota:navigate'

/** Where the browser is now. */
export function current() {
  return { path: window.location.pathname, search: window.location.search }
}

/**
 * Moves to `to` and tells the application.
 *
 * `replace` is for redirects: a guard that pushes leaves the blocked URL in history, so
 * pressing Back returns to it and bounces forward again.
 */
export function navigate(to, { replace = false } = {}) {
  const here = window.location.pathname + window.location.search
  if (to === here) return
  if (replace) window.history.replaceState({}, '', to)
  else window.history.pushState({}, '', to)
  window.dispatchEvent(new Event(EVENT))
  // A new screen starts at the top; without this a long list leaves the next screen
  // scrolled halfway down. Guarded because jsdom does not implement it.
  try {
    window.scrollTo(0, 0)
  } catch {
    /* nothing to scroll in a test */
  }
}

/** Calls `listener` on a push, a replace, or the back button. Returns an unsubscribe. */
export function onChange(listener) {
  const fire = () => listener(current())
  window.addEventListener('popstate', fire)
  window.addEventListener(EVENT, fire)
  return () => {
    window.removeEventListener('popstate', fire)
    window.removeEventListener(EVENT, fire)
  }
}
