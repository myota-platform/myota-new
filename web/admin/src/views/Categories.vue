<script setup>
// The Categories section: the vocabulary every programme chooses from.
//
// Three things this screen is careful about:
//
//   1. **Retiring is not deleting.** A code is cited by entities, programmes and awards in
//      two databases; it cannot be removed without taking the history with it. The screen
//      says what still renders after retirement, because an operator who expects a delete
//      will otherwise look for one.
//
//   2. **The refusal names the programme.** Retiring a code a live programme accepts is
//      refused by the API with the programme's name. That sentence is shown verbatim: it
//      is the remedy, and paraphrasing it into "cannot retire" would lose the reason.
//
//   3. **The code is immutable.** Renaming is a label change. A code is a key in
//      `myota_core` and in `myota_geo`, so the form shows it as text and explains why it
//      cannot be edited, rather than disabling an input with no explanation.
import { computed, onMounted, reactive, ref } from 'vue'
import { ApiError, api } from '../api.js'
import { GEOMETRY_TYPES, useCategories } from '../useCategories.js'

const catalogue = useCategories()

const creating = reactive({
  open: false,
  busy: false,
  error: null,
  code: '',
  label: '',
  description: '',
  allowed: [],
})

/** The code whose edit form is open, and the form's own state. */
const editing = reactive({ code: null, busy: false, error: null, label: '', description: '', allowed: [] })

const retiring = reactive({ code: null, busy: false, error: null })

const total = computed(() => catalogue.items.value.length)
const retired = computed(() => catalogue.items.value.filter((entry) => entry.status === 'retired').length)

onMounted(() => catalogue.load())

/** Toggles one geometry type in a selection. */
function toggle(list, geometry) {
  const index = list.indexOf(geometry)
  if (index === -1) list.push(geometry)
  else list.splice(index, 1)
}

/** `{ allowed }` or `{}` when nothing is selected — the shape the API validates. */
function policyOf(allowed) {
  return allowed.length ? { allowed: [...allowed] } : {}
}

function resetCreating() {
  creating.code = ''
  creating.label = ''
  creating.description = ''
  creating.allowed = []
  creating.error = null
}

async function createCategory() {
  creating.error = null
  creating.busy = true
  try {
    await api('/v1/admin/categories', {
      method: 'POST',
      body: {
        code: creating.code.trim().toLowerCase(),
        label: creating.label.trim(),
        description: creating.description.trim(),
        defaultGeometryPolicy: policyOf(creating.allowed),
      },
    })
    creating.open = false
    resetCreating()
    await catalogue.load()
  } catch (cause) {
    creating.error = cause.message ?? 'The category could not be created.'
  } finally {
    creating.busy = false
  }
}

function startEditing(entry) {
  editing.code = entry.code
  editing.label = entry.label
  editing.description = entry.description ?? ''
  editing.allowed = [...(entry.defaultGeometryPolicy?.allowed ?? [])]
  editing.error = null
  retiring.code = null
}

async function saveEdit() {
  editing.error = null
  editing.busy = true
  try {
    await api(`/v1/admin/categories/${editing.code}`, {
      method: 'PATCH',
      body: {
        label: editing.label.trim(),
        description: editing.description.trim(),
        defaultGeometryPolicy: policyOf(editing.allowed),
      },
    })
    editing.code = null
    await catalogue.load()
  } catch (cause) {
    editing.error = cause.message ?? 'The category could not be saved.'
  } finally {
    editing.busy = false
  }
}

async function retire(entry) {
  retiring.code = entry.code
  retiring.error = null
  if (
    !window.confirm(
      `Retire ${entry.label} (${entry.code})? It stops being available to programmes. Existing programmes that accept it keep it, and the entities that carry it keep rendering.`,
    )
  ) {
    retiring.code = null
    return
  }
  retiring.busy = true
  try {
    await api(`/v1/admin/categories/${entry.code}/retire`, { method: 'POST' })
    await catalogue.load()
  } catch (cause) {
    // The 409 carries the remedy — "Archive or re-categorise it before retiring" — and
    // naming the programme. Shown verbatim.
    retiring.error =
      cause instanceof ApiError && cause.status === 409
        ? cause.message
        : (cause.message ?? 'The category could not be retired.')
  } finally {
    retiring.busy = false
    retiring.code = null
  }
}
</script>

