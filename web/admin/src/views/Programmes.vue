<script setup>
// The Programmes section: what a programme accepts, what it says, and the rules it is
// evaluated under.
//
// Three shapes, because they have three different lifetimes:
//
//   * the **programme** — draft, active, archived. One transition each, and archiving is
//     final by design: an activation cites the programme as it was.
//   * **content** — rules, about and FAQ documents. Publishing one supersedes the previous
//     live document of the same kind and language; the old one stays as a draft.
//   * **policy** — a draft, reviewed and approved, then published into an immutable
//     version. The screen says plainly that a published version cannot be edited, because
//     a reviewer who expects an edit button will otherwise look for one.
//
// Freshness prompts appear only where the API asks for them: publishing and archiving.
import { computed, onMounted, reactive, ref } from 'vue'
import { ApiError, api } from '../api.js'
import CategoryPicker from '../components/CategoryPicker.vue'
import ReauthDialog from '../components/ReauthDialog.vue'
import RuleComposer from '../components/RuleComposer.vue'
import { cloneJson, composeItems, composedItems, describeRule } from '../programmeRules.js'
import { useCategories } from '../useCategories.js'
import { useReauth } from '../useReauth.js'

const loading = ref(true)
const error = ref(null)
const programmes = ref([])
const statusFilter = ref('')

const selected = ref(null)
const detail = reactive({
  programme: null,
  content: [],
  drafts: [],
  loading: false,
  error: null,
})
const tab = ref('overview')

const reauth = useReauth()

/** The new-programme form. */
const creating = reactive({ open: false, busy: false, error: null, slug: '', name: '', defaultEntityType: '', entityTypes: [] })

/** The catalogue: the one place a category code means something. */
const catalogue = useCategories()
/** What a programme may choose — active codes only; a retired one is history. */
const vocabulary = computed(() => catalogue.active.value)

/** Changing a live programme's category set. */
const categories = reactive({ busy: false, error: null })

/** The new-content form. */
const contentForm = reactive({ open: false, busy: false, error: null, kind: 'rules', locale: 'en', bodyMarkdown: '' })

/** The new-draft form, with the rules as JSON. */
const draftForm = reactive({ open: false, busy: false, error: null, draftId: null, items: [] })

/** The rule catalogue. A draft cannot be composed without it, so a failure is surfaced. */
const rules = reactive({ items: [], loading: true, error: null })

/** A rejection's reason, which is recorded. */
const rejection = reactive({ draftId: null, reason: '', busy: false, error: null })

const acceptedCategories = computed(() => detail.programme?.entityTypes ?? [])

/** The category a programme falls back to. It cannot be removed while it is the default. */
const defaultCategoryCode = computed(() => detail.programme?.defaultEntityType ?? '')

async function load() {
  loading.value = true
  error.value = null
  try {
    const query = new URLSearchParams({ limit: '100' })
    if (statusFilter.value) query.set('status', statusFilter.value)
    const page = await api(`/v1/programmes?${query}`)
    programmes.value = page.items
  } catch (cause) {
    error.value =
      cause instanceof ApiError && cause.status === 403
        ? 'This account cannot define programmes: it does not hold programmes.manage.'
        : (cause.message ?? 'The list could not be loaded.')
  } finally {
    loading.value = false
  }
}

async function open(programme) {
  if (selected.value === programme.id) {
    selected.value = null
    return
  }
  selected.value = programme.id
  await loadDetail(programme, { resetTab: true })
}

/**
 * Loads the panel for one programme.
 *
 * `resetTab` is false for a reload after a change: publishing a policy from the Rules tab
 * should leave the reader on the Rules tab, not throw them back to the overview.
 */
