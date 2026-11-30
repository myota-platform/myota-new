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

const CATALOGUE = [
  { code: 'summit', label: 'Summit', status: 'active', defaultGeometryPolicy: { allowed: ['Point'] }, programmes: 1 },
  { code: 'park', label: 'Park', status: 'active', defaultGeometryPolicy: { allowed: ['Polygon'] }, programmes: 0 },
  { code: 'castle', label: 'Castle', status: 'retired', defaultGeometryPolicy: { allowed: ['Point'] }, programmes: 1 },
]

const RULE_CATALOGUE = [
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
    id: 'qso.duplicate_window_days',
    group: 'qso',
    label: 'Repeat contacts',
    description: 'The same callsign counts once per window.',
    provenance: 'POTA',
    excludes: [],
    params: [{ name: 'days', label: 'Days', kind: 'integer', default: 1, minimum: 1, maximum: 30 }],
  },
]

/** What the server does: a programme serves the catalogue's label, not its own. */
function withCatalogueLabels(entityTypes) {
  return entityTypes.map((entry) => ({
    ...entry,
    label: CATALOGUE.find((category) => category.code === entry.code)?.label ?? entry.code,
  }))
}

let programme

beforeEach(() => {
  programme = programmeFixture()
  api.mockReset()
  api.mockImplementation(async (path, options = {}) => {
    if (path.startsWith('/v1/programmes?')) return { items: [programme], nextCursor: null }
    if (path.startsWith('/v1/admin/categories?')) return { items: CATALOGUE, nextCursor: null }
    if (path === '/v1/programmes/sota/content') return { items: [] }
    if (path === '/v1/admin/programme-rules') return { version: 1, items: RULE_CATALOGUE }
    if (
      path === `/v1/admin/programmes/${programme.id}/policy-drafts` &&
      options.method === 'POST'
    ) {
      return { id: 'draft-1', version: 1, status: 'draft', rules: options.body.rules, publishedAt: null }
    }
    if (path.startsWith(`/v1/admin/programmes/${programme.id}/policy-drafts`)) return { items: [] }
    if (path === `/v1/admin/programmes/${programme.id}/entity-types` && options.method === 'PUT') {
      programme = { ...programme, entityTypes: withCatalogueLabels(options.body.entityTypes) }
      return programme
    }
    if (path === `/v1/admin/programmes/${programme.id}` && options.method === 'PATCH') {
      programme = { ...programme, ...options.body }
      return programme
    }
    throw new Error(`unexpected request: ${options.method ?? 'GET'} ${path}`)
  })
})

