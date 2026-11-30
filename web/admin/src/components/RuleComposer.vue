<script setup>
// Composing a policy's rules from the catalogue.
//
// The API replaces a draft's whole rule set (`POST`/`PATCH …/policy-drafts`), so this is a
// set editor: one card per chosen rule, and one drop-down that offers only what can still be
// added. `v-model` always emits a new array — a component that mutates the array it was
// given works until two screens share it.
//
// Three rules the server also enforces are surfaced here so a person meets them before the
// refusal rather than after it:
//
//   * a policy needs at least one rule, so the last card has no honest Remove;
//   * a rule appears once;
//   * two rules the catalogue marks as mutually exclusive never appear together — the
//     drop-down does not offer them.
//
// The catalogue is the only source of labels, descriptions, bounds and option lists: this
// component carries no rule names of its own.
import { computed, ref, useId } from 'vue'
import { availableRules, describeRule, newItem } from '../programmeRules.js'

const props = defineProps({
  /** The chosen rules: `{ rule, params }`. */
  modelValue: { type: Array, required: true },
  /** `GET /v1/admin/programme-rules` → items. */
  catalogue: { type: Array, required: true },
  disabled: { type: Boolean, default: false },
})

const emit = defineEmits(['update:modelValue'])

const chosen = ref('')
const selectId = useId()

const offered = computed(() => availableRules(props.catalogue, props.modelValue))

function specOf(item) {
  return props.catalogue.find((rule) => rule.id === item.rule)
}

function emitItems(items) {
  emit('update:modelValue', items)
}

function add() {
  const spec = props.catalogue.find((rule) => rule.id === chosen.value)
  if (!spec) return
  emitItems([...props.modelValue, newItem(spec)])
  chosen.value = ''
}

function remove(index) {
  if (props.disabled || props.modelValue.length <= 1) return
  emitItems(props.modelValue.filter((_, position) => position !== index))
}

/** Swaps one item with its neighbour. Order is presentation; the set is what is stored. */
function move(index, delta) {
  const target = index + delta
  if (props.disabled || target < 0 || target >= props.modelValue.length) return
  const next = [...props.modelValue]
  ;[next[index], next[target]] = [next[target], next[index]]
  emitItems(next)
}

function setParam(index, name, value) {
  const next = props.modelValue.map((item, position) =>
    position === index ? { ...item, params: { ...(item.params ?? {}), [name]: value } } : item,
  )
  emitItems(next)
}

function toggleInList(index, name, option) {
  const current = props.modelValue[index]?.params?.[name] ?? []
  const next = current.includes(option)
    ? current.filter((entry) => entry !== option)
    : [...current, option]
  setParam(index, name, next)
}

function listValue(index, name) {
  return props.modelValue[index]?.params?.[name] ?? []
}
</script>

<template>
  <fieldset :disabled="disabled" style="border: 0; padding: 0; margin: 0; min-width: 0">
    <legend style="font-weight: 620; font-size: 13.5px; padding: 0; margin-bottom: 8px">Rules</legend>

    <p v-if="!modelValue.length" class="tiny" style="margin: 0 0 10px">
      No rules yet. A policy needs at least one: a programme with no rules accepts every
      activation, which makes its awards mean nothing.
    </p>

    <div style="display: grid; gap: 10px">
      <div
        v-for="(item, index) in modelValue"
        :key="`${item.rule}-${index}`"
        class="card"
        style="padding: 14px 16px"
      >
        <div style="display: flex; gap: 10px; align-items: baseline; flex-wrap: wrap">
          <strong style="font-size: 14px">{{ specOf(item)?.label ?? item.rule }}</strong>
          <span class="chip">{{ specOf(item)?.provenance ?? 'unknown rule' }}</span>
          <span style="flex: 1"></span>
          <span class="tiny" style="margin-right: 4px">{{ describeRule(item, catalogue) }}</span>
        </div>
        <p v-if="specOf(item)" class="tiny" style="margin: 6px 0 0">
          {{ specOf(item).description }}
        </p>
        <p v-else class="alert" role="alert" style="margin: 8px 0 0">
          <code>{{ item.rule }}</code> is not in the catalogue. Remove it, or add the rule
          before saving.
        </p>

        <div
          v-for="param in specOf(item)?.params ?? []"
          :key="param.name"
          class="field"
          style="margin: 10px 0 0"
        >
          <label :for="`${selectId}-${index}-${param.name}`" style="font-size: 13px">
            {{ param.label }}
          </label>

          <input
            v-if="param.kind === 'integer'"
            :id="`${selectId}-${index}-${param.name}`"
            type="number"
            class="inp"
            style="width: 160px"
            :min="param.minimum"
            :max="param.maximum"
            :value="item.params?.[param.name] ?? param.default"
            :disabled="disabled"
            @input="setParam(index, param.name, Number($event.target.value))"
          />
          <p v-if="param.kind === 'integer'" class="hint" style="margin: 4px 0 0">
            Between {{ param.minimum }} and {{ param.maximum }}.
          </p>

          <div v-else class="chips" style="margin-top: 4px">
            <label
              v-for="option in param.options ?? []"
              :key="option"
              class="chip"
              style="display: inline-flex; align-items: center; gap: 6px"
            >
              <input
                type="checkbox"
                :checked="listValue(index, param.name).includes(option)"
                :disabled="disabled"
                @change="toggleInList(index, param.name, option)"
              />
              {{ option }}
            </label>
          </div>
          <p v-if="param.kind !== 'integer'" class="hint" style="margin: 4px 0 0">
            A contact counts only in the values ticked here.
          </p>
        </div>

        <div style="display: flex; gap: 6px; margin-top: 12px; flex-wrap: wrap">
          <button
            class="btn btn-ghost"
            type="button"
            :disabled="disabled || index === 0"
            :aria-label="`Move ${specOf(item)?.label ?? item.rule} up`"
            @click="move(index, -1)"
          >
            ↑
          </button>
          <button
            class="btn btn-ghost"
            type="button"
            :disabled="disabled || index === modelValue.length - 1"
            :aria-label="`Move ${specOf(item)?.label ?? item.rule} down`"
            @click="move(index, 1)"
          >
            ↓
          </button>
          <button
            class="btn btn-ghost"
            type="button"
            :disabled="disabled || modelValue.length <= 1"
            :title="modelValue.length <= 1 ? 'A policy needs at least one rule' : ''"
            :aria-label="`Remove ${specOf(item)?.label ?? item.rule}`"
            @click="remove(index)"
          >
            Remove
          </button>
        </div>
      </div>
    </div>

    <div style="display: flex; gap: 8px; align-items: center; margin-top: 12px; flex-wrap: wrap">
      <label :for="selectId" class="sr-only">Add a rule</label>
      <select :id="selectId" v-model="chosen" class="sel" style="width: 300px" :disabled="disabled">
        <option value="" disabled>Add a rule…</option>
        <option v-for="spec in offered" :key="spec.id" :value="spec.id">
          {{ spec.label }} · {{ spec.group }}
        </option>
      </select>
      <button class="go go-quiet" type="button" :disabled="disabled || !chosen" @click="add">
        Add
      </button>
    </div>
    <p v-if="!offered.length" class="tiny" style="margin: 8px 0 0">
      Every rule that can be combined with this set is already chosen.
    </p>
  </fieldset>
</template>