async function loadDetail(programme, { resetTab }) {
  detail.programme = programme
  detail.content = []
  detail.drafts = []
  detail.error = null
  detail.loading = true
  if (resetTab) tab.value = 'overview'
  try {
    const [content, drafts] = await Promise.all([
      api(`/v1/programmes/${programme.slug}/content`),
      api(`/v1/admin/programmes/${programme.id}/policy-drafts?limit=50`),
    ])
    detail.content = content.items
    detail.drafts = drafts.items
  } catch (cause) {
    detail.error = cause.message ?? 'The programme could not be loaded.'
  } finally {
    detail.loading = false
  }
}

/**
 * Reloads the list and the open panel, keeping it open.
 *
 * The first version called `open(programme)`, which is a *toggle*: every change after a
 * publish or an archive closed the panel the operator was working in. Order matters too —
 * the list is refreshed first, so the panel is built from the programme as it now is.
 */
async function reloadSelected() {
  if (!selected.value) return
  await load()
  const programme = programmes.value.find((item) => item.id === selected.value)
  if (programme) await loadDetail(programme, { resetTab: false })
  else selected.value = null
}

/** Only the fields the endpoint takes: the label is the catalogue's, not the client's. */
function entityTypesOf(categories) {
  return categories.map((entry) => ({
    code: entry.code,
    ...(entry.geometryPolicy ? { geometryPolicy: entry.geometryPolicy } : {}),
  }))
}

/** Keeps the default inside the set: removing it from the create form falls back to the first. */
function chooseCategories(next) {
  creating.entityTypes = next
  if (!next.some((entry) => entry.code === creating.defaultEntityType)) {
    creating.defaultEntityType = next[0]?.code ?? ''
  }
}

async function createProgramme() {
  creating.error = null
  const entityTypes = entityTypesOf(creating.entityTypes)
  if (!entityTypes.length) {
    creating.error = 'Choose at least one category.'
    return
  }
  creating.busy = true
  try {
    const programme = await api('/v1/admin/programmes', {
      method: 'POST',
      body: {
        slug: creating.slug.trim(),
        name: creating.name.trim(),
        defaultEntityType: creating.defaultEntityType || entityTypes[0].code,
        entityTypes,
      },
    })
    creating.open = false
    creating.slug = ''
    creating.name = ''
    creating.defaultEntityType = ''
    creating.entityTypes = []
    await load()
    await open(programme)
  } catch (cause) {
    creating.error = cause.message ?? 'The programme could not be created.'
  } finally {
    creating.busy = false
  }
}

async function publishProgramme() {
  const programme = detail.programme
  const done = await reauth.run(
    () => api(`/v1/admin/programmes/${programme.id}/publish`, { method: 'POST' }),
    `Publishing ${programme.name}`,
  )
  if (done) await reloadSelected()
}

async function archiveProgramme() {
  const programme = detail.programme
  if (
    !window.confirm(
      `Archive ${programme.name}? It stops accepting new work and disappears from participant search. Existing activations are kept.`,
    )
  ) {
    return
  }
  const done = await reauth.run(
    () => api(`/v1/admin/programmes/${programme.id}/archive`, { method: 'POST' }),
    `Archiving ${programme.name}`,
  )
  if (done) await reloadSelected()
}

/**
 * Replaces the programme's whole category set.
 *
 * `PUT`, because the API replaces: a removed category stops being valid for new entities
 * and the remaining ones keep their own geometry policy. Everything travels on every
 * change, which is also why the picker emits the whole array rather than a delta.
 *
 * The server refuses an empty set and refuses removing the default category; the picker
 * already prevents both, and the guard here is for the case where it did not.
 */
async function replaceCategories(next) {
  categories.error = null
  if (!next.length) {
    categories.error = 'A programme needs at least one category.'
    return
  }
  categories.busy = true
  const done = await reauth.run(
    () =>
      api(`/v1/admin/programmes/${detail.programme.id}/entity-types`, {
        method: 'PUT',
        body: { entityTypes: entityTypesOf(next) },
      }),
    `Changing the categories of ${detail.programme.name}`,
  )
  categories.busy = false
  if (done) await reloadSelected()
}

