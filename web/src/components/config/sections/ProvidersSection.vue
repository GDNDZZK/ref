<script setup lang="ts">
// Providers & Models configuration section (`provider.*`).
import { computed, reactive, ref, shallowRef, toRaw, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  PROVIDER_PRESETS,
  getAt,
  getBooleanAt,
  getNumberAt,
  getObjectAt,
  getStringArrayAt,
  getStringAt,
  getStringMapAt,
  isPlainObject,
  setAt,
  setOwn,
  type JsonObject,
  type ProviderPreset,
  type ProviderPresetId,
} from '../../../config/jsonPatch.ts'
import {
  extractExtraProviderOptions,
  isSupportedProxyUrl,
  mergeExtraProviderOptions,
  normalizeProseInput,
  normalizeTrimmedString,
  parseProviderProxySetting,
  renameObjectKey,
  uniqueObjectKey,
  type ProviderProxyMode,
} from '../../../config/sectionHelpers.ts'
import {
  DraftCardBody,
  useConfigSubEditorScope,
  usePendingAddition,
  useInlineRenameDrafts,
  useJsonObjectDrafts,
} from '../../../config/subEditorState.ts'
import { useEditHost } from '../../../config/subscriptionEdits.ts'
import AnimatedIcon from '../../AnimatedIcon.vue'
import Chevron from '../../Chevron.vue'
import DialogButton from '../../DialogButton.vue'
import ToggleSwitch from '../../ToggleSwitch.vue'
import {
  FormRow,
  KeyValueEditor,
  NumberField,
  SecretField,
  SelectField,
  StringListEditor,
  TextAreaField,
} from '../index.ts'
import ProviderModelsEditor from './ProviderModelsEditor.vue'

const NPM_OPTIONS = [
  { value: '@ai-sdk/anthropic', label: '@ai-sdk/anthropic' },
  { value: '@ai-sdk/openai', label: '@ai-sdk/openai' },
  { value: '@ai-sdk/openai-compatible', label: '@ai-sdk/openai-compatible' },
] as const

const API_OPTIONS = [
  { value: 'anthropic', label: 'anthropic' },
  { value: 'responses', label: 'responses' },
  { value: 'chat', label: 'chat' },
] as const

const EXTRA_OPTIONS_PLACEHOLDER = '{ "timeout": 30000 }'
const BASE_URL_KEYS = ['baseURL', 'baseUrl', 'base_url']
const API_KEY_KEYS = ['apiKey', 'api_key']
const props = defineProps<{
  doc: JsonObject
  envStatus?: Readonly<Record<string, boolean>>
}>()

const emit = defineEmits<{ 'update:doc': [next: JsonObject] }>()
const { t } = useI18n()
const editHost = useEditHost()
const clearedSpellings = new Map<string, Map<string, string>>()

const adding = ref(false)
const chosenPresetId = ref<ProviderPresetId>('anthropic')
const newProviderId = ref('')
const initialSuggestion = ref('')
const idEdited = ref(false)
const providerIdInput = computed({
  get: (): string => newProviderId.value,
  set(value: string): void {
    idEdited.value = true
    newProviderId.value = value
  },
})
const openProviders = reactive(new Map<string, boolean>())
const customProxyMode = reactive(new Set<string>())
const customProxyDrafts = reactive(new Map<string, string>())
let lastEmittedDoc: JsonObject | undefined

// Provider and model handlers can both replace the whole document before prop feedback.
const pendingDoc = shallowRef<JsonObject>()

function currentDoc(): JsonObject {
  return pendingDoc.value ?? props.doc
}

const providersObj = computed(() => getObjectAt(currentDoc(), ['provider']) ?? {})
const providerIds = computed(() => Object.keys(providersObj.value))

function emitDoc(next: JsonObject): void {
  lastEmittedDoc = next
  if (subEditorScope.hasHost) pendingDoc.value = next
  emit('update:doc', next)
}

function hasProvider(id: string): boolean {
  return Object.hasOwn(providersObj.value, id)
}

