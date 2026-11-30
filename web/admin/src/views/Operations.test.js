// The Operations screen, driven through its interface with the two APIs doubled.
//
// The properties worth holding are the ones an operations screen exists for: every figure is
// a row from a response, a notice names what needs attention, and one service being down
// does not blank the other half.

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
import Operations from './Operations.vue'

const CORE = {
  service: 'core',
  generatedAt: '2026-11-30T12:00:00Z',
  outbox: { unpublished: 0, oldestAgeSeconds: null },
  jobs: [{ kind: 'notification.send', queued: 1, leased: 0, done: 12, dead: 0 }],
  deadLetters: { count: 0, recent: [] },
  domain: {
    accounts: { total: 130, active: 121, pending: 7, closed: 2 },
    callsigns: { awaitingVerification: 4, oldestAgeSeconds: 3600 },
    notifications: { queued: 1, sent: 12, failed: 0, dead: 0 },
    suppressions: 1,
    programmes: { draft: 2, active: 3, archived: 1 },
    securityEvents: [
      { type: 'auth.login_failed', count: 40 },
      { type: 'auth.session_issued', count: 120 },
    ],
  },
}

const GEODATA = {
  service: 'geodata',
  generatedAt: '2026-11-30T12:00:01Z',
  outbox: { unpublished: 2, oldestAgeSeconds: 120 },
  jobs: [{ kind: 'import.preprocess', queued: 0, leased: 0, done: 3, dead: 1 }],
  deadLetters: {
    count: 1,
    recent: [
      {
        id: '11111111-1111-4111-8111-111111111111',
        sourceTable: 'ops.job',
        refId: '22222222-2222-4222-8222-222222222222',
        reason: 'the job exhausted its attempts: storage refused',
        createdAt: '2026-11-30T11:40:00Z',
      },
    ],
  },
  domain: {
    runs: { active: 1, byStatus: { review: 2, published: 1 } },
    candidates: { awaitingReview: 24, oldestAgeSeconds: 3600 },
    conflations: { unresolved: 3 },
    entities: { published: 812, retired: 4, draft: 0, inReview: 0 },
    recentRuns: [
      {
        id: '33333333-3333-4333-8333-333333333333',
        programmeId: '44444444-4444-4444-8444-444444444444',
        status: 'review',
        stage: 'conflate',
        counts: { total: 27, valid: 24, invalid: 3 },
        createdAt: '2026-11-30T11:30:00Z',
      },
    ],
  },
}

beforeEach(() => {
  api.mockReset()
  api.mockImplementation(async (path) => {
    if (path === '/v1/admin/operations') return CORE
    if (path === '/v1/admin/catalogue/operations') return GEODATA
    throw new Error(`unexpected request: ${path}`)
  })
})

async function mountScreen() {
  const wrapper = mount(Operations, { global: { stubs: { RouterLink: true } } })
  await flushPromises()
  return wrapper
}

describe('Operations', () => {
  it('shows the four figures, each from a response', async () => {
    const wrapper = await mountScreen()
    const kpis = wrapper.findAll('.kpi').map((kpi) => kpi.text())
    expect(kpis[0]).toContain('Imports in flight')
    expect(kpis[0]).toContain('1')
    expect(kpis[1]).toContain('Candidates awaiting review')
    expect(kpis[1]).toContain('24')
    // One dead job in geodata, no failed runs.
    expect(kpis[2]).toContain('1')
    expect(kpis[2]).toContain('1 dead job')
    expect(kpis[3]).toContain('Active participants')
    expect(kpis[3]).toContain('121')
  })

  it('names a dead letter rather than only counting it', async () => {
    const wrapper = await mountScreen()
    const text = wrapper.text()
    expect(text).toContain('a dead letter in ops.job')
    expect(text).toContain('storage refused')
  })

  it('warns about undecided matches, because they block publication', async () => {
    const wrapper = await mountScreen()
    expect(wrapper.text()).toContain('3 proposed matches undecided')
  })

  it('does not invent a notice when nothing is wrong', async () => {
    api.mockImplementation(async (path) => {
      if (path === '/v1/admin/operations') return CORE
      if (path === '/v1/admin/catalogue/operations') {
        return {
          ...GEODATA,
          jobs: [{ kind: 'import.preprocess', queued: 0, leased: 0, done: 3, dead: 0 }],
          deadLetters: { count: 0, recent: [] },
          outbox: { unpublished: 0, oldestAgeSeconds: null },
          domain: { ...GEODATA.domain, conflations: { unresolved: 0 }, candidates: { awaitingReview: 0, oldestAgeSeconds: null } },
        }
      }
      throw new Error(`unexpected request: ${path}`)
    })
    const wrapper = await mountScreen()
    expect(wrapper.text()).toContain('Nothing to report')
  })

  it('keeps the other half when one service fails', async () => {
    api.mockImplementation(async (path) => {
      if (path === '/v1/admin/operations') throw new Error('the API is unreachable')
      if (path === '/v1/admin/catalogue/operations') return GEODATA
      throw new Error(`unexpected request: ${path}`)
    })
    const wrapper = await mountScreen()

    expect(wrapper.text()).toContain('core: the API is unreachable')
    // Geodata's figures still render: the screen is a merge, not a chain.
    expect(wrapper.text()).toContain('Candidates awaiting review')
    expect(wrapper.text()).toContain('24')
    expect(wrapper.text()).toContain('a dead letter in ops.job')
  })

  it('says a 403 is about the scope, not about the service being down', async () => {
    api.mockImplementation(async (path) => {
      if (path === '/v1/admin/operations') {
        throw new ApiError(403, { detail: 'This route requires the audit.read scope.' })
      }
      if (path === '/v1/admin/catalogue/operations') return GEODATA
      throw new Error(`unexpected request: ${path}`)
    })
    const wrapper = await mountScreen()
    expect(wrapper.text()).toContain('it does not hold audit.read')
  })

  it('labels each queue row with the service that owns it', async () => {
    const wrapper = await mountScreen()
    const text = wrapper.text()
    expect(text).toContain('notification.send')
    expect(text).toContain('import.preprocess')
    expect(text).toContain('geodata')
  })
})
