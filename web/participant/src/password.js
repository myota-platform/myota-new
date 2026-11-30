// The password rules the interface shows, and how far they go.
//
// The authority is `apps/core/src/password.rs`: at least twelve characters, at most 256,
// not one repeated character, and not one of the first passwords anybody guesses. This
// module mirrors the two rules a client can decide honestly — length and repetition — and
// does **not** copy the list of common passwords. A copy would drift silently: the browser
// would say "fine" and the server would refuse, which is a worse experience than no
// pre-check at all, and it puts a guessable-password list in a public bundle.
//
// So the screen states the two rules it can prove and one it cannot:
//
//   "Not a password anybody would guess" is guidance, not a checkbox. It is rendered as a
//   hint, and if the server disagrees the server's own sentence is shown verbatim.

/** Mirrors `password::MIN_LENGTH`. */
export const MIN_LENGTH = 12

/** Mirrors `password::MAX_LENGTH`. */
export const MAX_LENGTH = 256

/** Whether every character is the same one. `"aaaaaaaaaaaa"` is long and weak at once. */
function oneRepeatedCharacter(password) {
  if (password.length === 0) return false
  return [...password].every((character) => character === password[0])
}

/**
 * The rules, as a list the form can render.
 *
 * `met` is only ever true for a rule that was actually checked, so a screen cannot show a
 * tick next to something nobody verified. The guidance line comes back with `checked:
 * false` and no `met` value at all.
 */
export function requirements(password) {
  return [
    {
      id: 'length',
      label: `At least ${MIN_LENGTH} characters`,
      met: [...password].length >= MIN_LENGTH && [...password].length <= MAX_LENGTH,
      checked: true,
    },
    {
      id: 'varied',
      label: 'Not one character repeated',
      met: password.length > 0 && !oneRepeatedCharacter(password),
      checked: true,
    },
    {
      id: 'unguessable',
      label: 'Not a password anybody would guess',
      checked: false,
    },
  ]
}

/**
 * How strong the meter should look: 0 to 4 filled segments.
 *
 * Length is the only thing that can be measured without a dictionary, so it is what the
 * meter measures, with a bonus for a longer one and for more than one character class. It
 * is a hint about the shape of the string, not a judgement about the person who chose it.
 */
export function strength(password) {
  if (password.length === 0) return 0
  const length = [...password].length
  let score = 0
  if (length >= MIN_LENGTH) score += 1
  if (length >= 16) score += 1
  if (/[^A-Za-z]/.test(password)) score += 1
  if (/[A-Z]/.test(password) && /[a-z]/.test(password)) score += 1
  return Math.min(4, score)
}

/** Whether the password and its confirmation match. Empty confirmation is not a match. */
export function matches(password, confirmation) {
  return password.length > 0 && password === confirmation
}
