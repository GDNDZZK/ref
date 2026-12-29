<script setup lang="ts">
// Editable key-value map (`headers`, `environment`, etc.). Keeps stable per-row ids so typing into
// key inputs never remounts or drops focus, and delegates values to SecretField for `{env:VAR}`
// badges and automatic masking on secret maps / Authorization headers.
import { computed, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { setOwn } from '../../config/jsonPatch.ts'
import { useConfigSubEditorScope } from '../../config/subEditorState.ts'
import AnimatedIcon from '../AnimatedIcon.vue'
import DialogButton from '../DialogButton.vue'
import SecretField from './SecretField.vue'

interface KvRow {
  id: number
  key: string
  value: string
  originalKey?: string
}

const SENSITIVE_HEADER_KEY = /^(authorization|proxy-authorization|x-api-key|api-key)$/i

const props = withDefaults(
  defineProps<{
    keyPlaceholder?: string
    valuePlaceholder?: string
    secretValues?: boolean
    envStatus?: Readonly<Record<string, boolean>>
    disabled?: boolean
    allowEmptyMap?: () => boolean
  }>(),
  {
    keyPlaceholder: undefined,
    valuePlaceholder: undefined,
    secretValues: false,
    envStatus: undefined,
    disabled: false,
    allowEmptyMap: undefined,
  },
)

const entries = defineModel<Record<string, string>>({ required: true })
const { t } = useI18n()

let nextRowId = 1

function buildRows(source: Record<string, string>): KvRow[] {
  return Object.entries(source).map(([key, value]) => ({
    id: nextRowId++,
    key,
    value,
    originalKey: key,
  }))
}

function serializeRows(list: readonly KvRow[]): Record<string, string> | undefined {
  const out: Record<string, string> = {}
  for (const row of list) {
    // Preserve literal keys loaded from disk. Only a new, untouched placeholder can be skipped.
    if (row.key === '' && row.value === '' && row.originalKey === undefined) continue
    const key = row.key === row.originalKey ? row.key : row.key.trim()
    if ((key === '' && row.originalKey !== '') || Object.hasOwn(out, key)) return undefined
    setOwn(out, key, row.value)
  }
  return out
}

function sameStringMap(a: Record<string, string>, b: Record<string, string>): boolean {
  const keysA = Object.keys(a)
  const keysB = Object.keys(b)
  if (keysA.length !== keysB.length) return false
  return keysA.every((key, index) => key === keysB[index] && a[key] === b[key])
}

const rootEl = useTemplateRef<HTMLElement>('rootEl')
const emptyBlocked = ref(false)
const rows = ref<KvRow[]>(buildRows(entries.value))
const serialized = computed(() => serializeRows(rows.value))
const invalid = computed(() => serialized.value === undefined)
const { resetVersion } = useConfigSubEditorScope(() => ({
  dirty: invalid.value,
  committable: false,
  invalid: invalid.value,
}))

if (resetVersion) {
  watch(resetVersion, () => {
    rows.value = buildRows(entries.value)
    emptyBlocked.value = false
  })
}

watch(
  entries,
  (next) => {
    if (serialized.value && !sameStringMap(serialized.value, next)) {
      rows.value = buildRows(next)
      emptyBlocked.value = false
    }
  },
  { deep: true },
)

function commitRows(candidate: KvRow[]): boolean {
  const next = serializeRows(candidate)
  const changed = next !== undefined && !sameStringMap(next, entries.value)
  if (changed && Object.keys(next).length === 0 && props.allowEmptyMap !== undefined) {
    // A repair must not block itself. Publish only this scope's candidate validity
    // synchronously for the check, restoring the original rows before any render on refusal.
    const previous = invalid.value ? rows.value : undefined
    let allowed = false
    try {
      if (previous) rows.value = candidate
      allowed = props.allowEmptyMap() === true
    } catch {
      allowed = false
    } finally {
      if (previous && !allowed) rows.value = previous
    }
    if (!allowed) {
      emptyBlocked.value = true
      return false
    }
  }
  rows.value = candidate
  emptyBlocked.value = false
  if (changed) entries.value = next
  return true
}

function updateKey(index: number, event: Event): void {
  const row = rows.value[index]
  if (!row) return
  const input = event.target as HTMLInputElement
  const candidate = rows.value.slice()
  const updated = { ...row, key: input.value }
  if (row.originalKey === undefined && row.key.trim()) updated.originalKey = row.key.trim()
  candidate[index] = updated
  if (!commitRows(candidate)) input.value = row.key
}

function updateValue(index: number, value: string): void {
  const row = rows.value[index]
  if (!row) return
  const candidate = rows.value.slice()
  candidate[index] = { ...row, value }
  if (commitRows(candidate)) return
  // SecretField may not re-render when its model did not change.
  const selector = `[data-row-id="${row.id}"] .value-cell input`
  const input = rootEl.value?.querySelector<HTMLInputElement>(selector)
  if (input) input.value = row.value
}

function removeRow(index: number): void {
  if (!rows.value[index]) return
  const candidate = rows.value.slice()
  candidate.splice(index, 1)
  commitRows(candidate)
}

function addRow(): void {
  emptyBlocked.value = false
  rows.value.push({ id: nextRowId++, key: '', value: '' })
}

function shouldMaskRow(key: string, secretValues: boolean): boolean {
  return secretValues || SENSITIVE_HEADER_KEY.test(key.trim())
}
</script>

<template>
  <div ref="rootEl" class="kv-editor" :class="{ disabled }">
    <div v-for="(row, index) in rows" :key="row.id" class="kv-row" :data-row-id="row.id">
      <input
        :value="row.key"
        type="text"
        class="key-input"
        spellcheck="false"
        autocomplete="off"
        :disabled="disabled"
        :placeholder="keyPlaceholder ?? t('config.kv.keyPlaceholder')"
        :aria-label="keyPlaceholder ?? t('config.kv.keyPlaceholder')"
        @input="updateKey(index, $event)"
      />
      <div class="value-cell">
        <SecretField
          :model-value="row.value"
          :mask-literal="shouldMaskRow(row.key, secretValues)"
          :env-status="envStatus"
          :disabled="disabled"
          :placeholder="valuePlaceholder ?? t('config.kv.valuePlaceholder')"
          :label="valuePlaceholder ?? t('config.kv.valuePlaceholder')"
          @update:model-value="updateValue(index, $event)"
        />
      </div>
      <button
        type="button"
        class="remove-btn"
        :aria-label="t('config.remove')"
        :title="t('config.remove')"
        :disabled="disabled"
        @click="removeRow(index)"
      >
        <AnimatedIcon name="close" :size="16" />
      </button>
    </div>

    <p v-if="invalid" role="alert">{{ t('config.editor.invalidForm') }}</p>
    <p v-if="emptyBlocked" role="status">{{ t('config.editor.invalidForm') }}</p>
    <div class="footer">
      <DialogButton small :label="t('config.kv.add')" :disabled="disabled" @click="addRow" />
    </div>
  </div>
</template>

<style scoped>
.kv-editor {
  display: flex;
  flex-direction: column;
  gap: 8px;
  width: 100%;
}

.kv-editor.disabled {
  opacity: var(--disabled-opacity);
}

.kv-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
}

.key-input {
  flex: 0 0 36%;
  min-width: 120px;
  height: var(--field-height);
  padding: 0 12px;
  border: 0;
  outline: 0;
  border-radius: var(--radius);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font-family: var(--font-mono);
  font-size: var(--code-font-size);
  transition: box-shadow var(--motion-standard) var(--motion-ease);
}

.key-input:focus {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.value-cell {
  flex: 1;
  min-width: 0;
}

.remove-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 30px;
  height: var(--field-height);
  border-radius: var(--radius-small);
  color: var(--text-muted);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.remove-btn:not(:disabled):hover {
  background: var(--surface-hover);
  color: var(--danger-text);
}

.remove-btn:disabled {
  cursor: default;
}

.footer {
  display: flex;
}

.footer :deep(.dialog-button) {
  flex: none;
}

.footer :deep(.dialog-button .face) {
  white-space: nowrap;
}

@media (max-width: 600px) {
  .kv-row {
    flex-wrap: wrap;
  }

  .key-input {
    flex: 1 1 100%;
    min-width: 0;
  }

  .value-cell {
    flex: 1 1 160px;
    min-width: 0;
  }
}
</style>
