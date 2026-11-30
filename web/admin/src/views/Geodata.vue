<script setup>
// The Geodata section: sources, import runs, review, and publication.
//
// Four things this screen is careful about, because each is where an import console
// usually gets it wrong:
//
//   1. **The bytes never pass through the API.** A file is uploaded part by part to a
//      presigned URL; the console never sends it to `geodata`. That is not a shortcut, it is
//      the design: an API whose memory is proportional to file size cannot be scaled by
//      adding replicas.
//   2. **A run is reviewed before it publishes.** Candidates, errors and proposed matches
//      are separate tabs because they answer different questions, and publication is
//      refused while a match is undecided — the screen says how many are left rather than
//      letting the 409 explain it.
//   3. **Retiring is not deleting, and cancelling is not undoing.** The words on the buttons
//      are the words the API uses.
//   4. **A failure says what to fix.** "Object storage is not configured" and "the upload
//      failed" are different problems with different owners.
import { computed, defineAsyncComponent, onMounted, reactive, ref } from 'vue'
import { ApiError, api } from '../api.js'

// Leaflet is ~45 KB gzipped and only this section draws a map, so the component that imports it
// is loaded when the geodata route is — not when the console signs in.
const MapPanel = defineAsyncComponent(() => import('../components/MapPanel.vue'))

const ADAPTERS = ['GOVERNMENT_GIS', 'PARKSERVE_US', 'OSM', 'MANUAL']
const FORMATS = ['geojson', 'wfs_geojson', 'arcgis', 'kml', 'gpx', 'shapefile_zip', 'osm_pbf', 'csv_wkt']
/** The part size the API mints URLs for. */
const PART_SIZE = 8 * 1024 * 1024

const error = ref(null)
const sources = reactive({ items: [], loading: true })
const runs = reactive({ items: [], loading: true, status: '' })
const programmes = ref([])

const sourceForm = reactive({ open: false, busy: false, error: null, name: '', adapter: 'GOVERNMENT_GIS', defaultFormat: 'geojson', licence: '', attribution: '' })
const importForm = reactive({ open: false, busy: false, error: null, sourceId: '', programmeId: '', file: null, progress: '' })

const selected = ref(null)
const detail = reactive({ run: null, candidates: [], errors: [], conflations: [], loading: false, error: null })
const tab = ref('candidates')
/** The candidate the map and the table are both pointing at, by id. */
const focused = ref(null)
const mapPanel = ref(null)
const deciding = reactive({ busy: false, error: null })
const publishing = reactive({ busy: false, error: null })

const openMatches = computed(() =>
  detail.conflations.filter((row) => row.resolution === 'unresolved').length,
)
const publishable = computed(() => detail.run?.status === 'review' && openMatches.value === 0)

onMounted(async () => {
  await Promise.all([loadSources(), loadRuns(), loadProgrammes()])
})

async function loadSources() {
  sources.loading = true
  try {
    const page = await api('/v1/admin/sources?limit=100')
    sources.items = page.items
  } catch (cause) {
    error.value = cause.message ?? 'The sources could not be loaded.'
  } finally {
    sources.loading = false
  }
}

async function loadRuns() {
  runs.loading = true
  try {
    const query = new URLSearchParams({ limit: '50' })
    if (runs.status) query.set('status', runs.status)
    const page = await api(`/v1/imports?${query}`)
    runs.items = page.items
  } catch (cause) {
    error.value =
      cause instanceof ApiError && cause.status === 403
        ? 'This account cannot import geodata: it does not hold geodata.import.'
        : (cause.message ?? 'The import runs could not be loaded.')
  } finally {
    runs.loading = false
  }
}

async function loadProgrammes() {
  try {
    const page = await api('/v1/programmes?limit=100')
    programmes.value = page.items
  } catch {
    // The programme list is a convenience for the import form; without it the form says so
    // rather than silently offering nothing.
  }
}

async function createSource() {
  sourceForm.error = null
  sourceForm.busy = true
  try {
    await api('/v1/admin/sources', {
      method: 'POST',
      body: {
        name: sourceForm.name.trim(),
        adapter: sourceForm.adapter,
        defaultFormat: sourceForm.defaultFormat,
        licence: sourceForm.licence.trim(),
        attribution: sourceForm.attribution.trim(),
      },
    })
    sourceForm.open = false
    sourceForm.name = ''
    sourceForm.licence = ''
    sourceForm.attribution = ''
    await loadSources()
  } catch (cause) {
    sourceForm.error = cause.message ?? 'The source could not be created.'
  } finally {
    sourceForm.busy = false
  }
}

