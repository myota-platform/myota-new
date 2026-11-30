// The category vocabulary, as the console reads it.
//
// One source: `GET /v1/admin/categories`. Before A9 the console carried a starter list in
// `categories.js` and merged it with whatever codes a loaded programme happened to use —
// a seam that let two screens disagree about what a category was called, and let a
// retired code reappear the moment a programme still holding it was opened.
//
// The hook is per screen rather than a module-level cache: two screens loading the
// catalogue once each is two cheap requests, and a shared cache is state that outlives the
// question it answered. `active` is what a picker may offer — a retired code still renders
// on the programmes that keep it, but no new programme may accept one.

import { computed, ref } from 'vue'
import { api } from './api.js'

/**
 * Loads the catalogue.
 *
 * Returns `{ items, active, error, loading, load }`, where `items` includes retired codes
 * (the screen shows them) and `active` is what a programme may choose.
 */
export function useCategories() {
  const items = ref([])
  const error = ref(null)
  const loading = ref(false)

  const active = computed(() => items.value.filter((entry) => entry.status === 'active'))

  /** Loads every code, retired included. */
  async function load() {
    loading.value = true
    error.value = null
    try {
      const page = await api('/v1/admin/categories?limit=200')
      items.value = page.items ?? []
    } catch (cause) {
      error.value = cause.message ?? 'The category catalogue could not be loaded.'
    } finally {
      loading.value = false
    }
  }

  return { items, active, error, loading, load }
}

/**
 * The geometry types a category may accept, in the order the picker shows them.
 *
 * The same closed set the service validates against. A UI that invents a seventh name
 * would be an option that can never be saved.
 */
export const GEOMETRY_TYPES = Object.freeze([
  'Point',
  'LineString',
  'Polygon',
  'MultiPoint',
  'MultiLineString',
  'MultiPolygon',
])