async function openTheProgramme() {
  const wrapper = mount(Programmes, { global: { stubs: { RouterLink: true } } })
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

  it('offers only active catalogue codes, never a retired one', async () => {
    const wrapper = await openTheProgramme()
    const options = categorySelect(wrapper).findAll('option').map((option) => option.text())
    expect(options).toContain('Park (park)')
    expect(options.join(' ')).not.toContain('Castle')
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
    const wrapper = mount(Programmes, { global: { stubs: { RouterLink: true } } })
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

  it('changes the default category by patching the programme, so the old default can go', async () => {
    programme = {
      ...programme,
      entityTypes: [SUMMIT, { code: 'region', label: 'Region' }],
    }
    const wrapper = await openTheProgramme()

    await wrapper.find('#default-category').setValue('region')
    await flushPromises()

    const patch = api.mock.calls.find(
      ([path, options]) => path === `/v1/admin/programmes/${programme.id}` && options?.method === 'PATCH',
    )
    expect(patch).toBeDefined()
    expect(patch[1].body).toEqual({ defaultEntityType: 'region' })

    // The category that was the default can now be removed: the refusal moved with it.
    expect(wrapper.find('button[aria-label="Remove Summit"]').attributes('disabled')).toBeUndefined()
    expect(wrapper.find('button[aria-label="Remove Region"]').attributes('disabled')).toBeDefined()
  })

  it('does not offer a default change on a live programme', async () => {
    programme = { ...programme, status: 'active' }
    const wrapper = await openTheProgramme()
    expect(wrapper.find('#default-category').exists()).toBe(false)
    expect(wrapper.text()).toContain('The default category is fixed once a programme is live')
  })

  it('composes a policy draft from the rule catalogue instead of typing JSON', async () => {
    const wrapper = await openTheProgramme()
    await wrapper.findAll('button').find((button) => button.text() === 'Rule versions').trigger('click')
    await wrapper.findAll('button').find((button) => button.text() === 'New draft').trigger('click')

    const composer = wrapper.find('fieldset')
    const select = composer.find('select')
    await select.setValue('activation.minimum_qsos')
    await composer.findAll('button').find((button) => button.text() === 'Add').trigger('click')

    // No JSON anywhere: the old textarea is gone.
    expect(wrapper.find('#draft-rules').exists()).toBe(false)

    // jsdom does not submit a form from a button click; submit the form the composer is in,
    // which is what the browser does through the same `@submit.prevent` handler.
    await wrapper.findAll('form').find((form) => form.find('fieldset').exists()).trigger('submit')
    await flushPromises()

    const post = api.mock.calls.find(([, options]) => options?.method === 'POST')
    expect(post[0]).toBe(`/v1/admin/programmes/${programme.id}/policy-drafts`)
    expect(post[1].body).toEqual({
      rules: { items: [{ rule: 'activation.minimum_qsos', params: { count: 10 } }] },
    })
  })

  it('refuses to save a draft with no rules before asking the server', async () => {
    const wrapper = await openTheProgramme()
    await wrapper.findAll('button').find((button) => button.text() === 'Rule versions').trigger('click')
    await wrapper.findAll('button').find((button) => button.text() === 'New draft').trigger('click')
    await wrapper.findAll('form').find((form) => form.find('fieldset').exists()).trigger('submit')
    await flushPromises()

    expect(wrapper.text()).toContain('Add at least one rule.')
    expect(api.mock.calls.some(([, options]) => options?.method === 'POST')).toBe(false)
  })

  it('renders a composed draft readably, and correcting it patches the same draft', async () => {
    const draft = {
      id: 'draft-1',
      version: 1,
      status: 'draft',
      publishedAt: null,
      rules: { items: [{ rule: 'activation.minimum_qsos', params: { count: 10 } }] },
    }
    api.mockImplementation(async (path, options = {}) => {
      if (path.startsWith('/v1/programmes?')) return { items: [programme], nextCursor: null }
      if (path === '/v1/admin/programme-rules') return { version: 1, items: RULE_CATALOGUE }
      if (path === '/v1/programmes/sota/content') return { items: [] }
      if (path.startsWith(`/v1/admin/programmes/${programme.id}/policy-drafts/`)) {
        return options.method === 'PATCH' ? { ...draft, rules: options.body.rules } : draft
      }
      if (path.startsWith(`/v1/admin/programmes/${programme.id}/policy-drafts`)) {
        return { items: [draft] }
      }
      throw new Error(`unexpected request: ${path}`)
    })

    const wrapper = await openTheProgramme()
    await wrapper.findAll('button').find((button) => button.text() === 'Rule versions').trigger('click')

    // Readable, not raw JSON: the whole point of the catalogue.
    expect(wrapper.text()).toContain('Minimum contacts: 10')

    await wrapper.findAll('button').find((button) => button.text() === 'Edit rules').trigger('click')
    const composer = wrapper.find('fieldset')
    const select = composer.find('select')
    await select.setValue('qso.duplicate_window_days')
    await composer.findAll('button').find((button) => button.text() === 'Add').trigger('click')
    await wrapper.findAll('form').find((form) => form.find('fieldset').exists()).trigger('submit')
    await flushPromises()

    const patch = api.mock.calls.find(([, options]) => options?.method === 'PATCH')
    expect(patch[0]).toBe(`/v1/admin/programmes/${programme.id}/policy-drafts/draft-1`)
    expect(patch[1].body).toEqual({
      rules: {
        items: [
          { rule: 'activation.minimum_qsos', params: { count: 10 } },
          { rule: 'qso.duplicate_window_days', params: { days: 1 } },
        ],
      },
    })
  })
})