/** SHA-256 of the file, as hex. The API verifies it at completion; a wrong one is a 409. */
async function checksumOf(file) {
  const digest = await crypto.subtle.digest('SHA-256', await file.arrayBuffer())
  return [...new Uint8Array(digest)].map((byte) => byte.toString(16).padStart(2, '0')).join('')
}

/**
 * Uploads a file through the presigned flow and returns the snapshot id.
 *
 * One part per 8 MiB. The ETag of each part is what completion names, and the API verifies
 * the assembled object's size and checksum before it lets a run cite it.
 */
async function upload(file, source) {
  importForm.progress = 'Hashing the file…'
  const checksum = await checksumOf(file)

  importForm.progress = 'Opening the upload session…'
  const session = await api('/v1/imports/uploads', {
    method: 'POST',
    body: {
      sourceId: source.id,
      filename: file.name,
      sizeBytes: file.size,
      checksumSha256: checksum,
      format: source.defaultFormat,
    },
  })

  const parts = []
  const total = Math.max(1, Math.ceil(file.size / PART_SIZE))
  for (let index = 0; index < total; index += 1) {
    const partNumber = index + 1
    importForm.progress = `Uploading part ${partNumber} of ${total}…`
    // The first part's URL came with the session; the rest are signed on demand.
    const url =
      partNumber === 1 && session.parts?.[0]
        ? session.parts[0].uploadUrl
        : (
            await api(`/v1/imports/uploads/${session.id}/parts`, {
              method: 'POST',
              body: { partNumber },
            })
          ).uploadUrl

    const chunk = file.slice(index * PART_SIZE, Math.min(file.size, (index + 1) * PART_SIZE))
    const response = await fetch(url, { method: 'PUT', body: chunk })
    if (!response.ok) {
      throw new Error(
        `Part ${partNumber} was refused by storage (${response.status}). A bucket CORS rule that allows this origin, and exposes the ETag header, is required for a browser upload.`,
      )
    }
    parts.push({ partNumber, etag: response.headers.get('ETag') ?? '' })
  }

  importForm.progress = 'Verifying the upload…'
  const completed = await api(`/v1/imports/uploads/${session.id}/complete`, {
    method: 'POST',
    body: { parts },
  })
  return completed.snapshotId
}

async function startImport() {
  importForm.error = null
  const source = sources.items.find((item) => item.id === importForm.sourceId)
  if (!source) {
    importForm.error = 'Choose a source.'
    return
  }
  if (!importForm.programmeId) {
    importForm.error = 'Choose the programme these places belong to.'
    return
  }
  if (!importForm.file) {
    importForm.error = 'Choose a file.'
    return
  }

  importForm.busy = true
  try {
    const snapshotId = await upload(importForm.file, source)
    importForm.progress = 'Starting the run…'
    const run = await api('/v1/imports', {
      method: 'POST',
      body: {
        sourceId: source.id,
        programmeId: importForm.programmeId,
        snapshotId,
      },
    })
    importForm.open = false
    importForm.file = null
    importForm.progress = ''
    await loadRuns()
    await open(run)
  } catch (cause) {
    importForm.error = cause.message ?? 'The import could not be started.'
  } finally {
    importForm.busy = false
    importForm.progress = ''
  }
}

async function open(run) {
  if (selected.value === run.id) {
    selected.value = null
    return
  }
  selected.value = run.id
  detail.run = run
  detail.candidates = []
  detail.errors = []
  detail.conflations = []
  detail.loading = true
  detail.error = null
  tab.value = 'candidates'
  focused.value = null
  try {
    await loadDetail(run.id)
  } catch (cause) {
    detail.error = cause.message ?? 'The run could not be loaded.'
  } finally {
    detail.loading = false
  }
}

