<script setup>
// Choosing a category, not typing one.
//
// The API replaces a programme's whole category set (`PUT …/entity-types`), so this is a
// set editor: a chip per chosen category, a remove control on each, and one drop-down that
// offers only what is not chosen yet. `v-model` always emits a **new array** — a component
// that mutates the array it was given works until two screens share it.
//
// Two rules the server also enforces, surfaced here so the person sees them before the
// refusal rather than after:
//
//   * a programme has at least one category, so the last chip has no honest action;
//   * the default category cannot be removed (`409` from the API), because the programme
//     would be left with a default it no longer accepts.
//
// Where the offered list comes from is not this component's business: see categories.js
// and issue #38, which replaces the interim vocabulary with a managed catalogue.
import { computed, ref, useId } from 'vue'

const props = defineProps({
  /** The chosen categories: `{ code, label, geometryPolicy? }`. */
  modelValue: { type: Array, required: true },
  /** Everything this installation knows; the drop-down offers what is missing. */
  available: { type: Array, required: true },
  /** Names the group, as a `<legend>`. */
  legend: { type: String, default: 'Categories' },
  /** A code that cannot be removed. Empty when no category is fixed. */
  defaultCode: { type: String, default: '' },
  disabled: { type: Boolean, default: false },
})

const emit = defineEmits(['update:modelValue'])

const chosen = ref('')
/** Unique per instance: two pickers on one screen must not share a label target. */
const selectId = useId()

const selectedCodes = computed(() => new Set(props.modelValue.map((entry) => entry.code)))
const addable = computed(() =>
  props.available.filter((entry) => !selectedCodes.value.has(entry.code)),
)
const fixedEntry = computed(
  () => props.modelValue.find((entry) => entry.code === props.defaultCode) ?? null,
)

function add() {
  const entry = props.available.find((candidate) => candidate.code === chosen.value)
  if (!entry) return
  emit('update:modelValue', [...props.modelValue, { ...entry }])
  chosen.value = ''
}

function remove(entry) {
  if (props.disabled || entry.code === props.defaultCode || props.modelValue.length <= 1) return
  emit(
    'update:modelValue',
    props.modelValue.filter((candidate) => candidate.code !== entry.code),
  )
}
</script>

<template>
  <fieldset :disabled="disabled" style="border: 0; padding: 0; margin: 0; min-width: 0">
    <legend style="font-weight: 620; font-size: 13.5px; padding: 0; margin-bottom: 8px">
      {{ legend }}
    </legend>

    <ul class="chips" style="list-style: none; padding: 0; margin: 0">
      <li
        v-for="entry in modelValue"
        :key="entry.code"
        class="chip"
        style="display: inline-flex; align-items: center; gap: 6px"
      >
        <span>{{ entry.label }}</span>
        <code style="font-size: 11px; opacity: 0.75">{{ entry.code }}</code>
        <button
          type="button"
          :aria-label="`Remove ${entry.label}`"
          :title="
            entry.code === defaultCode
              ? 'The default category cannot be removed'
              : modelValue.length <= 1
                ? 'A programme needs at least one category'
                : `Remove ${entry.label}`
          "
          :disabled="entry.code === defaultCode || modelValue.length <= 1"
          style="
            border: 0;
            background: transparent;
            color: inherit;
            font: inherit;
            line-height: 1;
            padding: 0 2px;
            cursor: pointer;
          "
          @click="remove(entry)"
        >
          ×
        </button>
      </li>
    </ul>

    <p v-if="!modelValue.length" class="tiny" style="margin: 4px 0 0">
      No categories yet. A programme needs at least one.
    </p>

    <p v-if="fixedEntry" class="tiny" style="margin: 6px 0 0">
      <strong>{{ fixedEntry.label }}</strong> is the default category, so it cannot be removed
      here. Choose another default first.
    </p>

    <div style="display: flex; gap: 8px; align-items: center; margin-top: 10px; flex-wrap: wrap">
      <label :for="selectId" class="sr-only">Add a category</label>
      <select
        :id="selectId"
        v-model="chosen"
        class="sel"
        style="width: 240px"
      >
        <option value="" disabled>Add a category…</option>
        <option v-for="entry in addable" :key="entry.code" :value="entry.code">
          {{ entry.label }} ({{ entry.code }})
        </option>
      </select>
      <button class="go go-quiet" type="button" :disabled="!chosen" @click="add">Add</button>
    </div>

    <p v-if="!addable.length" class="tiny" style="margin: 6px 0 0">
      Every category in the vocabulary is already accepted here.
    </p>
  </fieldset>
</template>