/**
 * Changes which category a submission defaults to.
 *
 * Only a draft programme can: the default is part of what an issued award cites, so a live
 * programme's is frozen. The control is only drawn for a draft for that reason.
 *
 * It exists because removing the default category is refused — the programme would be left
 * with a default it no longer accepts — so without this, the refusal's advice ("choose
 * another default first") would be an instruction the screen could not carry out.
 */
async function setDefaultCategory(code) {
  if (!code || code === defaultCategoryCode.value) return
  categories.error = null
  categories.busy = true
  const done = await reauth.run(
    () =>
      api(`/v1/admin/programmes/${detail.programme.id}`, {
        method: 'PATCH',
        body: { defaultEntityType: code },
      }),
    `Making ${code} the default category of ${detail.programme.name}`,
  )
  categories.busy = false
  if (done) await reloadSelected()
}

async function createContent() {
  contentForm.error = null
  contentForm.busy = true
  try {
    await api(`/v1/admin/programmes/${detail.programme.id}/content`, {
      method: 'POST',
      body: {
        kind: contentForm.kind,
        locale: contentForm.locale.trim() || 'en',
        bodyMarkdown: contentForm.bodyMarkdown,
      },
    })
    contentForm.open = false
    contentForm.bodyMarkdown = ''
    await reloadSelected()
  } catch (cause) {
    contentForm.error = cause.message ?? 'The content could not be saved.'
  } finally {
    contentForm.busy = false
  }
}

async function publishContent(item) {
  const done = await reauth.run(
    () =>
      api(`/v1/admin/programmes/${detail.programme.id}/content/${item.id}/publish`, {
        method: 'POST',
      }),
    `Publishing the ${item.kind} document`,
  )
  if (done) await reloadSelected()
}

/**
 * Saves the composer: a new draft, or the correction of one still in `draft`.
 *
 * One function for both because the payload is the same and the difference is one word in
 * the path. The server refuses a correction once the draft is submitted — an approval has
 * to refer to the rules that were approved — so the button is only drawn for a draft.
 */
async function saveDraft() {
  draftForm.error = null
  if (!draftForm.items.length) {
    draftForm.error = 'Add at least one rule.'
    return
  }
  draftForm.busy = true
  try {
    const path = draftForm.draftId
      ? `/v1/admin/programmes/${detail.programme.id}/policy-drafts/${draftForm.draftId}`
      : `/v1/admin/programmes/${detail.programme.id}/policy-drafts`
    await api(path, {
      method: draftForm.draftId ? 'PATCH' : 'POST',
      body: { rules: composeItems(draftForm.items) },
    })
    closeDraftForm()
    await reloadSelected()
  } catch (cause) {
    draftForm.error = cause.message ?? 'The draft could not be saved.'
  } finally {
    draftForm.busy = false
  }
}

function closeDraftForm() {
  draftForm.open = false
  draftForm.draftId = null
  draftForm.items = []
  draftForm.error = null
}

/** Opens the composer on an existing draft. */
function editDraft(draft) {
  const items = composedItems(draft.rules)
  draftForm.draftId = draft.id
  draftForm.items = items ? cloneJson(items) : []
  draftForm.error = items
    ? null
    : 'This draft was written before rules were composed, so its free-form JSON cannot be edited here. Compose the rules, and saving replaces it.'
  draftForm.open = true
}

/** A draft's rules as readable lines, or `null` when it predates the catalogue. */
function draftRules(draft) {
  const items = composedItems(draft.rules)
  return items ? items.map((item) => describeRule(item, rules.items)) : null
}

async function transition(draft, action, body) {
  const done = await reauth.run(
    () =>
      api(`/v1/admin/programmes/${detail.programme.id}/policy-drafts/${draft.id}/${action}`, {
        method: 'POST',
        ...(body ? { body } : {}),
      }),
    `${action === 'publish' ? 'Publishing' : `Marking ${action}`} policy version ${draft.version}`,
  )
  if (done) {
    rejection.draftId = null
    rejection.reason = ''
    await reloadSelected()
  }
}

