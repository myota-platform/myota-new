// The category chip editor, tested through the interface rather than through its state.
//
// The three refusals matter because each is also a server rule, and a screen that lets the
// person press the button anyway produces a 409 they did not ask for: the last category
// cannot go, the default cannot go, and an empty set is not a programme.

import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'

import CategoryPicker from './CategoryPicker.vue'

const SUMMIT = { code: 'summit', label: 'Summit', geometryPolicy: { allowed: ['Point'] } }
const REGION = { code: 'region', label: 'Region', geometryPolicy: { allowed: ['MultiPolygon'] } }
const PARK = { code: 'park', label: 'Park' }

function mountPicker(overrides = {}) {
  return mount(CategoryPicker, {
    props: {
      modelValue: [SUMMIT],
      available: [SUMMIT, REGION, PARK],
      legend: 'Categories',
      ...overrides,
    },
  })
}

/** The array the component emitted, so a test can reason about it as a value. */
function emitted(wrapper) {
  const events = wrapper.emitted('update:modelValue')
  return events ? events[events.length - 1][0] : null
}

describe('CategoryPicker', () => {
  it('lists the chosen categories and offers the rest in the drop-down', () => {
    const wrapper = mountPicker()
    expect(wrapper.findAll('.chip').map((chip) => chip.text())).toHaveLength(1)
    const options = wrapper.findAll('option').map((option) => option.text())
    expect(options).toEqual(['Add a category…', 'Region (region)', 'Park (park)'])
  })

  it('adds the category chosen in the drop-down, as a new array', async () => {
    const wrapper = mountPicker()
    await wrapper.find('select').setValue('park')
    await wrapper.findAll('button').find((button) => button.text() === 'Add').trigger('click')

    expect(emitted(wrapper)).toEqual([SUMMIT, PARK])
    expect(wrapper.props('modelValue')).toEqual([SUMMIT])
  })

  it('removes a category from the emitted set', async () => {
    const wrapper = mountPicker({ modelValue: [SUMMIT, REGION] })
    await wrapper.find('button[aria-label="Remove Region"]').trigger('click')
    expect(emitted(wrapper)).toEqual([SUMMIT])
  })

  it('refuses to remove the last category', () => {
    const wrapper = mountPicker()
    const remove = wrapper.find('button[aria-label="Remove Summit"]')
    expect(remove.attributes('disabled')).toBeDefined()
    expect(remove.attributes('title')).toContain('at least one category')
  })

  it('refuses to remove the default category, and says why', () => {
    const wrapper = mountPicker({ modelValue: [SUMMIT, REGION], defaultCode: 'summit' })
    const remove = wrapper.find('button[aria-label="Remove Summit"]')
    expect(remove.attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('is the default category')
    expect(wrapper.find('button[aria-label="Remove Region"]').attributes('disabled')).toBeUndefined()
  })

  it('does nothing when Add is pressed with no choice, and when everything is already chosen', async () => {
    const all = mountPicker({ modelValue: [SUMMIT, REGION, PARK] })
    expect(all.text()).toContain('Every category in the vocabulary is already accepted here.')

    const wrapper = mountPicker()
    await wrapper.findAll('button').find((button) => button.text() === 'Add').trigger('click')
    expect(wrapper.emitted('update:modelValue')).toBeUndefined()
  })
})