function forwardModelsDoc(id: string, next: JsonObject): void {
  if (!hasProvider(id)) return
  // Removing the last model can prune the provider without going through removeProvider.
  if (!Object.hasOwn(getObjectAt(next, ['provider']) ?? {}, id)) clearCustomProxyState(id)
  emitDoc(next)
}

function reservedId(id: string): boolean {
  return hasProvider(id) || Object.hasOwn(getObjectAt(props.doc, ['provider']) ?? {}, id)
}

function providerObj(id: string): JsonObject {
  const raw = getAt(providersObj.value, [id])
  return isPlainObject(raw) ? raw : {}
}

const optionsDrafts = useJsonObjectDrafts({
  allowEmpty: true,
  invalidMessage: () => t('config.editor.providers.variantInvalidJson'),
})

const renames = useInlineRenameDrafts({
  exists: reservedId,
  collisionMessage: () => t('config.editor.renameExists'),
  onCommit(oldId, target) {
    if (!hasProvider(oldId)) return
    const renamed = renameObjectKey(providersObj.value, oldId, target)
    if (openProviders.has(oldId)) {
      openProviders.set(target, openProviders.get(oldId)!)
      openProviders.delete(oldId)
    }
    const spellings = clearedSpellings.get(oldId)
    if (spellings) {
      clearedSpellings.set(target, spellings)
      clearedSpellings.delete(oldId)
    }
    optionsDrafts.renameKey(oldId, target)
    renameCustomProxyState(oldId, target)
    emitDoc(setAt(currentDoc(), ['provider'], renamed))
  },
})

const subEditorScope = useConfigSubEditorScope(
  () => ({
    dirty: optionsDrafts.hasInvalid.value || renames.hasDirty.value,
    committable: renames.hasCommittable.value,
    invalid: optionsDrafts.hasInvalid.value,
  }),
  () => renames.flushAll(),
)

function canPruneProvider(id: string, canRename: () => boolean): boolean {
  return hasProvider(id) && canRename() && renames.read(id) === id && !optionsDrafts.errorOf(id)
}

watch(
  () => props.doc,
  (nextDoc) => {
    const echo = toRaw(nextDoc) === toRaw(lastEmittedDoc)
    pendingDoc.value = undefined
    lastEmittedDoc = undefined
    if (echo) return
    const forceClear = !subEditorScope.hasHost
    if (forceClear) cancelAddProvider()
    optionsDrafts.reconcile((id) => extractExtraProviderOptions(providerObj(id)), forceClear)
    renames.reconcileKeys(providerIds.value, forceClear)
    reconcileCustomProxyState(providerIds.value, forceClear)
  },
)

if (subEditorScope.resetVersion) {
  watch(subEditorScope.resetVersion, () => {
    pendingDoc.value = undefined
    lastEmittedDoc = undefined
    clearedSpellings.clear()
    optionsDrafts.clearAll()
    renames.clearAll()
    clearCustomProxyState()
  })
}

const presetOptions = computed(() =>
  PROVIDER_PRESETS.map((preset) => ({ value: preset.id, label: preset.label })),
)

const proxyModeOptions = computed(() => [
  { value: 'inherit', label: t('config.editor.providers.proxyInherit') },
  { value: 'system', label: t('config.editor.providers.proxySystem') },
  { value: 'none', label: t('config.editor.providers.proxyNone') },
  { value: 'custom', label: t('config.editor.providers.proxyCustom') },
])

function pendingAddition(): boolean {
  const edited = chosenPresetId.value !== 'anthropic' || newProviderId.value !== initialSuggestion.value
  return adding.value && edited
}

function cancelAddProvider(): void {
  adding.value = false
  newProviderId.value = ''
  initialSuggestion.value = ''
  idEdited.value = false
}

usePendingAddition(pendingAddition, cancelAddProvider)

function startAddProvider(): void {
  if (adding.value) return
  idEdited.value = false
  adding.value = true
  selectPreset('anthropic')
  initialSuggestion.value = newProviderId.value
}

