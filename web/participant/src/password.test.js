import { describe, expect, it } from 'vitest'

import { MIN_LENGTH, matches, requirements, strength } from './password.js'

describe('requirements', () => {
  it('marks the length rule met only at twelve characters', () => {
    const short = requirements('elevenchars')
    expect(short.find((rule) => rule.id === 'length').met).toBe(false)

    const exactly = requirements('a'.repeat(MIN_LENGTH - 1) + 'b')
    expect(exactly.find((rule) => rule.id === 'length').met).toBe(true)
  })

  it('refuses a password of one repeated character', () => {
    const rules = requirements('aaaaaaaaaaaa')
    expect(rules.find((rule) => rule.id === 'varied').met).toBe(false)
  })

  it('never claims to have checked what it cannot check', () => {
    // The third rule is a dictionary question and a dictionary does not belong in a public
    // bundle. It is guidance, and the object says so rather than reporting `met: true` for
    // something nobody measured.
    const guessable = requirements('password1234').find((rule) => rule.id === 'unguessable')
    expect(guessable.checked).toBe(false)
    expect(guessable.met).toBeUndefined()
  })
})

describe('strength', () => {
  it('is zero for nothing typed', () => {
    expect(strength('')).toBe(0)
  })

  it('rises with length and variety, and never past four', () => {
    expect(strength('short')).toBeLessThan(strength('fourteen-chars!'))
    expect(strength('A'.repeat(40) + '1!a')).toBe(4)
  })
})

describe('matches', () => {
  it('is false while either side is empty', () => {
    expect(matches('', '')).toBe(false)
    expect(matches('a', '')).toBe(false)
  })

  it('is true only for the same string twice', () => {
    expect(matches('correct-horse-battery', 'correct-horse-battery')).toBe(true)
    expect(matches('correct-horse-battery', 'correct-horse-batterY')).toBe(false)
  })
})
