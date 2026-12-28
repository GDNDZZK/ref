<script setup lang="ts">
// General configuration section: `$name`, `model`, `small_model`, `default_agent`, `compaction.*`,
// `retry.*`, `images.auto_resize`, `tui.{sidebar,thinking,details}`, and provider filters.
import { computed, ref, toRaw, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  getAt,
  getBooleanAt,
  getNumberAt,
  getObjectAt,
  getStringArrayAt,
  getStringAt,
  setAt,
  type JsonObject,
} from '../../../config/jsonPatch.ts'
import {
  configuredAgentOptions,
  configuredModelOptions,
  configuredVariantOptions,
  isSupportedProxyUrl,
  normalizeProseInput,
  normalizeTrimmedString,
  parseGlobalProxySetting,
  type GlobalProxyMode,
} from '../../../config/sectionHelpers.ts'
import { useConfigSubEditorReset } from '../../../config/subEditorState.ts'
import { useEditHost } from '../../../config/subscriptionEdits.ts'
import type { AgentInfo, ModelInfo } from '../../../proto/generated'
import Segmented from '../../Segmented.vue'
import ToggleSwitch from '../../ToggleSwitch.vue'
import { FormRow, ModelField, NumberField, SelectField, StringListEditor } from '../index.ts'

type TriState = 'default' | 'on' | 'off'

const props = withDefaults(
  defineProps<{
    doc: JsonObject
    serverModels?: readonly ModelInfo[]
    serverAgents?: readonly AgentInfo[]
  }>(),
  {
    serverModels: () => [],
    serverAgents: () => [],
  },
)

const emit = defineEmits<{ 'update:doc': [next: JsonObject] }>()
const { t } = useI18n()

const modelOptions = computed(() => configuredModelOptions(props.doc, props.serverModels))
const agentOptions = computed(() => configuredAgentOptions(props.doc, props.serverAgents, false))
type ModelRefKey = 'model' | 'small_model'

function splitModelRef(raw: string): { base: string; variant: string } {
  const trimmed = raw.trim()
  if (trimmed === '') return { base: '', variant: '' }
  const hash = trimmed.lastIndexOf('#')
  if (hash < 0) return { base: trimmed, variant: '' }
  return { base: trimmed.slice(0, hash).trim(), variant: trimmed.slice(hash + 1).trim() }
}

function modelRefParts(key: ModelRefKey): { base: string; variant: string } {
  return splitModelRef(getStringAt(props.doc, [key]) ?? '')
}

const modelParts = computed(() => modelRefParts('model'))
const modelVariantOptions = computed(() =>
  modelParts.value.base !== ''
    ? configuredVariantOptions(props.doc, modelParts.value.base, props.serverModels)
    : [],
)

const smallModelParts = computed(() => modelRefParts('small_model'))
const smallModelVariantOptions = computed(() =>
  smallModelParts.value.base !== ''
    ? configuredVariantOptions(props.doc, smallModelParts.value.base, props.serverModels)
    : [],
)

function updateModelRef(key: ModelRefKey, current: { base: string; variant: string }, raw: string): void {
  const trimmed = raw.trim()
  if (trimmed === '') {
    patch([key], undefined)
    return
  }
  if (trimmed.includes('#')) {
    const parts = splitModelRef(trimmed)
    if (parts.base === '') {
      patch([key], undefined)
      return
    }
    patch([key], parts.variant !== '' ? `${parts.base}#${parts.variant}` : parts.base)
    return
  }
  const next = current.base === trimmed && current.variant !== '' ? `${trimmed}#${current.variant}` : trimmed
  patch([key], next)
}

function updateModelRefVariant(
  key: ModelRefKey,
  current: { base: string; variant: string },
  raw: string,
): void {
  const base = current.base
  if (base === '') return
  const variant = raw.trim()
  patch([key], variant !== '' ? `${base}#${variant}` : base)
}
const triOptions = computed(() => [
  { value: 'default' as const, label: t('config.editor.triDefault') },
  { value: 'on' as const, label: t('config.editor.triOn') },
  { value: 'off' as const, label: t('config.editor.triOff') },
])

