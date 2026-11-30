// The Categories screen, driven through its interface with the API doubled.
//
// Three behaviours, and each is a place a vocabulary screen usually gets it wrong:
//
//   * the code is shown as text, not a disabled input — a key that cannot change should
//     say so rather than look like a field somebody forgot to enable;
//   * retiring asks first, and the refusal the server gives is shown verbatim, because it
//     names the programme that has to be dealt with;
//   * a retired code is still listed, with its label, so the screen is a record of the
//     vocabulary rather than only of what is currently offerable.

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
}))

import { ApiError, api } from '../api.js'
import Categories from './Categories.vue'

const CATALOGUE = [
  {
    code: 'summit',
    label: 'Summit',
    description: 'A hilltop that qualifies.',
    status: 'active',
    defaultGeometryPolicy: { allowed: ['Point'] },
    programmes: 2,
  },
  {
    code: 'castle',
    label: 'Castle',
    description: 'A fortified building.',
    status: 'retired',
    defaultGeometryPolicy: { allowed: ['Point'] },
    programmes: 1,
  },
]

beforeEach(() => {
  api.mockReset()
  api.mockImplementation(async (path, options = {}) => {
    if (path.startsWith('/v1/admin/categories?')) return { items: CATALOGUE, nextCursor: null }
    if (path === '/v1/admin/categories' && options.method === 'POST') return {}
    if (path.endsWith('/retire')) return {}
    if (options.method === 'PATCH') return {}
    throw new Error(`unexpected request: ${options.method ?? 'GET'} ${path}`)
  })
})

async function mountScreen() {
  const wrapper = mount(Categories, { global: { stubs: { RouterLink: true } } })
  await flushPromises()
  return wrapper
}

describe('Categories', () => {
  it('lists every code, retired included, with its programme count', async () => {
    const wrapper = await mountScreen()
    const text = wrapper.text()
    expect(text).toContain('summit')
    expect(text).toContain('castle')
    expect(text).toContain('A fortified building.')
    expect(text).toContain('1 retired')
  })

  it('offers Retire only for an active code', async () => {
    const wrapper = await mountScreen()
    const retire = wrapper.findAll('button').filter((button) => button.text() === 'Retire')
    expect(retire).toHaveLength(1)
  })

  it('creates a category from the form, with the geometry as a policy', async () => {
    const wrapper = await mountScreen()
    await wrapper.findAll('button').find((button) => button.text() === 'New category').trigger('click')
    await wrapper.find('#new-code').setValue('glacier')
    await wrapper.find('#new-label').setValue('Glacier')
    await wrapper.find('input[type=checkbox]').setValue(true)
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    const post = api.mock.calls.find(([, options]) => options?.method === 'POST')
    expect(post[1].body).toEqual({
      code: 'glacier',
      label: 'Glacier',
      description: '',
      defaultGeometryPolicy: { allowed: ['Point'] },
    })
  })

  it('shows the refusal for a retirement the server refuses, verbatim', async () => {
    window.confirm = () => true
    api.mockImplementation(async (path, options = {}) => {
      if (path.startsWith('/v1/admin/categories?')) return { items: CATALOGUE, nextCursor: null }
      if (path.endsWith('/retire')) {
        throw new ApiError(409, {
          detail:
            '`summit` is accepted by an active programme: Summits on the Air. Archive or re-categorise it before retiring the category.',
        })
      }
      throw new Error(`unexpected request: ${options.method ?? 'GET'} ${path}`)
    })

    const wrapper = await mountScreen()
    await wrapper.findAll('button').find((button) => button.text() === 'Retire').trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('Summits on the Air')
    expect(wrapper.text()).toContain('Archive or re-categorise it')
  })

  it('edits a label without offering to change the code', async () => {
    const wrapper = await mountScreen()
    await wrapper.findAll('button').find((button) => button.text() === 'Edit').trigger('click')
    await flushPromises()

    expect(wrapper.text()).toContain('is immutable')
    expect(wrapper.find('#edit-code-summit').exists()).toBe(false)
    await wrapper.find('#edit-label-summit').setValue('Summit (renamed)')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    const patch = api.mock.calls.find(([, options]) => options?.method === 'PATCH')
    expect(patch[0]).toBe('/v1/admin/categories/summit')
    expect(patch[1].body.label).toBe('Summit (renamed)')
  })
})
