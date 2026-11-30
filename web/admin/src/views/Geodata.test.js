// The Geodata screen, driven through its interface with the API doubled.
//
// The behaviours worth holding are the review ones: publication is refused until every
// proposed match is decided, a merge names the entity, and the screen says how many
// decisions are outstanding rather than letting the 409 explain it. The byte upload is not
// exercised here — it is a browser-to-S3 path whose contract is tested in `geodata`'s own
// suite, and mocking `crypto.subtle` would test the mock.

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

import { api } from '../api.js'
import Geodata from './Geodata.vue'

const SOURCE = {
  id: '11111111-1111-4111-8111-111111111111',
  name: 'Protected Planet',
  adapter: 'GOVERNMENT_GIS',
  defaultFormat: 'geojson',
  licence: 'CC-BY-4.0',
  attribution: 'UNEP-WCMC',
}

const RUN = {
  id: '22222222-2222-4222-8222-222222222222',
  sourceId: SOURCE.id,
  programmeId: '33333333-3333-4333-8333-333333333333',
  snapshotId: '44444444-4444-4444-8444-444444444444',
  stage: 'conflate',
  status: 'review',
  counts: { total: 2, valid: 2, invalid: 0, merged: 0, new: 1 },
  startedAt: '2026-11-30T08:00:00Z',
  finishedAt: null,
}

const CANDIDATE = {
  id: '55555555-5555-4555-8555-555555555555',
  sourceFeatureId: 'feat-0',
  state: 'valid',
  rejectReason: null,
  name: 'Summit 0',
}

const MATCH = {
  id: '66666666-6666-4666-8666-666666666666',
  candidateId: CANDIDATE.id,
  entityId: '77777777-7777-4777-8777-777777777777',
  score: 0.93,
  resolution: 'unresolved',
  reason: { nameSimilarity: 0.97, centroidDistanceMetres: 40, typeAgrees: true },
}

let conflations

beforeEach(() => {
  conflations = [MATCH]
  api.mockReset()
  api.mockImplementation(async (path, options = {}) => {
    if (path.startsWith('/v1/admin/sources?')) return { items: [SOURCE], nextCursor: null }
    if (path.startsWith('/v1/imports?')) return { items: [RUN], nextCursor: null }
    if (path.startsWith('/v1/programmes?')) return { items: [], nextCursor: null }
    if (path === `/v1/imports/${RUN.id}`) return RUN
    if (path.includes('/candidates')) return { items: [CANDIDATE], nextCursor: null }
    if (path.includes('/errors')) return { items: [], nextCursor: null }
    if (path.includes('/conflations') && path.endsWith('/resolve')) {
      conflations = conflations.map((row) => ({ ...row, resolution: options.body.resolution }))
      return { ...MATCH, resolution: options.body.resolution }
    }
    if (path.includes('/conflations')) return { items: conflations, nextCursor: null }
    if (path.endsWith('/publish')) return RUN
    if (path === '/v1/admin/sources' && options.method === 'POST') return SOURCE
    throw new Error(`unexpected request: ${options.method ?? 'GET'} ${path}`)
  })
})

async function mountAndOpenRun() {
  const wrapper = mount(Geodata)
  await flushPromises()
  await wrapper.findAll('button').find((button) => button.text() === 'Review').trigger('click')
  await flushPromises()
  return wrapper
}

describe('Geodata', () => {
  it('lists the sources and the runs', async () => {
    const wrapper = mount(Geodata)
    await flushPromises()
    expect(wrapper.text()).toContain('Protected Planet')
    expect(wrapper.text()).toContain('review')
    expect(wrapper.text()).toContain('2 total')
  })

  it('refuses to publish while a proposed match is undecided, and says how many', async () => {
    const wrapper = await mountAndOpenRun()
    const publish = wrapper.findAll('button').find((button) => button.text() === 'Publish the run')
    expect(publish.attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('1 proposed match')
  })

  it('resolves a match with merge, naming the entity', async () => {
    const wrapper = await mountAndOpenRun()
    await wrapper.findAll('button').find((button) => button.text() === 'Matches (1 open)').trigger('click')
    await wrapper.findAll('button').find((button) => button.text() === 'Merge').trigger('click')
    await flushPromises()

    const post = api.mock.calls.find(([path]) => path.endsWith('/resolve'))
    expect(post[1].body).toEqual({ resolution: 'merge', entityId: MATCH.entityId })
  })

  it('enables publication once nothing is undecided', async () => {
    conflations = [{ ...MATCH, resolution: 'new' }]
    const wrapper = await mountAndOpenRun()
    const publish = wrapper.findAll('button').find((button) => button.text() === 'Publish the run')
    expect(publish.attributes('disabled')).toBeUndefined()
  })

  it('creates a source with the licence and the credit line', async () => {
    const wrapper = mount(Geodata)
    await flushPromises()
    await wrapper.findAll('button').find((button) => button.text() === 'New source').trigger('click')
    await wrapper.find('#src-name').setValue('Protected Planet')
    await wrapper.find('#src-licence').setValue('CC-BY-4.0')
    await wrapper.find('#src-attribution').setValue('UNEP-WCMC')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    const post = api.mock.calls.find(([, options]) => options?.method === 'POST')
    expect(post[1].body).toEqual({
      name: 'Protected Planet',
      adapter: 'GOVERNMENT_GIS',
      defaultFormat: 'geojson',
      licence: 'CC-BY-4.0',
      attribution: 'UNEP-WCMC',
    })
  })
})