const customProxyMode = ref(false)
const customProxyDraft = ref<string | undefined>(undefined)
let lastEmittedDoc: JsonObject | undefined
const { hasHost, resetVersion } = useConfigSubEditorReset()
const editHost = useEditHost()

function clearCustomProxyState(): void {
  customProxyMode.value = false
  customProxyDraft.value = undefined
}

watch(
  () => props.doc,
  (nextDoc) => {
    if (toRaw(nextDoc) === toRaw(lastEmittedDoc)) return
    if (!hasHost) {
      clearCustomProxyState()
    }
  },
)

if (resetVersion) {
  watch(resetVersion, () => {
    clearCustomProxyState()
  })
}

const proxyModeOptions = computed(() => [
  { value: 'system', label: t('config.editor.general.proxySystem') },
  { value: 'none', label: t('config.editor.general.proxyNone') },
  { value: 'custom', label: t('config.editor.general.proxyCustom') },
])

const updateCheckOptions = computed(() => [
  { value: 'startup', label: t('config.editor.general.updateCheckStartup') },
  { value: 'manual', label: t('config.editor.general.updateCheckManual') },
  { value: 'off', label: t('config.editor.general.updateCheckOff') },
])

const updateCheckMode = computed(() => {
  const raw = getStringAt(props.doc, ['update', 'check'])?.trim()
  if (!raw) return 'startup'
  const lower = raw.toLowerCase()
  if (lower === 'startup' || lower === 'manual' || lower === 'off') return lower
  return raw
})

const parsedProxy = computed(() => parseGlobalProxySetting(getAt(props.doc, ['proxy'])))

const proxyMode = computed<GlobalProxyMode>(() => (customProxyMode.value ? 'custom' : parsedProxy.value.mode))

const proxyUrl = computed(() => {
  if (customProxyDraft.value !== undefined) return customProxyDraft.value
  return parsedProxy.value.mode === 'custom' ? parsedProxy.value.url : ''
})

const proxyUrlError = computed(() => {
  if (proxyMode.value !== 'custom') return undefined
  const trimmed = proxyUrl.value.trim()
  if (trimmed === '' || isSupportedProxyUrl(trimmed)) return undefined
  return t('config.editor.general.proxyUrlInvalid')
})

function emitDoc(next: JsonObject): void {
  lastEmittedDoc = next
  emit('update:doc', next)
}

function patch(path: readonly string[], value: unknown): void {
  if (value === undefined && path.length > 1 && editHost?.subscribed()) {
    // An empty parent must not turn a leaf removal into a sticky subtree removal.
    const parentPath = path.slice(0, -1)
    const parent = getObjectAt(props.doc, parentPath)
    if (parent) emitDoc(setAt(props.doc, parentPath, setAt(parent, path.slice(-1), undefined)))
    return
  }
  emitDoc(setAt(props.doc, path, value))
}

function writeProxyMode(nextMode: string): void {
  if (nextMode === 'custom') {
    customProxyMode.value = true
    const draft = (customProxyDraft.value ?? proxyUrl.value).trim()
    if (draft !== '') {
      patch(['proxy'], draft)
    }
    return
  }

  if (customProxyDraft.value === undefined && parsedProxy.value.mode === 'custom') {
    customProxyDraft.value = parsedProxy.value.url
  }
  customProxyMode.value = false

  if (nextMode === 'none') {
    patch(['proxy'], 'none')
    return
  }

  patch(['proxy'], undefined)
}

function writeProxyUrl(value: string): void {
  customProxyMode.value = true
  customProxyDraft.value = value
  const trimmed = value.trim()
  patch(['proxy'], trimmed === '' ? undefined : trimmed)
}

function blurProxyUrl(): void {
  if (customProxyDraft.value === undefined) return
  customProxyDraft.value = customProxyDraft.value.trim()
}

function resetProxy(): void {
  clearCustomProxyState()
  patch(['proxy'], undefined)
}

function writeUpdateCheck(value: string): void {
  const trimmed = value.trim()
  if (trimmed === '' || trimmed === 'startup') {
    patch(['update', 'check'], undefined)
    return
  }
  patch(['update', 'check'], trimmed)
}