function selectPreset(id: string): void {
  const found = PROVIDER_PRESETS.find((preset) => preset.id === id) ?? PROVIDER_PRESETS[0]!
  chosenPresetId.value = found.id
  if (!idEdited.value) {
    newProviderId.value = uniqueObjectKey(providersObj.value, found.providerId || 'custom-provider')
  }
}

function buildPresetEntry(preset: ProviderPreset): JsonObject {
  const entry: JsonObject = {}
  if (preset.id === 'custom') {
    setOwn(entry, 'npm', preset.npm)
  } else if (preset.id !== 'anthropic' && preset.id !== 'openai') {
    setOwn(entry, 'name', preset.label)
    setOwn(entry, 'npm', preset.npm)
  }
  const options: JsonObject = {}
  if (preset.id === 'ollama' || preset.id === 'custom') {
    setOwn(options, 'baseURL', preset.defaultBaseUrl)
  }
  if (preset.apiKeyPlaceholder) {
    setOwn(options, 'apiKey', preset.apiKeyPlaceholder)
  }
  if (Object.keys(options).length > 0) setOwn(entry, 'options', options)
  return entry
}

function confirmAddProvider(): void {
  const id = newProviderId.value.trim()
  if (id === '' || reservedId(id)) return
  const preset = PROVIDER_PRESETS.find((entry) => entry.id === chosenPresetId.value) ?? PROVIDER_PRESETS[0]!
  const created = buildPresetEntry(preset)
  openProviders.set(id, true)
  cancelAddProvider()
  emitDoc(setAt(currentDoc(), ['provider', id], created))
}

function toggleProvider(id: string): void {
  if (!hasProvider(id)) return
  openProviders.set(id, !openProviders.get(id))
}

function removeProvider(id: string): void {
  if (!hasProvider(id)) return
  openProviders.delete(id)
  clearedSpellings.delete(id)
  renames.remove(id)
  optionsDrafts.remove(id)
  clearCustomProxyState(id)
  emitDoc(setAt(currentDoc(), ['provider', id], undefined))
}

function patchProvider(id: string, subPath: readonly string[], value: unknown): void {
  if (!hasProvider(id)) return
  const nextProvider = setAt(providerObj(id), subPath, value)
  emitDoc(setAt(currentDoc(), ['provider', id], nextProvider))
}

function patchProviderProse(id: string, subPath: readonly string[], value: string): void {
  patchProvider(id, subPath, normalizeProseInput(value))
}

function patchProviderString(id: string, subPath: readonly string[], value: string): void {
  patchProvider(id, subPath, normalizeTrimmedString(value))
}

function baseUrlPaths(id: string): string[][] {
  return BASE_URL_KEYS.map((key) => ['provider', id, 'options', key])
}

function apiKeyPaths(id: string): string[][] {
  return API_KEY_KEYS.map((key) => ['provider', id, 'options', key])
}

function spelling(id: string, keys: string[]): string | undefined {
  const fallback = keys[0]!
  if (!editHost?.subscribed()) return fallback
  const options = getObjectAt(providerObj(id), ['options']) ?? {}
  const present = keys.filter((key) => Object.hasOwn(options, key))
  if (present.length > 1) return undefined
  return present[0] ?? clearedSpellings.get(id)?.get(fallback) ?? fallback
}

function writeSubscribedOption(id: string, keys: string[], value: string): void {
  if (!hasProvider(id)) return
  const key = spelling(id, keys)
  if (!key) return
  // A select-all, delete, then type sequence must not silently switch spelling.
  const normalized = normalizeTrimmedString(value)
  if (normalized === undefined) {
    const spellings = clearedSpellings.get(id) ?? new Map<string, string>()
    spellings.set(keys[0]!, key)
    clearedSpellings.set(id, spellings)
  }
  const options = getObjectAt(providerObj(id), ['options']) ?? {}
  patchProvider(id, ['options'], setAt(options, [key], normalized))
}

function readBaseUrl(id: string): string {
  if (!spelling(id, BASE_URL_KEYS)) return ''
  const p = providerObj(id)
  return (
    getStringAt(p, ['options', 'baseURL']) ??
    getStringAt(p, ['options', 'baseUrl']) ??
    getStringAt(p, ['options', 'base_url']) ??
    ''
  )
}