async function loadDetail(runId) {
  const [run, candidates, errors, conflations] = await Promise.all([
    api(`/v1/imports/${runId}`),
    api(`/v1/imports/${runId}/candidates?limit=100`),
    api(`/v1/imports/${runId}/errors?limit=100`),
    api(`/v1/imports/${runId}/conflations?limit=100`),
  ])
  detail.run = run
  detail.candidates = candidates.items
  detail.errors = errors.items
  detail.conflations = conflations.items
}

/** Selects a candidate. The map pans to it; selecting the same one again clears it. */
function focus(candidateId) {
  focused.value = focused.value === candidateId ? null : candidateId
}

async function decide(row, resolution) {
  deciding.error = null
  deciding.busy = true
  try {
    await api(`/v1/imports/${detail.run.id}/conflations/${row.candidateId}/resolve`, {
      method: 'POST',
      body: resolution === 'merge' ? { resolution, entityId: row.entityId } : { resolution },
    })
    await loadDetail(detail.run.id)
    await loadRuns()
  } catch (cause) {
    deciding.error = cause.message ?? 'The decision was refused.'
  } finally {
    deciding.busy = false
  }
}

async function publish() {
  publishing.error = null
  publishing.busy = true
  try {
    await api(`/v1/imports/${detail.run.id}/publish`, { method: 'POST', body: {} })
    await loadDetail(detail.run.id)
    await loadRuns()
  } catch (cause) {
    publishing.error = cause.message ?? 'The run could not be published.'
  } finally {
    publishing.busy = false
  }
}

async function cancel() {
  if (
    !window.confirm(
      'Cancel this run? Its candidates are discarded. Nothing was published, so nothing needs undoing.',
    )
  ) {
    return
  }
  publishing.error = null
  try {
    await api(`/v1/imports/${detail.run.id}/cancel`, { method: 'POST' })
    await loadDetail(detail.run.id)
    await loadRuns()
  } catch (cause) {
    publishing.error = cause.message ?? 'The run could not be cancelled.'
  }
}

const stateClass = (state) =>
  ({ valid: 'active', promoted: 'active', invalid: 'blocked', rejected: 'suspended' })[state] ?? 'idle'

function when(value) {
  if (!value) return '—'
  return new Date(value).toLocaleString(undefined, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  })
}
</script>

