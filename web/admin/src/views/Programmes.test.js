// The Programmes screen, driven through its interface with the API doubled.
//
// Three behaviours are worth holding: the category set is chosen from a drop-down rather
// than typed, a change sends the whole set to `PUT …/entity-types`, and the panel the
// operator is working in stays open after a change. That last one was a real defect — the
// reload path called the toggle, so every publish and archive closed the panel.

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'

vi.mock('../api.js', () => ({
  ApiError: class ApiError extends Error {
    constructor(status, problem) {
      super(problem?.detail ?? 'refused')
      this.status = status
      this.type = problem?.type ?? null
    }
  },
  api: vi.fn(),
  reauthenticate: vi.fn(),
}))

import { api } from '../api.js'
import Programmes from './Programmes.vue'

const SUMMIT = { code: 'summit', label: 'Summit', geometryPolicy: { allowed: ['Point'] } }

function programmeFixture() {
  return {
    id: '9a4f2c68-5d1b-4e70-8a3f-6c2d9b1e5a47',
    slug: 'sota',
    name: 'Summits on the Air',
    status: 'draft',
    defaultEntityType: 'summit',
    entityTypes: [SUMMIT],
    publishedAt: null,
  }
}

let programme

beforeEach(() => {
  programme = programmeFixture()
  api.mockReset()
  api.mockImplementation(async (path, options = {}) => {
    if (path.startsWith('/v1/programmes?')) return { items: [programme], nextCursor: null }
    if (path === '/v1/programmes/sota/content') return { items: [] }
    if (path.startsWith(`/v1/admin/programmes/${programme.id}/policy-drafts`)) return { items: [] }
    if (path === `/v1/admin/programmes/${programme.id}/entity-types` && options.method === 'PUT') {
      programme = { ...programme, entityTypes: options.body.entityTypes }
      return programme
    }
    throw new Error(`unexpected request: ${options.method ?? 'GET'} ${path}`)
  })
})

async function openTheProgramme() {
  const wrapper = mount(Programmes)
  await flushPromises()
  const open = wrapper.findAll('button').find((button) => button.text() === 'Open')
  await open.trigger('click')
  await flushPromises()
  return wrapper
}

/** The picker's drop-down, found by the option every one of them starts with. */
function categorySelect(wrapper) {
  return wrapper.findAll('select').find((select) => select.text().includes('Add a category…'))
}

describe('Programmes', () => {
  it('offers categories to choose instead of a free-text field', async () => {
    const wrapper = await openTheProgramme()
    expect(wrapper.findAll('textarea').some((field) => field.attributes('id') === 'new-types')).toBe(
      false,
    )
    expect(categorySelect(wrapper).text()).toContain('Park (park)')
  })

  it('adds a category by sending the whole set, and keeps the panel open', async () => {
    const wrapper = await openTheProgramme()
    await categorySelect(wrapper).setValue('park')
    await wrapper.findAll('button').find((button) => button.text() === 'Add').trigger('click')
    await flushPromises()

    const put = api.mock.calls.find(
      ([path, options]) =>
        path === `/v1/admin/programmes/${programme.id}/entity-types` && options?.method === 'PUT',
    )
    expect(put).toBeDefined()
    expect(put[1].body.entityTypes.map((entry) => entry.code)).toEqual(['summit', 'park'])

    // The panel is still open, and it shows the set the server now holds.
    expect(wrapper.text()).toContain('Categories this programme accepts')
    expect(wrapper.findAll('.chip').map((chip) => chip.text()).join(' ')).toContain('Park')
  })

  it('refuses to remove the default category before asking the server', async () => {
    const wrapper = await openTheProgramme()
    const remove = wrapper.find('button[aria-label="Remove Summit"]')
    expect(remove.attributes('disabled')).toBeDefined()
    await remove.trigger('click')
    expect(
      api.mock.calls.some(([, options]) => options?.method === 'PUT'),
    ).toBe(false)
  })

  it('keeps the default category inside the set on the create form', async () => {
    const wrapper = mount(Programmes)
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === 'New programme').trigger('click')

    const picker = wrapper.findAll('select').find((select) => select.text().includes('Add a category…'))
    await picker.setValue('park')
    await wrapper.findAll('button').find((button) => button.text() === 'Add').trigger('click')

    const defaults = wrapper.find('#new-default')
    expect(defaults.findAll('option').map((option) => option.text())).toEqual([
      'Choose a category…',
      'Park (park)',
    ])
  })
})