function writeBaseUrl(id: string, value: string): void {
  if (!hasProvider(id)) return
  if (editHost?.subscribed()) return writeSubscribedOption(id, BASE_URL_KEYS, value)
  const trimmed = value.trim()
  let next = setAt(providerObj(id), ['options', 'baseUrl'], undefined)
  next = setAt(next, ['options', 'base_url'], undefined)
  next = setAt(next, ['options', 'baseURL'], trimmed === '' ? undefined : trimmed)
  emitDoc(setAt(currentDoc(), ['provider', id], next))
}

function readApiKey(id: string): string {
  if (!spelling(id, API_KEY_KEYS)) return ''
  const p = providerObj(id)
  return getStringAt(p, ['options', 'apiKey']) ?? getStringAt(p, ['options', 'api_key']) ?? ''
}

function writeApiKey(id: string, value: string): void {
  if (!hasProvider(id)) return
  if (editHost?.subscribed()) return writeSubscribedOption(id, API_KEY_KEYS, value)
  const trimmed = value.trim()
  let next = setAt(providerObj(id), ['options', 'api_key'], undefined)
  next = setAt(next, ['options', 'apiKey'], trimmed === '' ? undefined : trimmed)
  emitDoc(setAt(currentDoc(), ['provider', id], next))
}

function readExtraOptionsText(id: string): string {
  return optionsDrafts.read(id, extractExtraProviderOptions(providerObj(id)))
}

function canResetExtraOptions(id: string): boolean {
  return extractExtraProviderOptions(providerObj(id)) !== undefined || optionsDrafts.hasDraft(id)
}

function updateExtraOptionsText(id: string, text: string): void {
  if (!hasProvider(id)) return
  const currentExtra = extractExtraProviderOptions(providerObj(id))
  optionsDrafts.update(id, text, currentExtra, (parsed) => {
    patchProvider(id, ['options'], mergeExtraProviderOptions(providerObj(id), parsed))
  })
}

function resetExtraOptions(id: string): void {
  if (!hasProvider(id)) return
  optionsDrafts.remove(id)
  patchProvider(id, ['options'], mergeExtraProviderOptions(providerObj(id), undefined))
}

function clearCustomProxyState(id?: string): void {
  if (id !== undefined) {
    customProxyMode.delete(id)
    customProxyDrafts.delete(id)
    return
  }
  customProxyMode.clear()
  customProxyDrafts.clear()
}

function renameCustomProxyState(oldId: string, newId: string): void {
  if (oldId === newId) return
  if (customProxyMode.has(oldId)) {
    customProxyMode.delete(oldId)
    customProxyMode.add(newId)
  }
  if (customProxyDrafts.has(oldId)) {
    const draft = customProxyDrafts.get(oldId)!
    customProxyDrafts.delete(oldId)
    customProxyDrafts.set(newId, draft)
  }
}

function reconcileCustomProxyState(validIds: readonly string[], forceClear: boolean): void {
  if (forceClear) {
    clearCustomProxyState()
    return
  }
  const valid = new Set(validIds)
  for (const key of customProxyMode) {
    if (!valid.has(key)) customProxyMode.delete(key)
  }
  for (const key of customProxyDrafts.keys()) {
    if (!valid.has(key)) customProxyDrafts.delete(key)
  }
}

function readProxyMode(id: string): ProviderProxyMode {
  if (customProxyMode.has(id)) return 'custom'
  return parseProviderProxySetting(getAt(providerObj(id), ['options', 'proxy'])).mode
}

function canEditProxyUrl(id: string): boolean {
  return hasProvider(id) && readProxyMode(id) === 'custom'
}

function readProxyUrl(id: string): string {
  if (customProxyDrafts.has(id)) return customProxyDrafts.get(id)!
  const parsed = parseProviderProxySetting(getAt(providerObj(id), ['options', 'proxy']))
  return parsed.mode === 'custom' ? parsed.url : ''
}

