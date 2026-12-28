<script setup lang="ts">
// Optional numeric input: clearing the field emits `undefined` so `setAt` removes unset keys from
// ref.json cleanly; only decimal values that survive the JSON round trip emit `number`.
import { ref, watch } from 'vue'
import { readConfig } from '../../config/configPreview.ts'
import { useConfigSubEditorScope } from '../../config/subEditorState.ts'

withDefaults(
  defineProps<{
    min?: number
    max?: number
    step?: number
    placeholder?: string
    label?: string
    disabled?: boolean
    id?: string
  }>(),
  {
    min: undefined,
    max: undefined,
    step: undefined,
    placeholder: undefined,
    label: undefined,
    disabled: false,
    id: undefined,
  },
)

const modelValue = defineModel<number | undefined>({ required: true })

const rawText = ref(modelValue.value === undefined ? '' : String(modelValue.value))
const invalid = ref(false)
const { resetVersion } = useConfigSubEditorScope(() => ({
  dirty: invalid.value,
  committable: false,
  invalid: invalid.value,
}))

if (resetVersion) {
  watch(resetVersion, () => {
    invalid.value = false
    rawText.value = modelValue.value === undefined ? '' : String(modelValue.value)
  })
}

watch(modelValue, (next) => {
  if (invalid.value) return
  if (next === undefined) {
    rawText.value = ''
    return
  }
  const currentTrimmed = rawText.value.trim()
  if (currentTrimmed === '' || Number(currentTrimmed) !== next) {
    rawText.value = String(next)
  }
})

function onInput(event: Event): void {
  const input = event.target as HTMLInputElement
  rawText.value = input.value
  invalid.value = input.validity.badInput
  if (invalid.value) return
  if (input.value === '') {
    modelValue.value = undefined
    return
  }
  // HTML allows .5 and leading zeroes. Normalize only those spellings before
  // comparing the decimal token to the actual value we would write to JSON.
  const token = input.value.replace(/^-?(?=\.)/, '$&0').replace(/^(-?)0+(?=\d)/, '$1')
  const parsed = readConfig(`{"n":${token}}`)
  if (!parsed?.visualSafe || typeof parsed.value.n !== 'number') {
    invalid.value = true
    return
  }
  modelValue.value = parsed.value.n
}

function onBlur(): void {
  if (invalid.value) return
  rawText.value = modelValue.value === undefined ? '' : String(modelValue.value)
}
</script>

<template>
  <input
    :id="id"
    :value="rawText"
    type="number"
    class="number-field"
    :min="min"
    :max="max"
    :step="step ?? 'any'"
    :placeholder="placeholder"
    :aria-label="label"
    :aria-invalid="invalid || undefined"
    :disabled="disabled"
    @input="onInput"
    @blur="onBlur"
  />
</template>

<style scoped>
.number-field {
  width: 100%;
  min-width: 0;
  height: var(--field-height);
  padding: 0 12px;
  border: 0;
  outline: 0;
  border-radius: var(--radius);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font: inherit;
  font-variant-numeric: tabular-nums;
  transition: box-shadow var(--motion-standard) var(--motion-ease);
}

.number-field:focus {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.number-field[aria-invalid='true'] {
  box-shadow: inset 0 0 0 1px var(--danger-text);
}

.number-field:disabled {
  opacity: var(--disabled-opacity);
}
</style>
