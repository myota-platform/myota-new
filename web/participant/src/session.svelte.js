// The session, as the interface sees it.
//
// `$state` rather than a plain object: the shell renders the navigation and the avatar from
// `session.authenticated`, and a plain object is invisible to Svelte's dependency tracking —
// the console's first version did exactly that, so the chrome was computed once while
// signed out and never appeared after signing in.
//
// The access token is deliberately **not** here. It lives in `api.js`, in a module-level
// binding: a token in reactive state is a token that can be read from a devtools inspector
// attached to the page, and this app never needs to render it.

export const session = $state({
  /** The account id, or null when nobody is signed in. */
  accountId: null,
  /** The session id, for revoking this device from the account screen. */
  sessionId: null,
  /** The address on the account. Comes from `/v1/me`, not from the session view. */
  email: null,
  /** The name to greet, as the participant set it. */
  displayName: null,
  /** `OPERATOR` or `SWL`. */
  participationType: null,
  /** False until the first refresh has answered, successfully or not. */
  loaded: false,
  /** Whether a session exists. */
  get authenticated() {
    return this.accountId !== null
  },
  /**
   * Adopts the session identifiers from `/v1/auth/login` or `/v1/auth/refresh`.
   *
   * The address and name are not in that view — the token response answers "who is signed
   * in", not "what is on the profile" — so they arrive separately from `/v1/me`.
   */
  adopt(view) {
    this.accountId = view.accountId ?? null
    this.sessionId = view.sessionId ?? null
    this.loaded = true
  },
  /** Fills the profile fields from `/v1/me`. */
  profile(me) {
    this.accountId = me.id ?? this.accountId
    this.email = me.email ?? null
    this.displayName = me.displayName ?? null
    this.participationType = me.participationType ?? null
  },
  /** Forgets everything. Used by sign-out and by a failed refresh. */
  clear() {
    this.accountId = null
    this.sessionId = null
    this.email = null
    this.displayName = null
    this.participationType = null
    this.loaded = true
  },
  /** The initials the avatar shows. */
  get initials() {
    const name = this.displayName?.trim()
    if (!name) return '··'
    return name
      .split(/\s+/)
      .slice(0, 2)
      .map((part) => part[0]?.toUpperCase() ?? '')
      .join('')
  },
})
