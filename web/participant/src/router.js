// The routes, and the matching between a URL and a screen.
//
// A table rather than a router library: every path here is static — no parameters, no
// nesting, no loaders — and a dependency that does pattern matching for six strings is a
// dependency that has to be kept current for no gain. The table is also the one place a
// reader can see every URL the application answers, including the four that arrive from an
// email and therefore must never be renamed by accident.

/** Every route the app serves. Order is the navigation order, not the matching order. */
export const ROUTES = [
  { name: 'home', path: '/', title: 'Discover', nav: true },
  { name: 'map', path: '/map', title: 'Map', nav: true },
  // Activation is a session-only action: a place is worked by a named operator, and the
  // guard sends an anonymous visitor to sign in and back again.
  { name: 'activate', path: '/activate', title: 'Activate', nav: true, requiresSession: true },
  { name: 'awards', path: '/awards', title: 'Awards', nav: true },
  { name: 'account', path: '/account', title: 'Account', requiresSession: true },
  // A place is the one screen with a path segment that is a value rather than a word:
  // `/place/<uuid>`, so a place can be linked, bookmarked and quoted in a mail.
  { name: 'place', path: '/place', title: 'Place', param: 'id' },

  { name: 'login', path: '/login', title: 'Sign in' },
  { name: 'register', path: '/register', title: 'Create an account' },
  { name: 'check-email', path: '/check-email', title: 'Check your email' },
  { name: 'recover', path: '/recover', title: 'Recover your account' },
  { name: 'reset', path: '/reset', title: 'Set a new password' },

  // The four links that arrive from an email. The paths are the ones `apps/core/src/email.rs`
  // builds from `CORE_PUBLIC_BASE_URL`; renaming one here silently breaks every message
  // already in an inbox, so they are listed together and never changed casually.
  { name: 'verify', path: '/verify', title: 'Confirm your address' },
  { name: 'email-confirm', path: '/email/confirm', title: 'Confirm your new address' },
  { name: 'email-revert', path: '/email/revert', title: 'Cancel the address change' },
]

/** The route an unknown path resolves to. */
export const NOT_FOUND = {
  name: 'not-found',
  path: '',
  title: 'Not found',
  requiresSession: false,
}

/** Trims trailing slashes, so `/login/` and `/login` are the same screen. */
function normalise(pathname) {
  if (!pathname) return '/'
  const trimmed = pathname.replace(/\/+$/, '')
  return trimmed === '' ? '/' : trimmed
}

/**
 * Resolves a pathname and query string to a route.
 *
 * The query is returned as a plain object as well as a `URLSearchParams`, because half the
 * screens here take exactly one value (`token`) and reading it from a dict is clearer than
 * threading a parser through every component.
 */
export function match(pathname, search = '') {
  const path = normalise(pathname)
  const query = new URLSearchParams(search)

  for (const candidate of ROUTES) {
    if (candidate.path === path) return { ...candidate, path, params: query }
  }

  // One segment below a route that declares a `param`. Only one level deep, and the value
  // is left in the query object as well as in `route.value`, so a screen can read whichever
  // reads better.
  const [, head, tail, ...rest] = path.split('/')
  if (tail && rest.length === 0) {
    const parent = ROUTES.find(
      (candidate) => candidate.param && candidate.path === `/${head}`,
    )
    if (parent && tail.length > 0) {
      return { ...parent, path, params: query, value: decodeURIComponent(tail) }
    }
  }

  return { ...NOT_FOUND, path, params: query }
}

/**
 * The sign-in path for a visitor who was stopped on the way to somewhere.
 *
 * `next` is a path, never a URL: the sign-in screen navigates to it after a successful
 * sign-in, and accepting an absolute URL would make the login page an open redirect.
 */
export function loginPath(nextPath) {
  if (!nextPath || nextPath === '/') return '/login'
  return `/login?next=${encodeURIComponent(nextPath)}`
}

/**
 * Returns `next` when it is a local path, and `/` otherwise.
 *
 * This is the open-redirect guard. `//evil.example` and `https://evil.example` are both
 * rejected: the first is a protocol-relative URL that a browser follows off-site, which is
 * the shape an attacker uses when the check is "does it start with a slash".
 */
export function safeNext(value) {
  if (typeof value !== 'string' || !value.startsWith('/')) return '/'
  if (value.startsWith('//')) return '/'
  if (value.startsWith('/\\')) return '/'
  return value
}