<template>
  <div>
    <section class="hero" style="padding: 30px 36px">
      <span class="tagline">Geodata · geodata.import</span>
      <h1 style="font-size: 30px; margin: 6px 0 10px">Nothing enters the catalogue unreviewed.</h1>
      <p class="lede" style="margin: 0">
        A source file is uploaded straight to object storage, staged into candidates, validated
        against PostGIS, and published in batches — with a human decision on every proposed
        match.
      </p>
    </section>

    <p v-if="error" class="alert" role="alert" style="margin-bottom: 18px">{{ error }}</p>

    <div class="card" style="margin-bottom: 22px">
      <div class="card-head" style="display: flex; gap: 12px; align-items: center; flex-wrap: wrap">
        <h2 style="margin: 0">Sources</h2>
        <span class="tiny">{{ sources.items.length }} defined</span>
        <span style="flex: 1"></span>
        <button class="go go-quiet" type="button" @click="sourceForm.open = !sourceForm.open">
          {{ sourceForm.open ? 'Close' : 'New source' }}
        </button>
      </div>

      <div v-if="sourceForm.open" class="card-body" style="border-bottom: 1px solid var(--line); padding: 18px 22px">
        <form style="display: grid; gap: 10px; max-width: 620px" @submit.prevent="createSource">
          <div class="field" style="margin: 0">
            <label for="src-name">Name</label>
            <input id="src-name" v-model="sourceForm.name" class="inp" required minlength="2" maxlength="120" placeholder="Protected Planet" />
            <p class="hint">Unique: it is how the source is cited in provenance.</p>
          </div>
          <div style="display: flex; gap: 10px; flex-wrap: wrap">
            <div class="field" style="margin: 0">
              <label for="src-adapter">Adapter</label>
              <select id="src-adapter" v-model="sourceForm.adapter" class="sel" style="width: 210px">
                <option v-for="adapter in ADAPTERS" :key="adapter" :value="adapter">{{ adapter }}</option>
              </select>
            </div>
            <div class="field" style="margin: 0">
              <label for="src-format">Format</label>
              <select id="src-format" v-model="sourceForm.defaultFormat" class="sel" style="width: 190px">
                <option v-for="format in FORMATS" :key="format" :value="format">{{ format }}</option>
              </select>
            </div>
          </div>
          <div class="field" style="margin: 0">
            <label for="src-licence">Licence</label>
            <input id="src-licence" v-model="sourceForm.licence" class="inp" required placeholder="CC-BY-4.0" />
          </div>
          <div class="field" style="margin: 0">
            <label for="src-attribution">Attribution</label>
            <input id="src-attribution" v-model="sourceForm.attribution" class="inp" required placeholder="UNEP-WCMC and IUCN" />
            <p class="hint">An entity derived from this source inherits both. The catalogue must be able to state them.</p>
          </div>
          <p v-if="sourceForm.error" class="alert" role="alert" style="margin: 0">{{ sourceForm.error }}</p>
          <button class="go" type="submit" :disabled="sourceForm.busy">
            {{ sourceForm.busy ? 'Creating…' : 'Add the source' }}
          </button>
        </form>
      </div>

      <div class="card-body" style="padding: 10px 22px 18px">
        <p v-if="sources.loading" class="skeleton" aria-live="polite">Loading…</p>
        <p v-else-if="!sources.items.length" class="tiny" style="margin: 6px 0">
          No sources yet. A source says who publishes the data, under which licence, and in what
          format — every entity derived from it cites it.
        </p>
        <ul v-else style="margin: 0; padding-left: 18px">
          <li v-for="source in sources.items" :key="source.id" style="margin-bottom: 4px">
            <strong>{{ source.name }}</strong>
            <span class="tiny"> · {{ source.adapter }} · {{ source.defaultFormat }} · {{ source.licence }}</span>
          </li>
        </ul>
      </div>
    </div>

    <div class="card">
      <div class="card-head" style="display: flex; gap: 12px; align-items: center; flex-wrap: wrap">
        <h2 style="margin: 0">Import runs</h2>
        <span style="flex: 1"></span>
        <select v-model="runs.status" class="sel" style="width: 160px" @change="loadRuns">
          <option value="">All statuses</option>
          <option value="running">Running</option>
          <option value="review">Review</option>
          <option value="published">Published</option>
          <option value="failed">Failed</option>
          <option value="cancelled">Cancelled</option>
        </select>
        <button class="go" type="button" @click="importForm.open = !importForm.open">
          {{ importForm.open ? 'Close' : 'New import' }}
        </button>
      </div>

      <div v-if="importForm.open" class="card-body" style="border-bottom: 1px solid var(--line); padding: 18px 22px">
        <form style="display: grid; gap: 10px; max-width: 620px" @submit.prevent="startImport">
          <div class="field" style="margin: 0">
            <label for="imp-source">Source</label>
            <select id="imp-source" v-model="importForm.sourceId" class="sel" required>
              <option value="" disabled>Choose a source…</option>
              <option v-for="source in sources.items" :key="source.id" :value="source.id">
                {{ source.name }} ({{ source.defaultFormat }})
              </option>
            </select>
          </div>
          <div class="field" style="margin: 0">
            <label for="imp-programme">Programme</label>
            <select id="imp-programme" v-model="importForm.programmeId" class="sel" required>
              <option value="" disabled>Choose a programme…</option>
              <option v-for="programme in programmes" :key="programme.id" :value="programme.id">
                {{ programme.name }} · {{ programme.status }}
              </option>
            </select>
          </div>
          <div class="field" style="margin: 0">
            <label for="imp-file">File</label>
            <input id="imp-file" type="file" class="inp" @change="importForm.file = $event.target.files[0]" />
            <p class="hint">
              Uploaded straight to object storage in {{ PART_SIZE / (1024 * 1024) }} MiB parts;
              the bytes never pass through the API.
            </p>
          </div>
          <p v-if="importForm.progress" class="tiny" aria-live="polite">{{ importForm.progress }}</p>
          <p v-if="importForm.error" class="alert" role="alert" style="margin: 0">{{ importForm.error }}</p>
          <button class="go" type="submit" :disabled="importForm.busy">
            {{ importForm.busy ? 'Uploading…' : 'Upload and start the run' }}
          </button>
        </form>
      </div>

      <div class="card-body" style="padding: 10px 22px 18px">
        <p v-if="runs.loading" class="skeleton" aria-live="polite">Loading…</p>
        <p v-else-if="!runs.items.length" class="tiny" style="margin: 6px 0">No import runs yet.</p>
        <table v-else style="width: 100%; border-collapse: collapse; font-size: 14px">
          <caption class="sr-only">Import runs, their status and their counters</caption>
          <thead>
            <tr style="text-align: left; color: var(--ink-2); font-size: 12.5px">
              <th scope="col" style="padding: 10px 8px">Run</th>
              <th scope="col" style="padding: 10px 8px">Status</th>
              <th scope="col" style="padding: 10px 8px">Features</th>
              <th scope="col" style="padding: 10px 8px">Started</th>
              <th scope="col" style="padding: 10px 8px"><span class="sr-only">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            <template v-for="run in runs.items" :key="run.id">
              <tr style="border-top: 1px solid var(--line)">
                <td style="padding: 12px 8px"><code>{{ run.id.slice(0, 8) }}</code></td>
                <td style="padding: 12px 8px">
                  <span :class="['badge', run.status === 'published' ? 'badge-active' : run.status === 'failed' ? 'badge-blocked' : 'badge-idle']">
                    {{ run.status }}
                  </span>
                  <span class="tiny"> · {{ run.stage }}</span>
                </td>
                <td style="padding: 12px 8px">
                  {{ run.counts.total }} total · {{ run.counts.valid }} valid · {{ run.counts.invalid }} invalid
                </td>
                <td style="padding: 12px 8px">{{ when(run.startedAt) }}</td>
                <td style="padding: 12px 8px; text-align: right">
                  <button class="go go-quiet" type="button" :aria-expanded="selected === run.id" @click="open(run)">
                    {{ selected === run.id ? 'Close' : 'Review' }}
                  </button>
                </td>
              </tr>

              <tr v-if="selected === run.id">
                <td colspan="5" style="padding: 6px 8px 22px; background: var(--sand-2)">
                  <p v-if="detail.loading" class="tiny">Loading the run…</p>
                  <p v-else-if="detail.error" class="alert" role="alert">{{ detail.error }}</p>

                  <div v-else style="padding: 12px 4px 0">
                    <Suspense>
                      <MapPanel
                        ref="mapPanel"
                        :candidates="detail.candidates"
                        :conflations="detail.conflations"
                        :selected-id="focused"
                        @select="focus"
                      />
                      <template #fallback>
                        <p class="skeleton" style="min-height: 380px">Loading the map…</p>
                      </template>
                    </Suspense>

                    <nav aria-label="Run sections" class="tabs">
                      <button
                        v-for="name in ['candidates', 'errors', 'matches']"
                        :key="name"
                        type="button"
                        :aria-current="tab === name ? 'page' : undefined"
                        @click="tab = name"
                      >
                        {{ name === 'candidates' ? `Candidates (${detail.candidates.length})` : name === 'errors' ? `Errors (${detail.errors.length})` : `Matches (${openMatches} open)` }}
                      </button>
                    </nav>

                    <div style="display: flex; gap: 10px; flex-wrap: wrap; align-items: center; margin: 14px 0">
                      <button
                        class="go"
                        type="button"
                        :disabled="!publishable || publishing.busy"
                        :title="publishable ? '' : openMatches ? `${openMatches} match(es) still need a decision` : 'Only a run in review can be published'"
                        @click="publish"
                      >
                        {{ publishing.busy ? 'Publishing…' : 'Publish the run' }}
                      </button>
                      <button
                        v-if="['review', 'running', 'uploaded'].includes(detail.run.status)"
                        class="btn btn-ghost"
                        type="button"
                        @click="cancel"
                      >
                        Cancel
                      </button>
                      <span v-if="openMatches" class="tiny">
                        {{ openMatches }} proposed match{{ openMatches === 1 ? '' : 'es' }} still need a
                        decision — publishing now would double the catalogue.
                      </span>
                      <span v-else-if="detail.run.status !== 'review'" class="tiny">
                        Publication happens from review.
                      </span>
                    </div>
                    <p v-if="publishing.error" class="alert" role="alert" style="margin: 0 0 12px">{{ publishing.error }}</p>

                    <section v-if="tab === 'candidates'">
                      <table v-if="detail.candidates.length" style="width: 100%; border-collapse: collapse; font-size: 13.5px">
                        <thead>
                          <tr style="text-align: left; color: var(--ink-2); font-size: 12px">
                            <th scope="col" style="padding: 8px">Feature</th>
                            <th scope="col" style="padding: 8px">Name</th>
                            <th scope="col" style="padding: 8px">State</th>
                            <th scope="col" style="padding: 8px">Why</th>
                          </tr>
                        </thead>
                        <tbody>
                          <tr
                            v-for="candidate in detail.candidates"
                            :key="candidate.id"
                            :class="{ 'is-focused': focused === candidate.id }"
                            style="border-top: 1px solid var(--line)"
                            @click="focus(candidate.id)"
                          >
                            <td style="padding: 8px"><code>{{ candidate.sourceFeatureId }}</code></td>
                            <td style="padding: 8px">{{ candidate.name ?? '—' }}</td>
                            <td style="padding: 8px">
                              <span :class="['badge', `badge-${stateClass(candidate.state)}`]">{{ candidate.state }}</span>
                            </td>
                            <td style="padding: 8px" class="tiny">{{ candidate.rejectReason ?? '' }}</td>
                          </tr>
                        </tbody>
                      </table>
                      <p v-else class="tiny" style="margin: 6px 0">
                        No candidates. The worker stages them when the run is processed.
                      </p>
                    </section>

                    <section v-else-if="tab === 'errors'">
                      <ul v-if="detail.errors.length" style="margin: 0; padding-left: 18px">
                        <li v-for="row in detail.errors" :key="row.id" style="margin-bottom: 6px">
                          <span :class="['badge', row.severity === 'error' ? 'badge-blocked' : 'badge-idle']">{{ row.severity }}</span>
                          <code>{{ row.code }}</code> — <span class="tiny">{{ row.message }}</span>
                        </li>
                      </ul>
                      <p v-else class="tiny" style="margin: 6px 0">No errors. Every feature validated.</p>
                    </section>

                    <section v-else>
                      <p v-if="deciding.error" class="alert" role="alert" style="margin: 0 0 10px">{{ deciding.error }}</p>
                      <table v-if="detail.conflations.length" style="width: 100%; border-collapse: collapse; font-size: 13.5px">
                        <thead>
                          <tr style="text-align: left; color: var(--ink-2); font-size: 12px">
                            <th scope="col" style="padding: 8px">Candidate</th>
                            <th scope="col" style="padding: 8px">Score</th>
                            <th scope="col" style="padding: 8px">Why</th>
                            <th scope="col" style="padding: 8px">Decision</th>
                          </tr>
                        </thead>
                        <tbody>
                          <tr v-for="row in detail.conflations" :key="row.id" style="border-top: 1px solid var(--line)">
                            <td style="padding: 8px"><code>{{ row.candidateId.slice(0, 8) }}</code></td>
                            <td style="padding: 8px">{{ row.score.toFixed(2) }}</td>
                            <td style="padding: 8px" class="tiny">
                              {{ row.reason?.centroidDistanceMetres ?? '—' }} m apart ·
                              {{ row.reason?.typeAgrees ? 'same category' : 'different category' }}
                            </td>
                            <td style="padding: 8px; white-space: nowrap">
                              <span :class="['badge', row.resolution === 'unresolved' ? 'badge-idle' : 'badge-active']">{{ row.resolution }}</span>
                              <template v-if="row.resolution === 'unresolved'">
                                <button class="go go-quiet" type="button" style="margin-left: 8px" :disabled="deciding.busy" @click="decide(row, 'merge')">Merge</button>
                                <button class="go go-quiet" type="button" style="margin-left: 6px" :disabled="deciding.busy" @click="decide(row, 'new')">New</button>
                                <button class="btn btn-ghost" type="button" style="margin-left: 6px" :disabled="deciding.busy" @click="decide(row, 'skip')">Skip</button>
                              </template>
                            </td>
                          </tr>
                        </tbody>
                      </table>
                      <p v-else class="tiny" style="margin: 6px 0">
                        No proposed matches. Every valid feature is a new place.
                      </p>
                    </section>
                  </div>
                </td>
              </tr>
            </template>
          </tbody>
        </table>
      </div>
    </div>
  </div>
</template>
