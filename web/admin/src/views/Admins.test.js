// The Admins screen's grant form, with the API doubled.
//
// The programme field used to be a text input taking a UUID from memory. The test holds
// the two things that replaced it: a drop-down listing the programmes by name, and a POST
// that carries the chosen id — not a string somebody remembered.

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
  session: { accountId: null, can: () => true, scopes: [] },
}))

import { api } from '../api.js'
import Admins from './Admins.vue'

const ADMIN = {
  id: 'bb028802-e9d2-4bc6-9e14-8a647ef2c2b0',
  displayName: 'Ada Admin',
  email: 'ada@example.org',
  state: 'active',
  mfa: 'enrolled',
  roles: [],
  lastSeenAt: '2026-11-29T10:00:00Z',
}

const PROGRAMMES = [
  { id: '11111111-1111-4111-8111-111111111111', name: 'Summits on the Air', status: 'active' },
  { id: '22222222-2222-4222-8222-222222222222', name: 'Coastal', status: 'draft' },
]

beforeEach(() => {
  api.mockReset()
  api.mockImplementation(async (path, options = {}) => {
    if (path.startsWith('/v1/admin/identity/admins?')) return { items: [ADMIN], nextCursor: null }
    if (path === '/v1/admin/identity/roles')
      return { items: [{ roleCode: 'programme_reviewer', displayName: 'Programme reviewer' }] }
    if (path.startsWith('/v1/programmes?')) return { items: PROGRAMMES, nextCursor: null }
    if (path === `/v1/admin/identity/admins/${ADMIN.id}/scopes`) return { scopes: [], roles: [] }
    if (path === `/v1/admin/identity/admins/${ADMIN.id}/sessions`) return { items: [] }
    if (path === `/v1/admin/identity/admins/${ADMIN.id}/roles` && options.method === 'POST') return {}
    throw new Error(`unexpected request: ${options.method ?? 'GET'} ${path}`)
  })
})

async function openDetail() {
  const wrapper = mount(Admins)
  await flushPromises()
  await wrapper.findAll('button').find((button) => button.text() === 'Manage').trigger('click')
  await flushPromises()
  return wrapper
}

describe('Admins · the grant form', () => {
  it('offers the programmes by name instead of asking for an id', async () => {
    const wrapper = await openDetail()
    expect(wrapper.html()).not.toContain('Programme id (optional)')

    const options = wrapper.find(`#grant-programme-${ADMIN.id}`).findAll('option')
    expect(options.map((option) => option.text())).toEqual([
      'Not programme-specific',
      'Summits on the Air · active',
      'Coastal · draft',
    ])
  })

  it('sends the chosen programme id with the grant', async () => {
    const wrapper = await openDetail()
    await wrapper.find(`#grant-role-${ADMIN.id}`).setValue('programme_reviewer')
    await wrapper
      .find(`#grant-programme-${ADMIN.id}`)
      .setValue('22222222-2222-4222-8222-222222222222')
    // jsdom does not submit a form from a button click, so submit the form itself —
    // which is what the browser would do through the same `@submit.prevent` handler.
    await wrapper.find(`#grant-role-${ADMIN.id}`).element.form.dispatchEvent(new Event('submit'))
    await flushPromises()

    const post = api.mock.calls.find(([, options]) => options?.method === 'POST')
    expect(post[1].body).toEqual({
      roleCode: 'programme_reviewer',
      programmeId: '22222222-2222-4222-8222-222222222222',
    })
  })

  it('omits the programme id when the grant is not programme-specific', async () => {
    const wrapper = await openDetail()
    await wrapper.find(`#grant-role-${ADMIN.id}`).setValue('programme_reviewer')
    await wrapper.find(`#grant-role-${ADMIN.id}`).element.form.dispatchEvent(new Event('submit'))
    await flushPromises()

    const post = api.mock.calls.find(([, options]) => options?.method === 'POST')
    expect(post[1].body).toEqual({ roleCode: 'programme_reviewer' })
  })

  it('says so when the programme list cannot be loaded', async () => {
    api.mockImplementation(async (path) => {
      if (path.startsWith('/v1/programmes?')) throw new Error('the API is unreachable')
      if (path.startsWith('/v1/admin/identity/admins?')) return { items: [ADMIN], nextCursor: null }
      if (path === '/v1/admin/identity/roles') return { items: [] }
      if (path.endsWith('/scopes')) return { scopes: [], roles: [] }
      if (path.endsWith('/sessions')) return { items: [] }
      throw new Error(`unexpected request: ${path}`)
    })

    const wrapper = await openDetail()
    expect(wrapper.text()).toContain('A programme-scoped grant cannot be made until the list loads.')
  })

  it('surfaces an administrator with no second factor as a banner', async () => {
    // A4's first acceptance criterion, UI half: the row says `blocked`, and the page says
    // so above the table. Finding this out from a support ticket is the failure it prevents.
    const blockedAdmin = { ...ADMIN, id: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', displayName: 'No Factor', email: 'nofactor@example.org', mfa: 'not_enrolled', state: 'blocked' }
    api.mockImplementation(async (path) => {
      if (path.startsWith('/v1/admin/identity/admins?')) return { items: [ADMIN, blockedAdmin], nextCursor: null }
      if (path === '/v1/admin/identity/roles') return { items: [] }
      if (path.startsWith('/v1/programmes?')) return { items: [], nextCursor: null }
      throw new Error(`unexpected request: ${path}`)
    })

    const wrapper = mount(Admins)
    await flushPromises()

    const text = wrapper.text()
    expect(text).toContain('1 administrator cannot sign in')
    expect(text).toContain('nofactor@example.org')
    expect(text).toContain('no second factor is enrolled')
  })
})