<template>
  <div>
    <section class="hero" style="padding: 30px 36px">
      <span class="tagline">Categories · programmes.manage</span>
      <h1 style="font-size: 30px; margin: 6px 0 10px">One name for each kind of place.</h1>
      <p class="lede" style="margin: 0">
        A category code is the join between a programme's accepted places and the entities
        <code>geodata</code> stores. This is the one place a code is defined, so
        <code>summit</code> means the same thing in every programme.
      </p>
    </section>

    <p v-if="catalogue.error.value" class="alert" role="alert" style="margin-bottom: 18px">
      {{ catalogue.error.value }}
    </p>
    <p v-if="retiring.error" class="alert" role="alert" style="margin-bottom: 18px">
      {{ retiring.error }}
    </p>

    <div class="card">
      <div class="card-head" style="display: flex; gap: 12px; align-items: center; flex-wrap: wrap">
        <h2 style="margin: 0">The vocabulary</h2>
        <span class="tiny">{{ total }} code{{ total === 1 ? '' : 's' }} · {{ retired }} retired</span>
        <span style="flex: 1"></span>
        <button class="go" type="button" @click="creating.open = !creating.open">
          {{ creating.open ? 'Close' : 'New category' }}
        </button>
      </div>

      <div v-if="creating.open" class="card-body" style="border-bottom: 1px solid var(--line); padding: 18px 22px">
        <form style="display: grid; gap: 10px; max-width: 560px" @submit.prevent="createCategory">
          <div class="field" style="margin: 0">
            <label for="new-code">Code</label>
            <input
              id="new-code"
              v-model="creating.code"
              class="inp"
              required
              pattern="[a-z0-9_]+"
              placeholder="glacier"
            />
            <p class="hint">
              Lowercase letters, digits and underscores. It is a key in two databases, so it
              cannot change afterwards.
            </p>
          </div>
          <div class="field" style="margin: 0">
            <label for="new-label">Label</label>
            <input id="new-label" v-model="creating.label" class="inp" required minlength="2" maxlength="80" placeholder="Glacier" />
          </div>
          <div class="field" style="margin: 0">
            <label for="new-description">Description</label>
            <textarea id="new-description" v-model="creating.description" class="inp" rows="2" maxlength="2000"></textarea>
            <p class="hint">What it means, for the person choosing between two similar codes.</p>
          </div>
          <fieldset style="border: 0; padding: 0; margin: 0">
            <legend style="font-weight: 620; font-size: 13.5px; margin-bottom: 6px">
              Geometry it accepts by default
            </legend>
            <div class="chips">
              <label v-for="geometry in GEOMETRY_TYPES" :key="geometry" class="chip">
                <input
                  type="checkbox"
                  :checked="creating.allowed.includes(geometry)"
                  style="margin-right: 6px"
                  @change="toggle(creating.allowed, geometry)"
                />
                {{ geometry }}
              </label>
            </div>
            <p class="hint">A programme may narrow or widen this in its own category set.</p>
          </fieldset>
          <p v-if="creating.error" class="alert" role="alert" style="margin: 0">{{ creating.error }}</p>
          <button class="go" type="submit" :disabled="creating.busy">
            {{ creating.busy ? 'Creating…' : 'Add the category' }}
          </button>
        </form>
      </div>

      <div class="card-body" style="padding: 6px 22px 18px">
        <p v-if="catalogue.loading.value" class="skeleton" style="margin: 18px 0" aria-live="polite">Loading…</p>

        <table v-else style="width: 100%; border-collapse: collapse; font-size: 14px">
          <caption class="sr-only">Category codes, their labels and how many programmes accept them</caption>
          <thead>
            <tr style="text-align: left; color: var(--ink-2); font-size: 12.5px">
              <th scope="col" style="padding: 10px 8px">Code</th>
              <th scope="col" style="padding: 10px 8px">Label</th>
              <th scope="col" style="padding: 10px 8px">Geometry</th>
              <th scope="col" style="padding: 10px 8px">Programmes</th>
              <th scope="col" style="padding: 10px 8px">Status</th>
              <th scope="col" style="padding: 10px 8px"><span class="sr-only">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            <template v-for="entry in catalogue.items.value" :key="entry.code">
              <tr style="border-top: 1px solid var(--line)">
                <td style="padding: 12px 8px"><code>{{ entry.code }}</code></td>
                <td style="padding: 12px 8px">
                  <div style="font-weight: 620">{{ entry.label }}</div>
                  <div v-if="entry.description" class="tiny">{{ entry.description }}</div>
                </td>
                <td style="padding: 12px 8px">
                  <span class="chips">
                    <span
                      v-for="geometry in entry.defaultGeometryPolicy?.allowed ?? []"
                      :key="geometry"
                      class="chip"
                    >{{ geometry }}</span>
                    <span v-if="!(entry.defaultGeometryPolicy?.allowed ?? []).length" class="tiny">—</span>
                  </span>
                </td>
                <td style="padding: 12px 8px">{{ entry.programmes }}</td>
                <td style="padding: 12px 8px">
                  <span :class="['badge', entry.status === 'active' ? 'badge-active' : 'badge-suspended']">
                    {{ entry.status }}
                  </span>
                </td>
                <td style="padding: 12px 8px; text-align: right; white-space: nowrap">
                  <button class="go go-quiet" type="button" @click="startEditing(entry)">Edit</button>
                  <button
                    v-if="entry.status === 'active'"
                    class="btn btn-ghost"
                    type="button"
                    style="margin-left: 8px"
                    :disabled="retiring.busy"
                    @click="retire(entry)"
                  >
                    Retire
                  </button>
                </td>
              </tr>

              <tr v-if="editing.code === entry.code" :id="`category-edit-${entry.code}`">
                <td colspan="6" style="padding: 6px 8px 20px; background: var(--sand-2)">
                  <form style="display: grid; gap: 8px; max-width: 560px" @submit.prevent="saveEdit">
                    <p class="tiny" style="margin: 0">
                      <code>{{ entry.code }}</code> is immutable: entities and programmes in two
                      databases cite it.
                    </p>
                    <div class="field" style="margin: 0">
                      <label :for="`edit-label-${entry.code}`">Label</label>
                      <input :id="`edit-label-${entry.code}`" v-model="editing.label" class="inp" required minlength="2" maxlength="80" />
                    </div>
                    <div class="field" style="margin: 0">
                      <label :for="`edit-description-${entry.code}`">Description</label>
                      <textarea :id="`edit-description-${entry.code}`" v-model="editing.description" class="inp" rows="2" maxlength="2000"></textarea>
                    </div>
                    <fieldset style="border: 0; padding: 0; margin: 0">
                      <legend style="font-weight: 620; font-size: 13.5px; margin-bottom: 6px">
                        Geometry it accepts by default
                      </legend>
                      <div class="chips">
                        <label v-for="geometry in GEOMETRY_TYPES" :key="geometry" class="chip">
                          <input
                            type="checkbox"
                            :checked="editing.allowed.includes(geometry)"
                            style="margin-right: 6px"
                            @change="toggle(editing.allowed, geometry)"
                          />
                          {{ geometry }}
                        </label>
                      </div>
                    </fieldset>
                    <p v-if="editing.error" class="alert" role="alert" style="margin: 0">{{ editing.error }}</p>
                    <div style="display: flex; gap: 8px">
                      <button class="go" type="submit" :disabled="editing.busy">
                        {{ editing.busy ? 'Saving…' : 'Save' }}
                      </button>
                      <button class="btn btn-ghost" type="button" @click="editing.code = null">Cancel</button>
                    </div>
                  </form>
                </td>
              </tr>
            </template>
          </tbody>
        </table>

        <p class="tiny" style="margin: 16px 0 0">
          Retiring is not deleting. A retired code stops being offered to new programmes and
          cannot be added to one, but every programme that already accepts it keeps it, every
          entity that carries it keeps rendering, and the awards that cite it keep their
          meaning. There is no delete: a code is cited by data that outlives the decision to
          stop using it.
        </p>
      </div>
    </div>
  </div>
</template>
