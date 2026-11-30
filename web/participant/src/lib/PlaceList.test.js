import { describe, expect, it } from 'vitest'
import { mount, unmount } from 'svelte'

import PlaceList from '../lib/PlaceList.svelte'

const PLACES = [
  {
    id: '8f3c1e00-0000-4000-8000-000000000001',
    name: 'Sierra de Grazalema',
    slug: 'sierra-de-grazalema',
    entityTypeCode: 'park',
    status: 'published',
    underReview: false,
    revision: 3,
    updatedAt: '2026-11-20T14:31:00Z',
    centroid: { type: 'Point', coordinates: [-5.37, 36.76] },
  },
  {
    id: '8f3c1e00-0000-4000-8000-000000000002',
    name: 'Dudosa',
    slug: 'dudosa',
    entityTypeCode: 'summit',
    status: 'published',
    underReview: true,
    revision: 1,
    updatedAt: '2026-11-21T09:00:00Z',
    centroid: { type: 'Point', coordinates: [-5.0, 36.0] },
  },
]

function render(items) {
  const target = document.createElement('div')
  document.body.appendChild(target)
  const app = mount(PlaceList, { target, props: { items } })
  const text = target.textContent
  const html = target.innerHTML
  unmount(app)
  target.remove()
  return { text, html }
}

describe('the place list', () => {
  it('names each place and links to it', () => {
    const { html, text } = render(PLACES)
    expect(text).toContain('Sierra de Grazalema')
    expect(html).toContain(`href="/place/${PLACES[0].id}"`)
  })

  it('draws a questioned record differently from an eligible one', () => {
    // P4's acceptance, as markup: "under review" is a distinct class, not a sentence buried in
    // the same chip as everything else.
    const { html, text } = render(PLACES)
    expect(text).toContain('Under review')
    expect(html).toContain('chip alert')
    expect(html).toContain('chip hot')
  })

  it('states the coordinates, so the list is usable without the map', () => {
    const { text } = render(PLACES)
    expect(text).toContain('36.7600° N, 5.3700° W')
  })

  it('renders an empty list as nothing rather than a broken row', () => {
    const { html } = render([])
    expect(html).toContain('<ul')
    expect(html).not.toContain('<li')
  })
})