function patchProseString(path: readonly string[], value: string): void {
  patch(path, normalizeProseInput(value))
}

function patchString(path: readonly string[], value: string): void {
  patch(path, normalizeTrimmedString(value))
}

function patchList(path: readonly string[], items: readonly string[]): void {
  const cleaned = items.filter((entry) => entry.trim() !== '')
  patch(path, cleaned.length > 0 ? cleaned : undefined)
}

function readTri(path: readonly string[]): TriState {
  const raw = getBooleanAt(props.doc, path)
  if (raw === true) return 'on'
  if (raw === false) return 'off'
  return 'default'
}

function writeTri(path: readonly string[], state: TriState): void {
  if (state === 'on') {
    patch(path, true)
    return
  }
  if (state === 'off') {
    patch(path, false)
    return
  }
  patch(path, undefined)
}
</script>

<template>
  <div class="section-body">
    <FormRow
      :subscription-paths="[['$name']]"
      :label="t('config.editor.general.profileName')"
      :description="t('config.editor.general.profileNameDesc')"
    >
      <input
        :value="getStringAt(doc, ['$name']) ?? ''"
        type="text"
        class="text-input"
        spellcheck="false"
        autocomplete="off"
        :placeholder="t('config.editor.general.profileNamePlaceholder')"
        :aria-label="t('config.editor.general.profileName')"
        @input="patchProseString(['$name'], ($event.target as HTMLInputElement).value)"
        @blur="patchString(['$name'], ($event.target as HTMLInputElement).value)"
      />
    </FormRow>

    <FormRow
      whole-field
      :subscription-paths="[['model']]"
      :label="t('config.editor.general.model')"
      :description="t('config.editor.general.modelDesc')"
      :can-reset="getAt(doc, ['model']) !== undefined"
      @reset="patch(['model'], undefined)"
    >
      <ModelField
        :model-value="modelParts.base"
        :options="modelOptions"
        :label="t('config.editor.general.model')"
        @update:model-value="updateModelRef('model', modelParts, $event)"
      />
    </FormRow>

    <FormRow
      whole-field
      :subscription-paths="[['model']]"
      :label="t('config.editor.general.modelVariant')"
      :description="t('config.editor.general.modelVariantDesc')"
      :can-reset="modelParts.variant !== ''"
      @reset="updateModelRefVariant('model', modelParts, '')"
    >
      <SelectField
        :model-value="modelParts.variant"
        :options="modelVariantOptions"
        :disabled="modelParts.base === ''"
        :placeholder="t('config.editor.general.modelVariantPlaceholder')"
        :label="t('config.editor.general.modelVariant')"
        editable
        monospace
        @update:model-value="updateModelRefVariant('model', modelParts, $event)"
      />
    </FormRow>

    <FormRow
      whole-field
      :subscription-paths="[['small_model']]"
      :label="t('config.editor.general.smallModel')"
      :description="t('config.editor.general.smallModelDesc')"
      :can-reset="getAt(doc, ['small_model']) !== undefined"
      @reset="patch(['small_model'], undefined)"
    >
      <ModelField
        :model-value="smallModelParts.base"
        :options="modelOptions"
        :label="t('config.editor.general.smallModel')"
        @update:model-value="updateModelRef('small_model', smallModelParts, $event)"
      />
    </FormRow>

    <FormRow
      whole-field
      :subscription-paths="[['small_model']]"
      :label="t('config.editor.general.smallModelVariant')"
      :description="t('config.editor.general.smallModelVariantDesc')"
      :can-reset="smallModelParts.variant !== ''"
      @reset="updateModelRefVariant('small_model', smallModelParts, '')"
    >
      <SelectField
        :model-value="smallModelParts.variant"
        :options="smallModelVariantOptions"
        :disabled="smallModelParts.base === ''"
        :placeholder="t('config.editor.general.smallModelVariantPlaceholder')"
        :label="t('config.editor.general.smallModelVariant')"
        editable
        monospace
        @update:model-value="updateModelRefVariant('small_model', smallModelParts, $event)"
      />
    </FormRow>

    <FormRow
      :subscription-paths="[['default_agent']]"
      :label="t('config.editor.general.defaultAgent')"
      :description="t('config.editor.general.defaultAgentDesc')"
      :can-reset="getAt(doc, ['default_agent']) !== undefined"
      @reset="patch(['default_agent'], undefined)"
    >
      <SelectField
        :model-value="getStringAt(doc, ['default_agent']) ?? ''"
        :options="agentOptions"
        placeholder="build"
        :label="t('config.editor.general.defaultAgent')"
        @update:model-value="patchString(['default_agent'], $event)"
      />
    </FormRow>

    <h3 class="sub-heading">{{ t('config.editor.general.compactionHeading') }}</h3>

    <FormRow
      :subscription-paths="[['compaction', 'auto']]"
      :label="t('config.editor.general.compactionAuto')"
      :description="t('config.editor.general.compactionAutoDesc')"
      :can-reset="getAt(doc, ['compaction', 'auto']) !== undefined"
      @reset="patch(['compaction', 'auto'], undefined)"
    >
      <div class="switch-wrap">
        <ToggleSwitch
          :model-value="getBooleanAt(doc, ['compaction', 'auto']) ?? true"
          :label="t('config.editor.general.compactionAuto')"
          @update:model-value="patch(['compaction', 'auto'], $event)"
        />
      </div>
    </FormRow>

    <FormRow
      :subscription-paths="[['compaction', 'recommend']]"
      :label="t('config.editor.general.compactionRecommend')"
      :description="t('config.editor.general.compactionRecommendDesc')"
      :can-reset="getAt(doc, ['compaction', 'recommend']) !== undefined"
      @reset="patch(['compaction', 'recommend'], undefined)"
    >
      <NumberField
        :model-value="getNumberAt(doc, ['compaction', 'recommend'])"
        :min="0.01"
        :step="0.05"
        placeholder="0.6"
        :label="t('config.editor.general.compactionRecommend')"
        @update:model-value="patch(['compaction', 'recommend'], $event)"
      />
    </FormRow>

    <FormRow
      :subscription-paths="[['compaction', 'threshold']]"
      :label="t('config.editor.general.compactionThreshold')"
      :description="t('config.editor.general.compactionThresholdDesc')"
      :can-reset="getAt(doc, ['compaction', 'threshold']) !== undefined"
      @reset="patch(['compaction', 'threshold'], undefined)"
    >
      <NumberField
        :model-value="getNumberAt(doc, ['compaction', 'threshold'])"
        :min="0.01"
        :step="0.05"
        placeholder="0.9"
        :label="t('config.editor.general.compactionThreshold')"
        @update:model-value="patch(['compaction', 'threshold'], $event)"
      />
    </FormRow>

    <h3 class="sub-heading">{{ t('config.editor.general.runtimeHeading') }}</h3>

    <FormRow
      :subscription-paths="[['retry', 'max_delay']]"
      :label="t('config.editor.general.retryMaxDelay')"
      :description="t('config.editor.general.retryMaxDelayDesc')"
      :can-reset="getAt(doc, ['retry', 'max_delay']) !== undefined"
      @reset="patch(['retry', 'max_delay'], undefined)"
    >
      <NumberField
        :model-value="getNumberAt(doc, ['retry', 'max_delay'])"
        :min="0"
        :step="10"
        placeholder="600"
        :label="t('config.editor.general.retryMaxDelay')"
        @update:model-value="patch(['retry', 'max_delay'], $event)"
      />
    </FormRow>

    <FormRow
      :subscription-paths="[['retry', 'respect_headers']]"
      :label="t('config.editor.general.retryRespectHeaders')"
      :description="t('config.editor.general.retryRespectHeadersDesc')"
      :can-reset="getAt(doc, ['retry', 'respect_headers']) !== undefined"
      @reset="patch(['retry', 'respect_headers'], undefined)"
    >
      <div class="switch-wrap">
        <ToggleSwitch
          :model-value="getBooleanAt(doc, ['retry', 'respect_headers']) ?? true"
          :label="t('config.editor.general.retryRespectHeaders')"
          @update:model-value="patch(['retry', 'respect_headers'], $event)"
        />
      </div>
    </FormRow>

    <FormRow
      :subscription-paths="[['retry', 'respect_body_fields']]"
      :label="t('config.editor.general.retryRespectBodyFields')"
      :description="t('config.editor.general.retryRespectBodyFieldsDesc')"
      :can-reset="getAt(doc, ['retry', 'respect_body_fields']) !== undefined"
      @reset="patch(['retry', 'respect_body_fields'], undefined)"
    >
      <div class="switch-wrap">
        <ToggleSwitch
          :model-value="getBooleanAt(doc, ['retry', 'respect_body_fields']) ?? true"
          :label="t('config.editor.general.retryRespectBodyFields')"
          @update:model-value="patch(['retry', 'respect_body_fields'], $event)"
        />
      </div>
    </FormRow>

    <FormRow
      :subscription-paths="[['retry', 'parse_error_text']]"
      :label="t('config.editor.general.retryParseErrorText')"
      :description="t('config.editor.general.retryParseErrorTextDesc')"
      :can-reset="getAt(doc, ['retry', 'parse_error_text']) !== undefined"
      @reset="patch(['retry', 'parse_error_text'], undefined)"
    >
      <div class="switch-wrap">
        <ToggleSwitch
          :model-value="getBooleanAt(doc, ['retry', 'parse_error_text']) ?? true"
          :label="t('config.editor.general.retryParseErrorText')"
          @update:model-value="patch(['retry', 'parse_error_text'], $event)"
        />
      </div>
    </FormRow>

    <FormRow
      :subscription-paths="[['images', 'auto_resize']]"
      :label="t('config.editor.general.imagesAutoResize')"
      :description="t('config.editor.general.imagesAutoResizeDesc')"
      :can-reset="getAt(doc, ['images', 'auto_resize']) !== undefined"
      @reset="patch(['images', 'auto_resize'], undefined)"
    >
      <div class="switch-wrap">
        <ToggleSwitch
          :model-value="getBooleanAt(doc, ['images', 'auto_resize']) ?? true"
          :label="t('config.editor.general.imagesAutoResize')"
          @update:model-value="patch(['images', 'auto_resize'], $event)"
        />
      </div>
    </FormRow>

    <FormRow
      :subscription-paths="[['proxy']]"
      :label="t('config.editor.general.proxy')"
      :description="t('config.editor.general.proxyDesc')"
      :can-reset="getAt(doc, ['proxy']) !== undefined"
      @reset="resetProxy"
    >
      <SelectField
        :model-value="proxyMode"
        :options="proxyModeOptions"
        :label="t('config.editor.general.proxy')"
        @update:model-value="writeProxyMode"
      />
    </FormRow>

    <FormRow
      v-if="proxyMode === 'custom'"
      :subscription-paths="[['proxy']]"
      :label="t('config.editor.general.proxyUrl')"
      :description="t('config.editor.general.proxyUrlDesc')"
      :error="proxyUrlError"
    >
      <input
        :value="proxyUrl"
        type="text"
        class="text-input mono"
        spellcheck="false"
        autocomplete="off"
        :placeholder="t('config.editor.general.proxyUrlPlaceholder')"
        :aria-label="t('config.editor.general.proxyUrl')"
        @input="writeProxyUrl(($event.target as HTMLInputElement).value)"
        @blur="blurProxyUrl"
      />
    </FormRow>

    <h3 class="sub-heading">{{ t('config.editor.general.updateHeading') }}</h3>

    <FormRow
      :subscription-paths="[['update', 'check']]"
      :label="t('config.editor.general.updateCheck')"
      :description="t('config.editor.general.updateCheckDesc')"
      :can-reset="getAt(doc, ['update', 'check']) !== undefined"
      @reset="patch(['update', 'check'], undefined)"
    >
      <SelectField
        :model-value="updateCheckMode"
        :options="updateCheckOptions"
        :label="t('config.editor.general.updateCheck')"
        @update:model-value="writeUpdateCheck"
      />
    </FormRow>

    <FormRow
      :subscription-paths="[['update', 'prerelease']]"
      :label="t('config.editor.general.updatePrerelease')"
      :description="t('config.editor.general.updatePrereleaseDesc')"
      :can-reset="getAt(doc, ['update', 'prerelease']) !== undefined"
      @reset="patch(['update', 'prerelease'], undefined)"
    >
      <div class="switch-wrap">
        <ToggleSwitch
          :model-value="getBooleanAt(doc, ['update', 'prerelease']) ?? false"
          :label="t('config.editor.general.updatePrerelease')"
          @update:model-value="patch(['update', 'prerelease'], $event)"
        />
      </div>
    </FormRow>

    <FormRow
      :subscription-paths="[['update', 'auto_download']]"
      :label="t('config.editor.general.updateAutoDownload')"
      :description="t('config.editor.general.updateAutoDownloadDesc')"
      :can-reset="getAt(doc, ['update', 'auto_download']) !== undefined"
      @reset="patch(['update', 'auto_download'], undefined)"
    >
      <div class="switch-wrap">
        <ToggleSwitch
          :model-value="getBooleanAt(doc, ['update', 'auto_download']) ?? false"
          :label="t('config.editor.general.updateAutoDownload')"
          @update:model-value="patch(['update', 'auto_download'], $event)"
        />
      </div>
    </FormRow>

    <h3 class="sub-heading">{{ t('config.editor.general.tuiHeading') }}</h3>

    <FormRow
      :subscription-paths="[['tui', 'sidebar']]"
      :label="t('config.editor.general.tuiSidebar')"
    >
      <Segmented
        :model-value="readTri(['tui', 'sidebar'])"
        :options="triOptions"
        :label="t('config.editor.general.tuiSidebar')"
        @update:model-value="writeTri(['tui', 'sidebar'], $event)"
      />
    </FormRow>

    <FormRow
      :subscription-paths="[['tui', 'thinking']]"
      :label="t('config.editor.general.tuiThinking')"
    >
      <Segmented
        :model-value="readTri(['tui', 'thinking'])"
        :options="triOptions"
        :label="t('config.editor.general.tuiThinking')"
        @update:model-value="writeTri(['tui', 'thinking'], $event)"
      />
    </FormRow>

    <FormRow
      :subscription-paths="[['tui', 'details']]"
      :label="t('config.editor.general.tuiDetails')"
    >
      <Segmented
        :model-value="readTri(['tui', 'details'])"
        :options="triOptions"
        :label="t('config.editor.general.tuiDetails')"
        @update:model-value="writeTri(['tui', 'details'], $event)"
      />
    </FormRow>

    <h3 class="sub-heading">{{ t('config.editor.general.providerFilterHeading') }}</h3>

    <FormRow
      vertical
      :subscription-paths="[['enabled_providers']]"
      :label="t('config.editor.general.enabledProviders')"
      :description="t('config.editor.general.enabledProvidersDesc')"
    >
      <StringListEditor
        monospace
        :model-value="getStringArrayAt(doc, ['enabled_providers'])"
        placeholder="anthropic"
        @update:model-value="patchList(['enabled_providers'], $event)"
      />
    </FormRow>

    <FormRow
      vertical
      :subscription-paths="[['disabled_providers']]"
      :label="t('config.editor.general.disabledProviders')"
      :description="t('config.editor.general.disabledProvidersDesc')"
    >
      <StringListEditor
        monospace
        :model-value="getStringArrayAt(doc, ['disabled_providers'])"
        placeholder="openai"
        @update:model-value="patchList(['disabled_providers'], $event)"
      />
    </FormRow>
  </div>
</template>

<style scoped>
.section-body {
  display: flex;
  flex-direction: column;
}

.sub-heading {
  margin: 18px 0 4px;
  padding-top: 12px;
  border-top: 1px solid var(--border);
  color: var(--text-muted);
  font-size: var(--small-font-size);
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.03em;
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
  transition: box-shadow var(--motion-standard) var(--motion-ease);
}

.text-input.mono {
  font-family: var(--font-mono);
  font-size: var(--code-font-size);
}

.text-input:focus {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.switch-wrap {
  display: flex;
  justify-content: flex-end;
}
</style>
