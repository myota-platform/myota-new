// The rule composer, driven through its interface.
//
// The three refusals matter because each is also a server rule: a policy needs one rule, a
// rule appears once, and two contradictory rules never coexist. A screen that lets the
// person press the button anyway produces a 400 they did not ask for.

import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'

import RuleComposer from './RuleComposer.vue'

const CATALOGUE = [
  {
    id: 'activation.minimum_qsos',
    group: 'activation',
    label: 'Minimum contacts',
    description: 'An activation needs this many contacts.',
    provenance: 'POTA',
    excludes: [],
    params: [{ name: 'count', label: 'Contacts', kind: 'integer', default: 10, minimum: 1, maximum: 1000 }],
  },
  {
    id: 'activation.utc_day_window',
    group: 'activation',
    label: 'One UTC day',
    description: 'One day.',
    provenance: 'POTA',
    excludes: ['activation.max_duration_hours'],
    params: [],
  },
  {
    id: 'activation.max_duration_hours',
    group: 'activation',
    label: 'Maximum duration',
    description: 'A duration bound.',
    provenance: 'SOTA',
    excludes: ['activation.utc_day_window'],
    params: [{ name: 'hours', label: 'Hours', kind: 'integer', default: 24, minimum: 1, maximum: 48 }],
  },
  {
    id: 'qso.allowed_bands',
    group: 'qso',
    label: 'Bands',
    description: 'Bands that count.',
    provenance: 'SOTA',
    excludes: [],
    params: [
      { name: 'bands', label: 'Bands that count', kind: 'band_list', default: ['40m', '20m'], options: ['40m', '20m', '2m'] },
    ],
  },
]

function mountComposer(modelValue = []) {
  return mount(RuleComposer, {
    props: { modelValue, catalogue: CATALOGUE, disabled: false },
  })
}

/** The array the component emitted, so a test can reason about it as a value. */
function emitted(wrapper) {
  const events = wrapper.emitted('update:modelValue')
  return events ? events[events.length - 1][0] : null
}

function addRule(wrapper, id) {
  const select = wrapper.find('select')
  return select.setValue(id).then(() => wrapper.findAll('button').find((b) => b.text() === 'Add').trigger('click'))
}

describe('RuleComposer', () => {
  it('adds a rule with its catalogue defaults', async () => {
    const wrapper = mountComposer()
    await addRule(wrapper, 'activation.minimum_qsos')
    expect(emitted(wrapper)).toEqual([{ rule: 'activation.minimum_qsos', params: { count: 10 } }])
  })

  it('does not offer a rule that is already chosen', async () => {
    const wrapper = mountComposer([{ rule: 'activation.minimum_qsos', params: { count: 10 } }])
    const options = wrapper.findAll('option').map((option) => option.text())
    expect(options.join(' ')).not.toContain('Minimum contacts')
  })

  it('does not offer a rule the chosen one excludes, in either direction', () => {
    const forward = mountComposer([{ rule: 'activation.utc_day_window' }])
    expect(forward.findAll('option').map((o) => o.text()).join(' ')).not.toContain('Maximum duration')

    const reverse = mountComposer([{ rule: 'activation.max_duration_hours', params: { hours: 24 } }])
    expect(reverse.findAll('option').map((o) => o.text()).join(' ')).not.toContain('One UTC day')
  })

  it('removes a rule when another remains', async () => {
    const wrapper = mountComposer([
      { rule: 'activation.minimum_qsos', params: { count: 10 } },
      { rule: 'qso.allowed_bands', params: { bands: ['40m'] } },
    ])
    await wrapper.find('button[aria-label="Remove Bands"]').trigger('click')
    expect(emitted(wrapper)).toEqual([{ rule: 'activation.minimum_qsos', params: { count: 10 } }])
  })

  it('refuses to remove the last rule, because a policy needs one', () => {
    const wrapper = mountComposer([{ rule: 'activation.minimum_qsos', params: { count: 10 } }])
    const remove = wrapper.find('button[aria-label="Remove Minimum contacts"]')
    expect(remove.attributes('disabled')).toBeDefined()
    expect(remove.attributes('title')).toContain('at least one rule')
  })

  it('changes an integer parameter', async () => {
    const wrapper = mountComposer([{ rule: 'activation.minimum_qsos', params: { count: 10 } }])
    const input = wrapper.find('input[type=number]')
    expect(input.attributes('min')).toBe('1')
    expect(input.attributes('max')).toBe('1000')
    await input.setValue('25')
    expect(emitted(wrapper)).toEqual([{ rule: 'activation.minimum_qsos', params: { count: 25 } }])
  })

  it('ticks and unticks a list parameter', async () => {
    const wrapper = mountComposer([{ rule: 'qso.allowed_bands', params: { bands: ['40m'] } }])
    const checkboxes = wrapper.findAll('input[type=checkbox]')
    // The second option is 20m, currently unticked.
    await checkboxes[1].setValue(true)
    expect(emitted(wrapper)).toEqual([{ rule: 'qso.allowed_bands', params: { bands: ['40m', '20m'] } }])

    const untick = mountComposer([{ rule: 'qso.allowed_bands', params: { bands: ['40m', '20m'] } }])
    await untick.findAll('input[type=checkbox]')[0].setValue(false)
    expect(emitted(untick)).toEqual([{ rule: 'qso.allowed_bands', params: { bands: ['20m'] } }])
  })

  it('moves a rule up and down, and refuses to move past either end', async () => {
    const wrapper = mountComposer([
      { rule: 'activation.minimum_qsos', params: { count: 10 } },
      { rule: 'qso.allowed_bands', params: { bands: ['40m'] } },
    ])
    const up = wrapper.find('button[aria-label="Move Bands up"]')
    const down = wrapper.find('button[aria-label="Move Minimum contacts down"]')
    expect(wrapper.find('button[aria-label="Move Minimum contacts up"]').attributes('disabled')).toBeDefined()
    expect(wrapper.find('button[aria-label="Move Bands down"]').attributes('disabled')).toBeDefined()

    await up.trigger('click')
    expect(emitted(wrapper).map((item) => item.rule)).toEqual([
      'qso.allowed_bands',
      'activation.minimum_qsos',
    ])
    expect(down.exists()).toBe(true)
  })

  it('says plainly that the last remaining combinable rule is already chosen', () => {
    const everything = CATALOGUE.map((spec) => ({ rule: spec.id }))
    const wrapper = mountComposer(everything)
    expect(wrapper.text()).toContain('already chosen')
  })
})
