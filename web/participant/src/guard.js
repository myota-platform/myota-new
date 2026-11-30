// Whether a screen may render for this visitor.
//
// A separate module for two reasons. It is the one piece of authorisation the *client*
// performs, so it is worth testing on its own rather than through a rendered shell; and
// writing it down makes its limits explicit: this decides what to *show*, and nothing more.
// The server authorises every request, and the gateway refuses a participant token on the
// admin surface regardless of what this function returns.

import { loginPath } from './router.js'

/**
 * Decides what to do with `route` for a session in `state`.
 *
 * Returns one of:
 *   `{ action: 'render' }`                  draw the screen
 *   `{ action: 'wait' }`                    the session is still being read; draw nothing yet
 *   `{ action: 'redirect', to }`            send the visitor to sign in, remembering the path
 *
 * There is no `forbidden` outcome: every route in this app is either public or requires a
 * session, and an authenticated participant is allowed all of them.
 */
export function decide(route, state) {
  if (!route.requiresSession) return { action: 'render' }
  if (!state.loaded) return { action: 'wait' }
  if (state.authenticated) return { action: 'render' }
  return { action: 'redirect', to: loginPath(route.path) }
}
