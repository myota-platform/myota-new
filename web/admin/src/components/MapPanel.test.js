import { beforeEach, describe, expect, it, vi } from 'vitest'
import { mount } from '@vue/test-utils'

// Leaflet owns the DOM and wants a real layout; jsdom has neither. The fake below keeps the
// parts this component actually calls, and — importantly — returns a real element for
// `marker.getElement()`, so the test exercises the button wiring that a keyboard depends on
// rather than a mock of it.
const fake = vi.hoisted(() => {
  const created = { markers: [], lines: [], layerGroups: 0, removed: 0, container: null }

  const makeMap = (container) => ({
    container,
    on: vi.fn(),
    remove: vi.fn(() => {
      created.removed += 1
    }),
    setView: vi.fn(),
    panTo: vi.fn(),
    fitBounds: vi.fn(),
    getBounds: () => ({ toBBoxString: () => '-9,36,-3,43' }),
    getZoom: () => 6,
  })

  return { created, makeMap }
})

vi.mock('leaflet', () => {
  const L = {
    map: (element, options) => {
      fake.created.container = element
      return { ...fake.makeMap(element), options }
    },
    tileLayer: () => ({ addTo: () => ({}) }),
    control: { zoom: () => ({ addTo: () => ({}) }) },
    layerGroup: () => {
      fake.created.layerGroups += 1
      return { addTo: () => ({ clearLayers: () => {} }), clearLayers: () => {} }
    },
    divIcon: (options) => options,
    marker: (_position, options) => {
      const element = document.createElement('div')
      element.className = 'pin-wrap'
      element.innerHTML = options.icon.html
      const marker = {
        _position,
        getElement: () => element,
        setLatLng: vi.fn(),
        setIcon: vi.fn(),
        remove: vi.fn(),
        getLatLng: () => _position,
        // Real Leaflet inserts the icon into the map's marker pane; the fake inserts it into
        // the component's container so the test can find it with `wrapper.findAll`.
        addTo: () => {
          fake.created.container?.appendChild(element)
          return marker
        },
      }
      fake.created.markers.push(marker)
      return marker
    },
    polyline: (coordinates) => {
      fake.created.lines.push(coordinates)
      return { addTo: () => ({}) }
    },
    latLngBounds: () => ({ pad: () => ({}) }),
  }
  return { default: L, ...L }
})

// The component imports Leaflet's CSS, which Vite handles and Vitest does not need to resolve.
vi.mock('leaflet/dist/leaflet.css', () => ({}))

const MapPanel = (await import('./MapPanel.vue')).default

const CANDIDATES = [
  {
    id: 'c1',
    name: 'Puerto de las Palomas',
    state: 'valid',
    centroid: { type: 'Point', coordinates: [-5.4, 36.7] },
  },
  {
    id: 'c2',
    name: 'Faro de Trafalgar',
    state: 'duplicate',
    centroid: { type: 'Point', coordinates: [-6.03, 36.18] },
  },
]

beforeEach(() => {
  fake.created.markers.length = 0
  fake.created.lines.length = 0
})

describe('the review map', () => {
  it('draws one marker per candidate, as a button a keyboard can reach', () => {
    const wrapper = mount(MapPanel, { props: { candidates: CANDIDATES } })
    const buttons = wrapper.findAll('.leaflet-pin')
    expect(buttons).toHaveLength(2)
    // A `divIcon` containing a real button is the whole accessibility argument: Leaflet's own
    // marker is a div, and a div is not in the tab order.
    expect(buttons[0].element.tagName).toBe('BUTTON')
    expect(buttons[0].attributes('data-candidate')).toBe('c1')
    expect(buttons[0].attributes('aria-label')).toContain('Puerto de las Palomas')
  })

  it('colours a duplicate differently, so the legend means something', () => {
    const wrapper = mount(MapPanel, { props: { candidates: CANDIDATES } })
    const classes = wrapper.findAll('.leaflet-pin').map((button) => button.classes())
    expect(classes[0]).toContain('pin-valid')
    expect(classes[1]).toContain('pin-duplicate')
  })

  it('emits the candidate id when a pin is clicked', async () => {
    const wrapper = mount(MapPanel, { props: { candidates: CANDIDATES } })
    await wrapper.findAll('.leaflet-pin')[1].trigger('click')
    expect(wrapper.emitted('select')).toEqual([['c2']])
  })

  it('emits when the marker wrapper is clicked, not only the mark', async () => {
    // The wrapper is the 40 px target. The first version of this grew the target with a
    // `::after` overlay that sat above the button and swallowed every click; a test that only
    // clicked the button would not have noticed, so this one clicks the wrapper.
    const wrapper = mount(MapPanel, { props: { candidates: CANDIDATES } })
    await wrapper.findAll('.pin-wrap')[1].trigger('click')
    expect(wrapper.emitted('select')).toEqual([['c2']])
  })

  it('draws a line only for an unresolved match with both ends', () => {
    const wrapper = mount(MapPanel, {
      props: {
        candidates: CANDIDATES,
        conflations: [
          {
            candidateId: 'c1',
            resolution: 'unresolved',
            candidateCentroid: { coordinates: [-5.4, 36.7] },
            entityCentroid: { coordinates: [-5.41, 36.71] },
          },
          {
            candidateId: 'c2',
            resolution: 'merge',
            candidateCentroid: { coordinates: [-6.03, 36.18] },
            entityCentroid: { coordinates: [-6.03, 36.18] },
          },
        ],
      },
    })
    expect(fake.created.lines).toHaveLength(1)
    expect(fake.created.lines[0][0]).toEqual([36.7, -5.4])
    expect(wrapper.findAll('.leaflet-pin')).toHaveLength(2)
  })

  it('marks the selected pin, so the table and the map agree', async () => {
    const wrapper = mount(MapPanel, { props: { candidates: CANDIDATES, selectedId: 'c2' } })
    expect(wrapper.findAll('.leaflet-pin')[1].classes()).toContain('is-selected')
    expect(wrapper.findAll('.leaflet-pin')[0].classes()).not.toContain('is-selected')
  })
})