function writeProxyMode(id: string, nextMode: string): void {
  if (!hasProvider(id)) return
  if (nextMode === 'custom') {
    customProxyMode.add(id)
    const draft = (customProxyDrafts.has(id) ? customProxyDrafts.get(id)! : readProxyUrl(id)).trim()
    if (draft !== '') {
      patchProvider(id, ['options', 'proxy'], draft)
    }
    return
  }

  const parsed = parseProviderProxySetting(getAt(providerObj(id), ['options', 'proxy']))
  if (!customProxyDrafts.has(id) && parsed.mode === 'custom') {
    customProxyDrafts.set(id, parsed.url)
  }
  customProxyMode.delete(id)

  if (nextMode === 'system') {
    patchProvider(id, ['options', 'proxy'], 'system')
    return
  }

  if (nextMode === 'none') {
    patchProvider(id, ['options', 'proxy'], 'none')
    return
  }

  patchProvider(id, ['options', 'proxy'], undefined)
}

function writeProxyUrl(id: string, value: string): void {
  if (!canEditProxyUrl(id)) return
  customProxyMode.add(id)
  customProxyDrafts.set(id, value)
  const trimmed = value.trim()
  patchProvider(id, ['options', 'proxy'], trimmed === '' ? undefined : trimmed)
}

function blurProxyUrl(id: string): void {
  if (!canEditProxyUrl(id) || !customProxyDrafts.has(id)) return
  customProxyDrafts.set(id, customProxyDrafts.get(id)!.trim())
}

function resetProxy(id: string): void {
  if (!hasProvider(id)) return
  clearCustomProxyState(id)
  patchProvider(id, ['options', 'proxy'], undefined)
}

function proxyUrlError(id: string): string | undefined {
  if (readProxyMode(id) !== 'custom') return undefined
  const trimmed = readProxyUrl(id).trim()
  if (trimmed === '' || isSupportedProxyUrl(trimmed)) return undefined
  return t('config.editor.providers.proxyUrlInvalid')
}

function patchHeaders(id: string, headers: Record<string, string>): void {
  patchProvider(id, ['options', 'headers'], Object.keys(headers).length > 0 ? headers : undefined)
}

function patchList(id: string, key: string, list: readonly string[]): void {
  const cleaned = list.filter((item) => item.trim() !== '')
  patchProvider(id, [key], cleaned.length > 0 ? cleaned : undefined)
}

function apiKeyPlaceholderFor(id: string): string {
  const preset = PROVIDER_PRESETS.find((entry) => entry.providerId === id)
  return preset?.apiKeyPlaceholder || '{env:API_KEY}'
}

function baseUrlPlaceholderFor(id: string): string {
  const preset = PROVIDER_PRESETS.find((entry) => entry.providerId === id)
  return preset?.defaultBaseUrl || 'https://api.example.com/v1'
}
</script>