async function rejectDraft(draft) {
  rejection.error = null
  if (rejection.reason.trim().length < 3) {
    rejection.error = 'Give a reason: it is recorded with the rejection.'
    return
  }
  rejection.busy = true
  try {
    await transition(draft, 'reject', { reason: rejection.reason.trim() })
  } finally {
    rejection.busy = false
  }
}

const statusClass = (status) =>
  ({ active: 'active', draft: 'blocked', archived: 'suspended' })[status] ?? 'idle'

function when(value) {
  if (!value) return '—'
  const date = new Date(value)
  return date.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' })
}

async function loadRules() {
  rules.loading = true
  rules.error = null
  try {
    const body = await api('/v1/admin/programme-rules')
    rules.items = body.items
  } catch (cause) {
    rules.error = cause.message ?? 'The rule catalogue could not be loaded.'
  } finally {
    rules.loading = false
  }
}

onMounted(async () => {
  await Promise.all([load(), catalogue.load(), loadRules()])
})
</script>

<template>
  <div>
    <section class="hero" style="padding: 30px 36px">
      <span class="tagline">Programmes · programmes.manage</span>
      <h1 style="font-size: 30px; margin: 6px 0 10px">What a programme accepts, and under what rules.</h1>
      <p class="lede" style="margin: 0">
        A published policy version is immutable: it is the basis an award was evaluated
        under, so it is superseded by a new draft and never edited.
      </p>
    </section>

    <p v-if="error" class="alert" role="alert" style="margin-bottom: 18px">{{ error }}</p>
    <p v-if="reauth.state.error" class="alert" role="alert" style="margin-bottom: 18px">
      {{ reauth.state.error }}
    </p>

    <div class="card">
      <div class="card-head" style="display: flex; gap: 12px; align-items: center; flex-wrap: wrap">
        <h2 style="margin: 0">Programmes</h2>
        <span style="flex: 1"></span>
        <form style="display: flex; gap: 8px; align-items: center" @submit.prevent="load()">
          <label class="sr-only" for="pr-status">Status</label>
          <select id="pr-status" v-model="statusFilter" class="sel" style="width: 150px">
            <option value="">Active only</option>
            <option value="draft">Drafts</option>
            <option value="active">Active</option>
            <option value="archived">Archived</option>
          </select>
          <button class="go go-quiet" type="submit">Filter</button>
        </form>
        <button class="go" type="button" @click="creating.open = !creating.open">
          {{ creating.open ? 'Close' : 'New programme' }}
        </button>
      </div>

      <div v-if="creating.open" class="card-body" style="border-bottom: 1px solid var(--line); padding: 18px 22px">
        <form style="display: grid; gap: 10px; max-width: 560px" @submit.prevent="createProgramme">
          <div class="field" style="margin: 0">
            <label for="new-slug">Slug</label>
            <input id="new-slug" v-model="creating.slug" class="inp" placeholder="summits-on-the-air" required pattern="[a-z0-9]+(-[a-z0-9]+)*" />
            <p class="hint">Lowercase words joined by single hyphens. It appears in links and cannot change.</p>
          </div>
          <div class="field" style="margin: 0">
            <label for="new-name">Name</label>
            <input id="new-name" v-model="creating.name" class="inp" required minlength="2" maxlength="120" />
          </div>
          <div class="field" style="margin: 0">
            <CategoryPicker
              :model-value="creating.entityTypes"
              :available="vocabulary"
              legend="Categories the programme accepts"
              @update:model-value="chooseCategories"
            />
            <p v-if="catalogue.error.value" class="alert" role="alert" style="margin: 8px 0 0">
              {{ catalogue.error.value }} A programme cannot be created until the catalogue
              loads.
            </p>
            <p v-else-if="!vocabulary.length" class="hint">
              The catalogue has no active categories, so there is nothing to choose from yet.
            </p>
          </div>
          <div class="field" style="margin: 0">
            <label for="new-default">Default category</label>
            <select id="new-default" v-model="creating.defaultEntityType" class="sel">
              <option value="" disabled>Choose a category…</option>
              <option v-for="entry in creating.entityTypes" :key="entry.code" :value="entry.code">
                {{ entry.label }} ({{ entry.code }})
              </option>
            </select>
            <p class="hint">Which category a submission defaults to. Must be one of the chosen categories.</p>
          </div>
          <p v-if="creating.error" class="alert" role="alert" style="margin: 0">{{ creating.error }}</p>
          <button class="go" type="submit" :disabled="creating.busy">
            {{ creating.busy ? 'Creating…' : 'Create the programme' }}
          </button>
        </form>
      </div>

      <div class="card-body" style="padding: 6px 22px 18px">
        <p v-if="loading" class="skeleton" style="margin: 18px 0" aria-live="polite">Loading…</p>

        <table v-else style="width: 100%; border-collapse: collapse; font-size: 14px">
          <caption class="sr-only">Programmes, their status and their categories</caption>
          <thead>
            <tr style="text-align: left; color: var(--ink-2); font-size: 12.5px">
              <th scope="col" style="padding: 10px 8px">Programme</th>
              <th scope="col" style="padding: 10px 8px">Status</th>
              <th scope="col" style="padding: 10px 8px">Categories</th>
              <th scope="col" style="padding: 10px 8px">Published</th>
              <th scope="col" style="padding: 10px 8px"><span class="sr-only">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            <template v-for="programme in programmes" :key="programme.id">
              <tr style="border-top: 1px solid var(--line)">
                <td style="padding: 12px 8px">
                  <div style="font-weight: 620">{{ programme.name }}</div>
                  <div class="tiny"><code>{{ programme.slug }}</code></div>
                </td>
                <td style="padding: 12px 8px">
                  <span :class="['badge', `badge-${statusClass(programme.status)}`]">
                    {{ programme.status }}
                  </span>
                </td>
                <td style="padding: 12px 8px">
                  <span class="chips">
                    <span v-for="type in programme.entityTypes" :key="type.code" class="chip">
                      {{ type.code }}
                    </span>
                  </span>
                </td>
                <td style="padding: 12px 8px">{{ when(programme.publishedAt) }}</td>
                <td style="padding: 12px 8px; text-align: right">
                  <button
                    class="go go-quiet"
                    type="button"
                    :aria-expanded="selected === programme.id"
                    :aria-controls="`pr-detail-${programme.id}`"
                    @click="open(programme)"
                  >
                    {{ selected === programme.id ? 'Close' : 'Open' }}
                  </button>
                </td>
              </tr>

              <tr v-if="selected === programme.id" :id="`pr-detail-${programme.id}`">
                <td colspan="5" style="padding: 6px 8px 22px; background: var(--sand-2)">
                  <p v-if="detail.loading" class="tiny">Loading the programme…</p>
                  <p v-else-if="detail.error" class="alert" role="alert">{{ detail.error }}</p>

                  <div v-else style="padding: 12px 4px 0">
                    <nav aria-label="Programme sections" class="tabs">
                      <button
                        v-for="name in ['overview', 'policy', 'notices']"
                        :key="name"
                        type="button"
                        :aria-current="tab === name ? 'page' : undefined"
                        @click="tab = name"
                      >
                        {{ name === 'overview' ? 'Overview' : name === 'policy' ? 'Rule versions' : 'Content' }}
                      </button>
                    </nav>

                    <!-- ── overview ────────────────────────────────────────── -->
                    <section v-if="tab === 'overview'" style="display: grid; gap: 18px; margin-top: 14px">
                      <p class="tiny" style="margin: 0">
                        {{ acceptedCategories.length }} categories · default
                        <code>{{ detail.programme?.defaultEntityType || '—' }}</code>
                        <span v-if="detail.programme?.archivedAt">
                          · archived {{ when(detail.programme.archivedAt) }}
                        </span>
                      </p>
                      <div style="display: flex; gap: 10px; flex-wrap: wrap">
                        <button
                          v-if="detail.programme?.status === 'draft'"
                          class="go"
                          type="button"
                          @click="publishProgramme"
                        >
                          Publish the programme
                        </button>
                        <button
                          v-if="detail.programme?.status !== 'archived'"
                          class="btn btn-ghost"
                          type="button"
                          @click="archiveProgramme"
                        >
                          Archive
                        </button>
                        <span v-if="detail.programme?.status === 'archived'" class="tiny">
                          Archived programmes are history: they cannot be edited, published or
                          re-categorised, and participants no longer see them.
                        </span>
                      </div>

                      <div class="card" style="padding: 16px 20px">
                        <CategoryPicker
                          :model-value="acceptedCategories"
                          :available="vocabulary"
                          :default-code="defaultCategoryCode"
                          :disabled="detail.programme?.status === 'archived' || categories.busy"
                          legend="Categories this programme accepts"
                          @update:model-value="replaceCategories"
                        />
                        <p v-if="categories.busy" class="tiny" style="margin: 10px 0 0">
                          Saving the category set…
                        </p>
                        <p v-if="categories.error" class="alert" role="alert" style="margin: 10px 0 0">
                          {{ categories.error }}
                        </p>
                        <div
                          v-if="detail.programme?.status === 'draft'"
                          style="display: flex; gap: 10px; align-items: center; margin-top: 14px; flex-wrap: wrap"
                        >
                          <label for="default-category" style="font-size: 13px; font-weight: 620">
                            Default category
                          </label>
                          <select
                            id="default-category"
                            class="sel"
                            :value="defaultCategoryCode"
                            :disabled="categories.busy"
                            style="width: 240px"
                            @change="setDefaultCategory($event.target.value)"
                          >
                            <option
                              v-for="entry in acceptedCategories"
                              :key="entry.code"
                              :value="entry.code"
                            >
                              {{ entry.label }} ({{ entry.code }})
                            </option>
                          </select>
                        </div>
                        <p v-else class="tiny" style="margin: 14px 0 0">
                          The default category is fixed once a programme is live: awards already
                          issued cite the programme as it was.
                        </p>
                        <p class="tiny" style="margin: 12px 0 0">
                          A category removed here stops being valid for <em>new</em> entities;
                          the ones already carrying it keep it. The default category cannot be
                          removed until another is made the default. The list is the
                          <RouterLink to="/categories">category catalogue</RouterLink> — active
                          codes only. A retired code already accepted here keeps rendering, but
                          cannot be added back.
                        </p>
                      </div>

                      <p v-if="detail.programme?.status === 'draft'" class="tiny" style="margin: 0">
                        Publishing emits <code>core.programme.published.v1</code>, which is how
                        <code>geodata</code> and <code>activity</code> learn to accept
                        submissions for it.
                      </p>
                    </section>

                    <!-- ── policy ──────────────────────────────────────────── -->
                    <section v-if="tab === 'policy'" style="display: grid; gap: 14px; margin-top: 14px">
                      <div style="display: flex; gap: 10px; align-items: center; flex-wrap: wrap">
                        <h3 style="margin: 0; font-size: 15px">Drafts</h3>
                        <span style="flex: 1"></span>
                        <button
                          class="go go-quiet"
                          type="button"
                          :disabled="detail.programme?.status === 'archived'"
                          @click="draftForm.open = !draftForm.open"
                        >
                          {{ draftForm.open ? 'Close' : 'New draft' }}
                        </button>
                      </div>

                      <p v-if="rules.error" class="alert" role="alert" style="margin: 0">
                        {{ rules.error }} A policy cannot be composed until the catalogue loads.
                      </p>

                      <form
                        v-if="draftForm.open"
                        style="display: grid; gap: 10px"
                        @submit.prevent="saveDraft"
                      >
                        <RuleComposer
                          v-model="draftForm.items"
                          :catalogue="rules.items"
                          :disabled="draftForm.busy"
                        />
                        <p v-if="draftForm.error" class="alert" role="alert" style="margin: 0">
                          {{ draftForm.error }}
                        </p>
                        <div style="display: flex; gap: 8px; align-items: center">
                          <button class="go" type="submit" :disabled="draftForm.busy || rules.loading">
                            {{ draftForm.busy ? 'Saving…' : draftForm.draftId ? 'Save the correction' : 'Save the draft' }}
                          </button>
                          <button class="btn btn-ghost" type="button" @click="closeDraftForm">
                            Cancel
                          </button>
                          <span class="tiny">
                            A rule is added from the catalogue; the server refuses anything
                            outside it.
                          </span>
                        </div>
                      </form>

                      <p v-if="!detail.drafts.length" class="tiny" style="margin: 0">
                        No drafts. A new draft is the only way to supersede a published version.
                      </p>

                      <div v-for="draft in detail.drafts" :key="draft.id" class="card">
                        <div class="card-body" style="padding: 14px 16px">
                          <div style="display: flex; gap: 10px; align-items: baseline; flex-wrap: wrap">
                            <strong>Version {{ draft.version }}</strong>
                            <span :class="['badge', draft.status === 'approved' ? 'badge-active' : draft.status === 'rejected' ? 'badge-blocked' : 'badge-idle']">
                              {{ draft.status }}
                            </span>
                            <span v-if="draft.publishedAt" class="tiny">
                              published {{ when(draft.publishedAt) }}
                            </span>
                          </div>

                          <ul v-if="draftRules(draft)" style="margin: 8px 0 0; padding-left: 18px">
                            <li v-for="line in draftRules(draft)" :key="line" style="font-size: 13.5px">
                              {{ line }}
                            </li>
                          </ul>
                          <template v-else>
                            <p class="tiny" style="margin: 8px 0 0">
                              This version predates the rule catalogue, so its rules are shown
                              as they were published. It is immutable history.
                            </p>
                            <pre class="code" style="margin: 6px 0 0; max-height: 160px; overflow: auto">{{ JSON.stringify(draft.rules, null, 2) }}</pre>
                          </template>

                          <div
                            v-if="!draft.publishedAt"
                            style="display: flex; gap: 8px; flex-wrap: wrap; margin-top: 10px"
                          >
                            <button
                              v-if="draft.status === 'draft'"
                              class="go go-quiet"
                              type="button"
                              @click="editDraft(draft)"
                            >
                              Edit rules
                            </button>
                            <button
                              v-if="draft.status === 'draft'"
                              class="go go-quiet"
                              type="button"
                              @click="transition(draft, 'submit')"
                            >
                              Submit for review
                            </button>
                            <button
                              v-if="draft.status === 'in_review'"
                              class="go"
                              type="button"
                              @click="transition(draft, 'approve')"
                            >
                              Approve
                            </button>
                            <button
                              v-if="draft.status === 'in_review'"
                              class="go go-quiet"
                              type="button"
                              @click="rejection.draftId = rejection.draftId === draft.id ? null : draft.id"
                            >
                              Reject
                            </button>
                            <button
                              v-if="draft.status === 'approved'"
                              class="go"
                              type="button"
                              @click="transition(draft, 'publish')"
                            >
                              Publish as version {{ draft.version }}
                            </button>
                          </div>

                          <form
                            v-if="rejection.draftId === draft.id"
                            style="display: grid; gap: 8px; margin-top: 10px"
                            @submit.prevent="rejectDraft(draft)"
                          >
                            <label :for="`rej-${draft.id}`" style="font-size: 13px; font-weight: 620">
                              Reason for rejecting
                            </label>
                            <textarea :id="`rej-${draft.id}`" v-model="rejection.reason" class="inp" rows="2" required></textarea>
                            <p v-if="rejection.error" class="alert" role="alert" style="margin: 0">
                              {{ rejection.error }}
                            </p>
                            <button class="go go-quiet" type="submit" :disabled="rejection.busy">
                              Record the rejection
                            </button>
                          </form>
                        </div>
                      </div>

                      <p class="tiny" style="margin: 0">
                        A published version cannot be edited — the database refuses it, not just
                        this screen. Publish a new draft to supersede it.
                      </p>
                    </section>

                    <!-- ── content ─────────────────────────────────────────── -->
                    <section v-if="tab === 'notices'" style="display: grid; gap: 14px; margin-top: 14px">
                      <div style="display: flex; gap: 10px; align-items: center; flex-wrap: wrap">
                        <h3 style="margin: 0; font-size: 15px">Content</h3>
                        <span style="flex: 1"></span>
                        <button
                          class="go go-quiet"
                          type="button"
                          :disabled="detail.programme?.status === 'archived'"
                          @click="contentForm.open = !contentForm.open"
                        >
                          {{ contentForm.open ? 'Close' : 'New document' }}
                        </button>
                      </div>

                      <form
                        v-if="contentForm.open"
                        style="display: grid; gap: 8px"
                        @submit.prevent="createContent"
                      >
                        <div style="display: flex; gap: 8px; flex-wrap: wrap">
                          <label class="sr-only" for="content-kind">Kind</label>
                          <select id="content-kind" v-model="contentForm.kind" class="sel" style="width: 150px">
                            <option value="rules">Rules</option>
                            <option value="about">About</option>
                            <option value="faq">FAQ</option>
                          </select>
                          <label class="sr-only" for="content-locale">Language</label>
                          <input id="content-locale" v-model="contentForm.locale" class="inp" style="width: 90px" />
                        </div>
                        <label for="content-body" style="font-size: 13px; font-weight: 620">Body (Markdown)</label>
                        <textarea id="content-body" v-model="contentForm.bodyMarkdown" class="inp" rows="8"></textarea>
                        <p v-if="contentForm.error" class="alert" role="alert" style="margin: 0">
                          {{ contentForm.error }}
                        </p>
                        <button class="go" type="submit" :disabled="contentForm.busy">
                          {{ contentForm.busy ? 'Saving…' : 'Save as a draft' }}
                        </button>
                      </form>

                      <p v-if="!detail.content.length" class="tiny" style="margin: 0">
                        No documents yet.
                      </p>
                      <div v-for="item in detail.content" :key="item.id" class="card">
                        <div class="card-body" style="padding: 14px 16px">
                          <div style="display: flex; gap: 10px; align-items: baseline; flex-wrap: wrap">
                            <strong>{{ item.kind }}</strong>
                            <span class="chip">{{ item.locale }}</span>
                            <span :class="['badge', item.status === 'published' ? 'badge-active' : 'badge-idle']">
                              {{ item.status }}
                            </span>
                            <span style="flex: 1"></span>
                            <button
                              v-if="item.status !== 'published'"
                              class="go go-quiet"
                              type="button"
                              @click="publishContent(item)"
                            >
                              Publish
                            </button>
                          </div>
                          <p class="tiny" style="margin: 8px 0 0; white-space: pre-wrap">
                            {{ item.bodyMarkdown.slice(0, 400) }}{{ item.bodyMarkdown.length > 400 ? '…' : '' }}
                          </p>
                        </div>
                      </div>
                      <p class="tiny" style="margin: 0">
                        Publishing a document supersedes the previous one of the same kind and
                        language. The participant read serves only the live one.
                      </p>
                    </section>
                  </div>
                </td>
              </tr>
            </template>
          </tbody>
        </table>

        <p v-if="!loading && !programmes.length" class="empty">
          No programme matches that filter.
        </p>
      </div>
    </div>
  </div>

  <ReauthDialog
    :open="reauth.state.open"
    :action="reauth.state.action"
    @done="reauth.retryNow()"
    @cancel="reauth.cancel()"
  />
</template>
