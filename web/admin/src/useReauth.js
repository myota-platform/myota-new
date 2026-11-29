// The re-authentication dance, in one place.
//
// Every mutating administrator endpoint can answer `403 about:blank#reauth-required`: the
// caller is allowed and has not proved, within five minutes, that the person holding the
// session is the person who signed in. The client's job is always the same three steps —
// notice that answer and no other, ask for both factors, retry the *same* action once.
//
// It lives here rather than in each screen because the third step is where a copy goes
// wrong: a retry loop turns a refusal into a storm, and retrying a *different* action than
// the one the user asked for is worse than not retrying at all.

import { reactive } from 'vue'
import { ApiError } from './api.js'

/**
 * Returns a reactive prompt plus the runner that uses it.
 *
 * `state.open` drives `<ReauthDialog>`; `state.action` is the sentence the prompt shows;
 * `run(call, label)` is what a screen calls instead of `api(...)`.
 */
export function useReauth() {
  const state = reactive({
    open: false,
    action: '',
    /** What to run once the factors are accepted. Null when nothing is pending. */
    retry: null,
    /** Set when an action failed for a reason that is not freshness. */
    error: null,
  })

  /**
   * Runs `call`, and on a freshness refusal opens the prompt and remembers it.
   *
   * Resolves to true when the action completed, false when it did not — including the
   * case where the user is about to be asked for a password. That is not a failure the
   * screen should report as one.
   */
  async function run(call, label) {
    state.error = null
    try {
      await call()
      return true
    } catch (cause) {
      if (cause instanceof ApiError && cause.type === 'about:blank#reauth-required') {
        state.action = label
        state.retry = () => run(call, label)
        state.open = true
        return false
      }
      state.error = cause.message ?? 'That change was refused.'
      return false
    }
  }

  /** Called by the dialog when the factors were accepted. */
  function retryNow() {
    const retry = state.retry
    state.open = false
    state.retry = null
    retry?.()
  }

  /** Called when the user dismisses the prompt. */
  function cancel() {
    state.open = false
    state.retry = null
  }

  return { state, run, retryNow, cancel }
}