<template>
  <div class="section-body">
    <div class="top-actions">
      <DialogButton
        v-if="!adding"
        kind="primary"
        small
        :label="`+ ${t('config.editor.providers.addProvider')}`"
        @click="startAddProvider"
      />
    </div>

    <div v-if="adding" class="add-panel">
      <FormRow :label="t('config.editor.providers.presetLabel')">
        <SelectField
          :model-value="chosenPresetId"
          :options="presetOptions"
          :label="t('config.editor.providers.presetLabel')"
          @update:model-value="selectPreset"
        />
      </FormRow>
      <FormRow :label="t('config.editor.providers.providerIdLabel')">
        <input
          v-model="providerIdInput"
          type="text"
          class="text-input mono"
          spellcheck="false"
          :placeholder="t('config.editor.providers.providerIdPlaceholder')"
          :aria-label="t('config.editor.providers.providerIdLabel')"
          @keydown.enter.prevent="!$event.isComposing && confirmAddProvider()"
        />
      </FormRow>
      <p v-if="pendingAddition()" role="status">{{ t('config.editor.pendingAddition') }}</p>
      <div class="add-panel-footer">
        <DialogButton small :label="t('dialog.cancel')" @click="cancelAddProvider" />
        <DialogButton
          small
          kind="primary"
          :label="t('config.editor.create')"
          :disabled="newProviderId.trim() === '' || Object.hasOwn(providersObj, newProviderId.trim())"
          @click="confirmAddProvider"
        />
      </div>
    </div>

    <p v-if="providerIds.length === 0 && !adding" class="empty">{{ t('config.editor.providers.empty') }}</p>

    <div v-for="id in providerIds" :key="id" class="card">
      <div class="card-head">
        <button type="button" class="expand-btn" @click="toggleProvider(id)">
          <Chevron :open="!!openProviders.get(id)" :size="12" />
          <span class="card-id">{{ id }}</span>
          <span v-if="getStringAt(providerObj(id), ['name'])" class="card-sub">
            {{ getStringAt(providerObj(id), ['name']) }}
          </span>
        </button>
        <button
          type="button"
          class="icon-btn danger"
          :aria-label="t('config.editor.delete')"
          :title="t('config.editor.delete')"
          @click="removeProvider(id)"
        >
          <AnimatedIcon name="trash" :size="16" />
        </button>
      </div>

      <DraftCardBody
        v-if="openProviders.has(id)"
        v-show="openProviders.get(id)"
        v-slot="{ canRename }"
        :invalid="!!optionsDrafts.errorOf(id)"
      >
        <FormRow :label="t('config.editor.providers.providerIdLabel')" :error="renames.errorOf(id)">
          <div class="rename-row">
            <input
              :value="renames.read(id)"
              type="text"
              class="text-input mono"
              spellcheck="false"
              @input="hasProvider(id) && renames.set(id, ($event.target as HTMLInputElement).value)"
              @blur="hasProvider(id) && canRename() && renames.blur(id)"
              @keydown.enter.prevent="
                !$event.isComposing && hasProvider(id) && canRename() && renames.commit(id)
              "
            />
            <DialogButton
              small
              :label="t('config.editor.rename')"
              :disabled="!canRename() || !renames.canCommit(id)"
              @mousedown.prevent
              @click="hasProvider(id) && canRename() && renames.commit(id)"
            />
          </div>
        </FormRow>

        <FormRow
          :subscription-paths="[['provider', id, 'name']]"
          :label="t('config.editor.providers.displayName')"
        >
          <input
            :value="getStringAt(providerObj(id), ['name']) ?? ''"
            type="text"
            class="text-input"
            spellcheck="false"
            :placeholder="id"
            @input="patchProviderProse(id, ['name'], ($event.target as HTMLInputElement).value)"
            @blur="patchProviderString(id, ['name'], ($event.target as HTMLInputElement).value)"
          />
        </FormRow>

        <FormRow
          :subscription-paths="[['provider', id, 'npm']]"
          :label="t('config.editor.providers.npmPackage')"
          :can-reset="getAt(providerObj(id), ['npm']) !== undefined"
          @reset="patchProvider(id, ['npm'], undefined)"
        >
          <SelectField
            monospace
            :model-value="getStringAt(providerObj(id), ['npm']) ?? ''"
            :options="NPM_OPTIONS"
            :placeholder="t('config.editor.triDefault')"
            :label="t('config.editor.providers.npmPackage')"
            @update:model-value="patchProviderString(id, ['npm'], $event)"
          />
        </FormRow>

        <FormRow
          :subscription-paths="[['provider', id, 'api']]"
          :label="t('config.editor.providers.apiKind')"
          :can-reset="getAt(providerObj(id), ['api']) !== undefined"
          @reset="patchProvider(id, ['api'], undefined)"
        >
          <SelectField
            monospace
            :model-value="getStringAt(providerObj(id), ['api']) ?? ''"
            :options="API_OPTIONS"
            :placeholder="t('config.editor.triDefault')"
            :label="t('config.editor.providers.apiKind')"
            @update:model-value="patchProviderString(id, ['api'], $event)"
          />
        </FormRow>

        <FormRow
          :subscription-paths="baseUrlPaths(id)"
          :label="t('config.editor.providers.baseUrl')"
          :error="!spelling(id, BASE_URL_KEYS) ? t('config.editor.unrepresentable') : undefined"
        >
          <input
            :value="readBaseUrl(id)"
            :disabled="!spelling(id, BASE_URL_KEYS)"
            type="text"
            class="text-input mono"
            spellcheck="false"
            :placeholder="baseUrlPlaceholderFor(id)"
            :aria-label="t('config.editor.providers.baseUrl')"
            @input="writeBaseUrl(id, ($event.target as HTMLInputElement).value)"
          />
        </FormRow>

        <FormRow
          :subscription-paths="apiKeyPaths(id)"
          :label="t('config.editor.providers.apiKey')"
          :error="!spelling(id, API_KEY_KEYS) ? t('config.editor.unrepresentable') : undefined"
          :description="t('config.editor.providers.apiKeyDesc')"
        >
          <SecretField
            :model-value="readApiKey(id)"
            :disabled="!spelling(id, API_KEY_KEYS)"
            :env-status="envStatus"
            :placeholder="apiKeyPlaceholderFor(id)"
            :label="t('config.editor.providers.apiKey')"
            @update:model-value="writeApiKey(id, $event)"
          />
        </FormRow>

        <FormRow
          vertical
          :subscription-paths="[['provider', id, 'env']]"
          :label="t('config.editor.providers.envVars')"
          :description="t('config.editor.providers.envVarsDesc')"
        >
          <StringListEditor
            monospace
            :model-value="getStringArrayAt(providerObj(id), ['env'])"
            placeholder="OPENAI_API_KEY"
            @update:model-value="patchList(id, 'env', $event)"
          />
        </FormRow>

        <FormRow
          :subscription-paths="[['provider', id, 'options', 'setCacheKey']]"
          :label="t('config.editor.providers.setCacheKey')"
          :can-reset="getAt(providerObj(id), ['options', 'setCacheKey']) !== undefined"
          @reset="patchProvider(id, ['options', 'setCacheKey'], undefined)"
        >
          <div class="switch-wrap">
            <ToggleSwitch
              :model-value="getBooleanAt(providerObj(id), ['options', 'setCacheKey']) ?? false"
              :label="t('config.editor.providers.setCacheKey')"
              @update:model-value="patchProvider(id, ['options', 'setCacheKey'], $event)"
            />
          </div>
        </FormRow>

        <FormRow
          :subscription-paths="[['provider', id, 'options', 'chunkTimeout']]"
          :label="t('config.editor.providers.chunkTimeout')"
        >
          <NumberField
            :model-value="getNumberAt(providerObj(id), ['options', 'chunkTimeout'])"
            :min="0"
            :step="1000"
            placeholder="120000"
            @update:model-value="patchProvider(id, ['options', 'chunkTimeout'], $event)"
          />
        </FormRow>

        <FormRow
          :subscription-paths="[['provider', id, 'options', 'proxy']]"
          :label="t('config.editor.providers.proxy')"
          :description="t('config.editor.providers.proxyDesc')"
          :can-reset="getAt(providerObj(id), ['options', 'proxy']) !== undefined"
          @reset="resetProxy(id)"
        >
          <SelectField
            :model-value="readProxyMode(id)"
            :options="proxyModeOptions"
            :label="t('config.editor.providers.proxy')"
            @update:model-value="writeProxyMode(id, $event)"
          />
        </FormRow>

        <FormRow
          v-if="readProxyMode(id) === 'custom'"
          :subscription-paths="[['provider', id, 'options', 'proxy']]"
          :label="t('config.editor.providers.proxyUrl')"
          :description="t('config.editor.providers.proxyUrlDesc')"
          :error="proxyUrlError(id)"
        >
          <input
            :value="readProxyUrl(id)"
            type="text"
            class="text-input mono"
            spellcheck="false"
            :placeholder="t('config.editor.providers.proxyUrlPlaceholder')"
            :aria-label="t('config.editor.providers.proxyUrl')"
            @input="writeProxyUrl(id, ($event.target as HTMLInputElement).value)"
            @blur="blurProxyUrl(id)"
          />
        </FormRow>

        <FormRow
          vertical
          :subscription-paths="[['provider', id, 'options', 'headers']]"
          :label="t('config.editor.providers.headers')"
        >
          <KeyValueEditor
            :model-value="getStringMapAt(providerObj(id), ['options', 'headers'])"
            :env-status="envStatus"
            @update:model-value="patchHeaders(id, $event)"
          />
        </FormRow>

        <FormRow
          vertical
          :subscription-paths="[['provider', id, 'options']]"
          :label="t('config.editor.providers.extraOptions')"
          :description="t('config.editor.providers.extraOptionsDesc')"
          :can-reset="canResetExtraOptions(id)"
          @reset="resetExtraOptions(id)"
        >
          <TextAreaField
            monospace
            :rows="3"
            :model-value="readExtraOptionsText(id)"
            :error="optionsDrafts.errorOf(id)"
            :placeholder="EXTRA_OPTIONS_PLACEHOLDER"
            :label="t('config.editor.providers.extraOptions')"
            @update:model-value="updateExtraOptionsText(id, $event)"
            @blur="hasProvider(id) && optionsDrafts.blur(id)"
          />
        </FormRow>
        <FormRow
          vertical
          :subscription-paths="[['provider', id, 'whitelist']]"
          :label="t('config.editor.providers.whitelist')"
        >
          <StringListEditor
            monospace
            :model-value="getStringArrayAt(providerObj(id), ['whitelist'])"
            @update:model-value="patchList(id, 'whitelist', $event)"
          />
        </FormRow>

        <FormRow
          vertical
          :subscription-paths="[['provider', id, 'blacklist']]"
          :label="t('config.editor.providers.blacklist')"
        >
          <StringListEditor
            monospace
            :model-value="getStringArrayAt(providerObj(id), ['blacklist'])"
            @update:model-value="patchList(id, 'blacklist', $event)"
          />
        </FormRow>

        <ProviderModelsEditor
          :doc="doc"
          :read-current-doc="currentDoc"
          :provider-id="id"
          :can-prune-provider="() => canPruneProvider(id, canRename)"
          :env-status="envStatus"
          @update:doc="forwardModelsDoc(id, $event)"
        />
      </DraftCardBody>
    </div>
  </div>
