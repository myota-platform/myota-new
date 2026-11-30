import { describe, expect, it, vi } from 'vitest'
import { mount, tick, unmount } from 'svelte'

// Leaflet owns the DOM and wants a layout jsdom does not have. The fake keeps the calls this
// component makes and — the part that matters — returns a real element for `getElement()`, so
// the test exercises the button wiring a keyboard depends on rather than a mock of it.
const fake = vi.hoisted(() => {
  const created = { markers: [], container: null }
  return {
    created,
    map: (element) => {
      created.container = element
      return {
        on: (event, handler) => {
          if (event === 'moveend') created.moveHandler = handler
        },
        remove: () => {},
        getBounds: () => ({ toBBoxString: () => '-9,36,-3,43' }),
        getZoom: () => 6,
        setView: vi.fn(),
        flyTo: vi.fn(),
        fitBounds: vi.fn(),
      }
    },
  }
})

vi.mock('leaflet', () => {
  const L = {
    map: (element) => fake.map(element),
    tileLayer: () => ({ addTo: () => ({}) }),
    control: { zoom: () => ({ addTo: () => ({}) }) },
    divIcon: (options) => options,
    marker: (_position, options) => {
      const element = document.createElement('div')
      // Real Leaflet puts the `divIcon`'s `className` on the wrapper and drops the html inside
      // it. The fake does the same, because the component's click listener is attached to this
      // element and the test has to be able to find it as `.pin-wrap`.
      element.className = options.icon.className
      element.innerHTML = options.icon.html
      const marker = {
        setLatLng: vi.fn(),
        setIcon: vi.fn(),
        remove: vi.fn(),
        getElement: () => element,
        addTo: () => {
          fake.created.container?.appendChild(element)
          fake.created.markers.push(marker)
          return marker
        },
      }
      return marker
    },
    latLngBounds: () => ({ pad: () => ({}) }),
  }
  return { default: L, ...L }
})

vi.mock('leaflet/dist/leaflet.css', () => ({}))

const MapCanvas = (await import('./MapCanvas.svelte')).default

const PLACES = [
  {
    id: 'p1',
    name: 'Puerto de las Palomas',
    entityTypeCode: 'summit',
    underReview: false,
    centroid: { type: 'Point', coordinates: [-5.4, 36.7] },
  },
  {
    id: 'p2',
    name: 'Dudosa',
    entityTypeCode: 'park',
    underReview: true,
    centroid: { type: 'Point', coordinates: [-5.2, 36.6] },
  },
]

async function render(props) {
  const target = document.createElement('div')
  document.body.appendChild(target)
  const app = mount(MapCanvas, { target, props })
  await tick()
  return {
    target,
    stop() {
      unmount(app)
      target.remove()
    },
  }
}

describe('the participant map canvas', () => {
  it('draws a button per place, with the place named for a screen reader', async () => {
    fake.created.markers.length = 0
    const view = await render({ places: PLACES })

    const buttons = view.target.querySelectorAll('.leaflet-pin')
    expect(buttons).toHaveLength(2)
    expect(buttons[0].tagName).toBe('BUTTON')
    expect(buttons[0].getAttribute('data-place')).toBe('p1')
    expect(buttons[0].getAttribute('aria-label')).toContain('Puerto de las Palomas')
    view.stop()
  })

  it('marks a questioned record differently, and still draws it', async () => {
    fake.created.markers.length = 0
    const view = await render({ places: PLACES })

    const buttons = [...view.target.querySelectorAll('.leaflet-pin')]
    expect(buttons[0].classList.contains('warn')).toBe(false)
    expect(buttons[1].classList.contains('warn')).toBe(true)
    view.stop()
  })

  it('reports the initial viewport once, so the screen never guesses it', async () => {
    const onbounds = vi.fn()
    const view = await render({ places: [], onbounds })
    expect(onbounds).toHaveBeenCalledWith('-9,36,-3,43')
    view.stop()
  })

  it('calls onselect with the place when a pin is clicked', async () => {
    fake.created.markers.length = 0
    const onselect = vi.fn()
    const view = await render({ places: PLACES, onselect })

    // `click()` dispatches a bubbling event, which is what a real click does: the listener is on
    // the marker wrapper, and a click on the button must reach it. A test that dispatched a
    // non-bubbling event on the button would pass against a listener that no longer exists —
    // which is exactly the bug this replaced: an overlay swallowed the click and the pin looked
    // pressable and did nothing.
    view.target.querySelector('[data-place="p2"]').click()
    expect(onselect).toHaveBeenCalledTimes(1)
    expect(onselect.mock.calls[0][0].id).toBe('p2')
    view.stop()
  })

  it('selects when the wrapper is clicked, not only the mark', async () => {
    // The wrapper is the 40 px target; a fingertip landing beside the 17 px pin must still pick
    // the place.
    fake.created.markers.length = 0
    const onselect = vi.fn()
    const view = await render({ places: PLACES, onselect })

    view.target.querySelector('.pin-wrap').click()
    expect(onselect).toHaveBeenCalledTimes(1)
    view.stop()
  })

  it('skips a place with no coordinates instead of drawing it at zero', async () => {
    // A missing centroid is not the Gulf of Guinea; a pin at 0,0 is a lie a map tells quietly.
    fake.created.markers.length = 0
    const view = await render({ places: [{ id: 'p3', name: 'Nowhere' }] })
    expect(view.target.querySelectorAll('.leaflet-pin')).toHaveLength(0)
    view.stop()
  })
})