</template>

<style scoped>
.section-body {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.section-body :deep(.dialog-button) {
  flex: none;
}

.section-body :deep(.dialog-button .face) {
  white-space: nowrap;
}

.top-actions {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-start;
  gap: 8px;
}

.add-panel {
  padding: 12px 14px;
  border-radius: var(--radius);
  background: var(--code-background);
  box-shadow: inset 0 0 0 1px var(--border);
}

.add-panel-footer {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 8px;
}

.empty {
  margin: 8px 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.card {
  border-radius: var(--radius);
  background: var(--code-background);
  box-shadow: inset 0 0 0 1px var(--border);
  overflow: hidden;
}

.card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 10px 14px;
}

.expand-btn {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 8px;
  flex: 1;
  min-width: 0;
  text-align: left;
}

.card-id {
  min-width: 0;
  overflow-wrap: anywhere;
  font-family: var(--font-mono);
  font-size: var(--font-size);
  font-weight: 600;
}

.card-sub {
  min-width: 0;
  overflow: hidden;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.card-body {
  padding: 4px 16px 16px;
  border-top: 1px solid var(--border);
}

.rename-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  width: 100%;
}

.rename-row .text-input {
  flex: 1 1 160px;
  min-width: 0;
}

.text-input {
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
}

.text-input.mono {
  font-family: var(--font-mono);
  font-size: var(--code-font-size);
}

.text-input:focus {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.icon-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 30px;
  height: 30px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
}

.icon-btn.danger:hover {
  background: var(--surface-hover);
  color: var(--danger-text);
}

.switch-wrap {
  display: flex;
  justify-content: flex-end;
}
</style>
