<script setup lang="ts">
// Graphical and raw JSONC editor for profiles managed by `profiles.json`.
import { computed, onBeforeUnmount, onMounted, reactive, ref, shallowRef, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { parseJsoncObject } from '../../config/jsonc.ts'
import { cloneJson, formatJson, isPlainObject, type JsonObject } from '../../config/jsonPatch.ts'
import { provideConfigSubEditorHost } from '../../config/subEditorState.ts'
import { describeError } from '../../errorMessage.ts'
import type { IconKey } from '../../icons/generated/icons.ts'
import { RefError } from '../../net/connection.ts'
import type {
  ConfigFileEntry,
  ConfigFilesInfo,
  ConfigSubscription,
  ConfigSubscriptionInput,
} from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
import { useDialogsStore, type ConfigSectionId } from '../../stores/dialogs.ts'
import { useNoticesStore } from '../../stores/notices.ts'
import { useUpdateStore } from '../../stores/update.ts'
import { useWorkspaceStore } from '../../stores/workspace.ts'
import AnimatedIcon from '../AnimatedIcon.vue'
import Chevron from '../Chevron.vue'
import DialogButton from '../DialogButton.vue'
import Icon from '../Icon.vue'
import Segmented from '../Segmented.vue'
import ScrollTrack from '../ScrollTrack.vue'
import ToggleSwitch from '../ToggleSwitch.vue'
import { TextAreaField } from '../config/index.ts'
import AgentsSection from '../config/sections/AgentsSection.vue'
import CommandsSection from '../config/sections/CommandsSection.vue'
import GeneralSection from '../config/sections/GeneralSection.vue'
import McpSection from '../config/sections/McpSection.vue'
import PermissionsSection from '../config/sections/PermissionsSection.vue'
import ProvidersSection from '../config/sections/ProvidersSection.vue'

type EditorMode = 'visual' | 'json'
type CreateMode = 'local' | 'url'

interface SubscriptionFormState {
  url: string
  name: string
  autoUpdate: boolean
  intervalRaw: string
  updateOnStartup: boolean
}

type PendingDirtyAction =
  | { kind: 'close' }
  | { kind: 'select'; file: string }
  | { kind: 'activate'; file: string }
  | { kind: 'reload' }
  | { kind: 'openCreate' }
  | { kind: 'openSubscribe' }
  | { kind: 'editSubscription' }
  | { kind: 'unlinkSubscription'; file: string }

const INTERVAL_PRESETS = [15, 60, 360, 1440] as const
const DEFAULT_INTERVAL_MINUTES = 60
const MIN_INTERVAL_MINUTES = 5
const WINDOWS_ABS_PATH_RE = /^[a-zA-Z]:[\\/]/

const NAV_ITEMS: readonly { id: ConfigSectionId; icon: IconKey }[] = [
  { id: 'general', icon: 'file-text-16' },
  { id: 'providers', icon: 'model-16' },
  { id: 'agents', icon: 'agent-16' },
  { id: 'permissions', icon: 'lock-16' },
  { id: 'mcp', icon: 'mcp-16' },
  { id: 'commands', icon: 'terminal-16' },
]
const props = withDefaults(defineProps<{ section?: ConfigSectionId }>(), {
  section: undefined,
})

const { t, locale } = useI18n()
const connection = useConnectionStore()
const workspace = useWorkspaceStore()
const dialogs = useDialogsStore()
const notices = useNoticesStore()

const update = useUpdateStore()
const activeSection = ref<ConfigSectionId>(props.section ?? 'general')
const editorMode = ref<EditorMode>('visual')
const paneEl = useTemplateRef<HTMLElement>('paneEl')
const jsonPaneEl = useTemplateRef<HTMLElement>('jsonPaneEl')
const profileSelectEl = useTemplateRef<HTMLSelectElement>('profileSelectEl')
const loading = ref(true)
const busy = ref(false)
const actionError = ref<string | null>(null)

const filesInfo = shallowRef<ConfigFilesInfo>()
const savedRawText = ref('')
const rawText = ref('')
const doc = shallowRef<JsonObject>({})
const jsonParseError = ref<string | null>(null)

const creatingProfile = ref(false)
const createMode = ref<CreateMode>('local')
const newProfileLabel = ref('')
const newProfileFile = ref('')
const cloneCurrent = ref(true)
const createSub = reactive<SubscriptionFormState>({
  url: '',
  name: '',
  autoUpdate: true,
  intervalRaw: String(DEFAULT_INTERVAL_MINUTES),
  updateOnStartup: true,
})
const createSubError = ref<string | null>(null)

const editingSubscription = ref(false)
const editSub = reactive<SubscriptionFormState>({
  url: '',
  name: '',
  autoUpdate: true,
  intervalRaw: String(DEFAULT_INTERVAL_MINUTES),
  updateOnStartup: true,
})
const editSubError = ref<string | null>(null)

const confirmingDelete = ref(false)
const pendingDirtyAction = ref<PendingDirtyAction | null>(null)
const subEditors = provideConfigSubEditorHost()

watch(
  () => props.section,
  (next) => {
    if (next) activeSection.value = next
  },
)

const dirty = computed(
  () => !loading.value && (rawText.value !== savedRawText.value || subEditors.hasUncommittedDraft.value),
)
const canSave = computed(
  () =>
    !loading.value &&
    !busy.value &&
    !subEditors.hasValidationError.value &&
    (rawText.value !== savedRawText.value || subEditors.hasCommittableDraft.value),
)

const modeOptions = computed(() => [
  { value: 'visual' as const, label: t('config.editor.modeVisual') },
  { value: 'json' as const, label: t('config.editor.modeJson') },
])

const createModeOptions = computed(() => [
  { value: 'local' as const, label: t('config.editor.createModeLocal') },
  { value: 'url' as const, label: t('config.editor.createModeUrl') },
])

const files = computed<readonly ConfigFileEntry[]>(() => filesInfo.value?.files ?? [])
const selectedFile = computed(() => filesInfo.value?.selected_file ?? 'ref.json')
const activeEntry = computed(() => files.value.find((entry) => entry.active))
const selectedEntry = computed(() => files.value.find((entry) => entry.file === selectedFile.value))
const selectedSubscription = computed<ConfigSubscription | null>(
  () => selectedEntry.value?.subscription ?? null,
)
const subscriptionHostText = computed(() => subscriptionHost(selectedSubscription.value?.url ?? ''))
const isExternal = computed(() => selectedEntry.value?.is_external === true)
const otherProfileCount = computed(() => files.value.filter((entry) => !entry.active).length)
const canDelete = computed(
  () => (selectedEntry.value?.exists ?? false) || isExternal.value || otherProfileCount.value > 0,
)

const deletePromptText = computed(() => {
  if (isExternal.value) {
    return t('config.editor.confirmDeleteExternal', { file: selectedFile.value })
  }
  if (selectedEntry.value?.active) {
    return otherProfileCount.value > 0
      ? t('config.editor.confirmDeleteActiveWithBackup', { file: selectedFile.value })
      : t('config.editor.confirmDeleteActiveReset', { file: selectedFile.value })
  }
  return t('config.editor.confirmDeleteBackup', { file: selectedFile.value })
})

const deleteConfirmLabel = computed(() =>
  isExternal.value ? t('config.editor.removeProfile') : t('config.editor.deleteProfile'),
)

const reloadLabel = computed(() => {
  if (selectedEntry.value?.active) return t('config.editor.reload')
  if (selectedSubscription.value) return t('config.editor.reloadSubscription')
  return t('config.editor.reloadFile')
})

const subscriptionScheduleText = computed(() => {
  const sub = selectedSubscription.value
  if (!sub) return ''
  return sub.auto_update
    ? t('config.editor.subscription.scheduleAuto', { minutes: sub.interval_minutes })
    : t('config.editor.subscription.scheduleManual')
})

const subscriptionTimestampText = computed(() => {
  const sub = selectedSubscription.value
  if (!sub) return null
  if (sub.last_updated_at) {
    return t('config.editor.subscription.lastUpdated', { time: formatTimestamp(sub.last_updated_at) })
  }
  if (sub.last_checked_at) {
    return t('config.editor.subscription.lastChecked', { time: formatTimestamp(sub.last_checked_at) })
  }
  return null
})

const subscriptionTimestampTitle = computed(() => {
  const sub = selectedSubscription.value
  if (!sub) return undefined
  const ms = sub.last_updated_at ?? sub.last_checked_at
  return ms ? new Date(ms).toLocaleString(locale.value) : undefined
})

const footerPath = computed(() => {
  const info = filesInfo.value
  if (!info) return ''
  const isAbsolute = info.selected_file.startsWith('/') || WINDOWS_ABS_PATH_RE.test(info.selected_file)
  if (isExternal.value || isAbsolute) return info.selected_file
  return `${info.config_dir}/${info.selected_file}`
})

function formatIntervalPreset(minutes: number): string {
  return minutes < 60 ? `${minutes}m` : `${minutes / 60}h`
}

function formatTimestamp(ms: number): string {
  return new Date(ms).toLocaleString(locale.value, {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  })
}

function subscriptionHost(rawUrl: string): string {
  const trimmed = rawUrl.trim()
  if (trimmed === '') return ''
  let authority = trimmed.replace(/^[a-z][a-z\d+.-]*:\/\//i, '')
  const pathEnd = authority.search(/[/?#]/)
  if (pathEnd >= 0) authority = authority.slice(0, pathEnd)
  const atIndex = authority.lastIndexOf('@')
  if (atIndex >= 0) authority = authority.slice(atIndex + 1)
  return authority
}

function isValidSubscriptionUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw.trim())
    return (parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname.length > 0
  } catch {
    return false
  }
}

function validateSubscriptionForm(form: SubscriptionFormState): string | null {
  if (form.url.trim() === '') return t('config.editor.subscription.urlRequired')
  if (!isValidSubscriptionUrl(form.url)) return t('config.editor.subscription.urlInvalid')
  if (!form.autoUpdate) return null
  const trimmedInterval = form.intervalRaw.trim()
  const parsed = trimmedInterval === '' ? Number.NaN : Number(trimmedInterval)
  if (!Number.isInteger(parsed) || parsed < MIN_INTERVAL_MINUTES) {
    return t('config.editor.subscription.intervalMin', { min: MIN_INTERVAL_MINUTES })
  }
  return null
}

function resolveIntervalMinutes(intervalRaw: string): number {
  const trimmed = intervalRaw.trim()
  if (trimmed === '') return DEFAULT_INTERVAL_MINUTES
  const parsed = Number(trimmed)
  if (!Number.isInteger(parsed) || parsed < MIN_INTERVAL_MINUTES) return DEFAULT_INTERVAL_MINUTES
  return parsed
}

function buildSubscriptionInput(form: SubscriptionFormState): ConfigSubscriptionInput {
  const trimmedName = form.name.trim()
  return {
    ...(trimmedName !== '' ? { name: trimmedName } : {}),
    url: form.url.trim(),
    auto_update: form.autoUpdate,
    interval_minutes: resolveIntervalMinutes(form.intervalRaw),
    update_on_startup: form.updateOnStartup,
  }
}

function resetSubscriptionForm(
  target: SubscriptionFormState,
  sub?: ConfigSubscription | null,
  fallbackName = '',
): void {
  target.url = sub?.url ?? ''
  target.name = sub?.name ?? fallbackName
  target.autoUpdate = sub?.auto_update ?? true
  target.intervalRaw = String(sub?.interval_minutes ?? DEFAULT_INTERVAL_MINUTES)
  target.updateOnStartup = sub?.update_on_startup ?? true
}

function isPresetActive(form: SubscriptionFormState, preset: number): boolean {
  const trimmed = form.intervalRaw.trim()
  return trimmed !== '' && Number(trimmed) === preset
}

function selectCreatePreset(preset: number): void {
  createSub.intervalRaw = String(preset)
  createSubError.value = null
}

function selectEditPreset(preset: number): void {
  editSub.intervalRaw = String(preset)
  editSubError.value = null
}

function onCreateIntervalInput(event: Event): void {
  createSub.intervalRaw = (event.target as HTMLInputElement).value
  createSubError.value = null
}

function onEditIntervalInput(event: Event): void {
  editSub.intervalRaw = (event.target as HTMLInputElement).value
  editSubError.value = null
}

function formatProfileOption(entry: ConfigFileEntry): string {
  const title = entry.label ? `${entry.label} (${entry.file})` : entry.file
  const activeBadge = entry.active ? ` ${t('config.editor.activeBadge')}` : ''
  const remoteBadge = entry.subscription ? ` [${t('config.editor.remoteBadge')}]` : ''
  const externalBadge = entry.is_external ? ` [${t('config.editor.externalBadge')}]` : ''
  const summary = entry.summary ? ` — ${entry.summary}` : ''
  return `${title}${activeBadge}${remoteBadge}${externalBadge}${summary}`
}

function saveNoticeText(targetFile: string, wasActive: boolean, detached: boolean): string {
  if (detached) {
    return wasActive
      ? t('config.editor.savedActiveDetached', { file: targetFile })
      : t('config.editor.savedDetached', { file: targetFile })
  }
  return wasActive
    ? t('config.editor.saved', { file: targetFile })
    : t('config.editor.savedBackup', { file: targetFile })
}

function applyFilesInfo(info: ConfigFilesInfo): void {
  filesInfo.value = info
  savedRawText.value = info.raw_text
  rawText.value = info.raw_text
  actionError.value = null
  confirmingDelete.value = false
  creatingProfile.value = false
  editingSubscription.value = false
  createSubError.value = null
  editSubError.value = null
  pendingDirtyAction.value = null
  subEditors.notifyExternalReset()
  if (info.parse_error) {
    jsonParseError.value = info.parse_error
    doc.value = {}
    editorMode.value = 'json'
    return
  }
  jsonParseError.value = null
  doc.value = isPlainObject(info.parsed) ? cloneJson(info.parsed) : {}
}
async function fetchInitial(): Promise<void> {
  loading.value = true
  actionError.value = null
  try {
    const info = await connection.getConfigFiles(undefined, workspace.effectiveCwd)
    applyFilesInfo(info)
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    loading.value = false
  }
}

function onUpdateDoc(nextDoc: JsonObject): void {
  doc.value = nextDoc
  rawText.value = formatJson(nextDoc)
  jsonParseError.value = null
}

function onUpdateRawText(nextRaw: string): void {
  rawText.value = nextRaw
  if (jsonParseError.value !== null) {
    const check = parseJsoncObject(nextRaw)
    if (check.ok) jsonParseError.value = null
  }
}

function switchEditorMode(target: EditorMode): void {
  if (target === editorMode.value) return
  if (target === 'json') {
    editorMode.value = 'json'
    return
  }
  const parsed = parseJsoncObject(rawText.value)
  if (!parsed.ok) {
    jsonParseError.value = parsed.rootNotObject ? t('config.editor.rootMustBeObject') : parsed.error
    return
  }
  doc.value = parsed.value
  jsonParseError.value = null
  subEditors.notifyExternalReset()
  editorMode.value = 'visual'
}

function discardEdits(): void {
  const info = filesInfo.value
  if (!info) return
  rawText.value = savedRawText.value
  actionError.value = null
  subEditors.notifyExternalReset()
  if (info.parse_error) {
    jsonParseError.value = info.parse_error
    doc.value = {}
    editorMode.value = 'json'
    return
  }
  jsonParseError.value = null
  doc.value = isPlainObject(info.parsed) ? cloneJson(info.parsed) : {}
}

function guardDirty(action: PendingDirtyAction): boolean {
  if (!dirty.value) return true
  pendingDirtyAction.value = action
  confirmingDelete.value = false
  creatingProfile.value = false
  editingSubscription.value = false
  return false
}

async function confirmDiscardAndProceed(): Promise<void> {
  const action = pendingDirtyAction.value
  pendingDirtyAction.value = null
  if (!action) return
  if (action.kind === 'close') {
    dialogs.close()
    return
  }
  discardEdits()
  if (action.kind === 'select') {
    await loadProfile(action.file)
    return
  }
  if (action.kind === 'activate') {
    await activateProfile(action.file)
    return
  }
  if (action.kind === 'reload') {
    await reloadCurrent()
    return
  }
  if (action.kind === 'openCreate') {
    showCreateBar()
    return
  }
  if (action.kind === 'openSubscribe' || action.kind === 'editSubscription') {
    showSubscriptionEditor()
    return
  }
  await unlinkSubscription(action.file)
}
function onProfileSelectChange(event: Event): void {
  const select = event.target as HTMLSelectElement
  const targetFile = select.value
  if (targetFile === selectedFile.value) return
  if (!guardDirty({ kind: 'select', file: targetFile })) {
    select.value = selectedFile.value
    return
  }
  void loadProfile(targetFile)
}

async function loadProfile(file: string): Promise<void> {
  busy.value = true
  actionError.value = null
  try {
    const info = await connection.getConfigFiles(file, workspace.effectiveCwd)
    applyFilesInfo(info)
  } catch (error) {
    actionError.value = describeError(error)
    if (profileSelectEl.value) profileSelectEl.value.value = selectedFile.value
  } finally {
    busy.value = false
  }
}

function requestActivateProfile(): void {
  const target = selectedEntry.value
  if (!target || target.active) return
  if (!guardDirty({ kind: 'activate', file: target.file })) return
  void activateProfile(target.file)
}

async function activateProfile(file: string): Promise<void> {
  busy.value = true
  actionError.value = null
  try {
    const info = await connection.selectConfigFile(file, workspace.effectiveCwd)
    applyFilesInfo(info)
    notices.push('info', t('config.editor.activated'))
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    busy.value = false
  }
}

function showCreateBar(): void {
  confirmingDelete.value = false
  editingSubscription.value = false
  createMode.value = 'local'
  newProfileLabel.value = ''
  newProfileFile.value = ''
  cloneCurrent.value = true
  resetSubscriptionForm(createSub)
  createSubError.value = null
  creatingProfile.value = true
}

function openCreateBar(): void {
  if (!guardDirty({ kind: 'openCreate' })) return
  showCreateBar()
}

function switchCreateMode(next: CreateMode): void {
  createMode.value = next
  createSubError.value = null
}

async function submitCreateProfile(): Promise<void> {
  const trimmedFile = newProfileFile.value.trim()
  const isUrlMode = createMode.value === 'url'
  if (isUrlMode) {
    const validationError = validateSubscriptionForm(createSub)
    if (validationError) {
      createSubError.value = validationError
      return
    }
    createSubError.value = null
  }

  busy.value = true
  actionError.value = null
  try {
    const trimmedLabel = (isUrlMode ? createSub.name : newProfileLabel.value).trim()
    const info = await connection.createConfigFile({
      ...(trimmedLabel !== '' ? { label: trimmedLabel } : {}),
      ...(trimmedFile !== '' ? { file: trimmedFile } : {}),
      cloneCurrent: isUrlMode ? false : cloneCurrent.value,
      ...(isUrlMode ? { subscription: buildSubscriptionInput(createSub) } : {}),
      cwd: workspace.effectiveCwd,
    })
    applyFilesInfo(info)
    if (isUrlMode) {
      notices.push('info', t('config.editor.createdSubscription', { file: info.selected_file }))
      return
    }
    const createdEntry = info.files.find((entry) => entry.file === info.selected_file)
    notices.push(
      'info',
      createdEntry?.active
        ? t('config.editor.createdActive', { file: info.selected_file })
        : t('config.editor.createdBackup', { file: info.selected_file }),
    )
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    busy.value = false
  }
}

function showSubscriptionEditor(): void {
  confirmingDelete.value = false
  creatingProfile.value = false
  resetSubscriptionForm(editSub, selectedSubscription.value, selectedEntry.value?.label ?? '')
  editSubError.value = null
  editingSubscription.value = true
}

function requestOpenSubscriptionEditor(): void {
  const kind = selectedSubscription.value ? 'editSubscription' : 'openSubscribe'
  if (!guardDirty({ kind })) return
  showSubscriptionEditor()
}

async function submitSubscriptionEdit(): Promise<void> {
  const validationError = validateSubscriptionForm(editSub)
  if (validationError) {
    editSubError.value = validationError
    return
  }
  editSubError.value = null
  busy.value = true
  actionError.value = null
  try {
    const info = await connection.setConfigSubscription(
      selectedFile.value,
      buildSubscriptionInput(editSub),
      workspace.effectiveCwd,
    )
    applyFilesInfo(info)
    notices.push('info', t('config.editor.subscription.saved'))
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    busy.value = false
  }
}

function requestUnlinkSubscription(): void {
  if (!selectedSubscription.value) return
  if (!guardDirty({ kind: 'unlinkSubscription', file: selectedFile.value })) return
  void unlinkSubscription(selectedFile.value)
}

async function unlinkSubscription(file: string): Promise<void> {
  busy.value = true
  actionError.value = null
  try {
    const info = await connection.setConfigSubscription(file, null, workspace.effectiveCwd)
    applyFilesInfo(info)
    notices.push('info', t('config.editor.subscription.unlinked'))
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    busy.value = false
  }
}

function requestDeleteProfile(): void {
  if (!canDelete.value) return
  creatingProfile.value = false
  editingSubscription.value = false
  pendingDirtyAction.value = null
  confirmingDelete.value = true
}

async function confirmDeleteProfile(): Promise<void> {
  busy.value = true
  actionError.value = null
  const targetFile = selectedFile.value
  const wasActive = selectedEntry.value?.active ?? false
  const wasExternal = isExternal.value
  try {
    const info = await connection.deleteConfigFile(targetFile, workspace.effectiveCwd)
    applyFilesInfo(info)
    if (wasExternal) {
      notices.push('info', t('config.editor.removedExternal', { file: targetFile }))
      return
    }
    notices.push(
      'info',
      wasActive
        ? t('config.editor.deletedActive', { file: targetFile })
        : t('config.editor.deletedBackup', { file: targetFile }),
    )
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    busy.value = false
  }
}

function requestReload(): void {
  if (!guardDirty({ kind: 'reload' })) return
  void reloadCurrent()
}

async function refreshFilesAfterReload(currentFile: string): Promise<ConfigFilesInfo> {
  try {
    return await connection.getConfigFiles(currentFile, workspace.effectiveCwd)
  } catch (error) {
    if (error instanceof RefError && error.code === 'not_found') {
      return connection.getConfigFiles(undefined, workspace.effectiveCwd)
    }
    throw error
  }
}

async function reloadCurrent(): Promise<void> {
  busy.value = true
  actionError.value = null
  const currentFile = selectedFile.value
  const isActive = selectedEntry.value?.active ?? false
  const hasSubscription = Boolean(selectedSubscription.value)
  try {
    if (isActive) {
      await connection.reloadConfig(workspace.effectiveCwd)
      update.clearReleasesCatalog()
      const info = await refreshFilesAfterReload(currentFile)
      applyFilesInfo(info)
      notices.push('info', t('command.reload.done'))
      return
    }
    if (hasSubscription) {
      const info = await connection.refreshConfigSubscription(currentFile, workspace.effectiveCwd)
      applyFilesInfo(info)
      notices.push('info', t('config.editor.subscription.refreshed', { file: currentFile }))
      return
    }
    const info = await refreshFilesAfterReload(currentFile)
    applyFilesInfo(info)
    notices.push('info', t('config.editor.reloadedFile', { file: currentFile }))
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    busy.value = false
  }
}

async function save(): Promise<void> {
  if (loading.value || busy.value || !filesInfo.value) return
  subEditors.flushPendingDrafts()
  if (!canSave.value || rawText.value === savedRawText.value) return
  const parsed = parseJsoncObject(rawText.value)
  if (!parsed.ok) {
    jsonParseError.value = parsed.rootNotObject ? t('config.editor.rootMustBeObject') : parsed.error
    return
  }
  jsonParseError.value = null
  busy.value = true
  actionError.value = null
  const targetFile = filesInfo.value.selected_file
  const wasActive = selectedEntry.value?.active ?? false
  const wasSubscribed = Boolean(selectedSubscription.value)
  try {
    const info = await connection.saveConfigFile(targetFile, rawText.value, workspace.effectiveCwd)
    const updatedEntry = info.files.find((entry) => entry.file === targetFile)
    const detached = wasSubscribed && !updatedEntry?.subscription
    applyFilesInfo(info)
    notices.push('info', saveNoticeText(targetFile, wasActive, detached))
  } catch (error) {
    actionError.value = describeError(error)
  } finally {
    busy.value = false
  }
}
function onWindowKeydown(event: KeyboardEvent): void {
  const isSave = (event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === 's'
  if (!isSave) return
  event.preventDefault()
  void save()
}

onMounted(() => {
  dialogs.setCloseGuard(() => guardDirty({ kind: 'close' }))
  window.addEventListener('keydown', onWindowKeydown)
  void fetchInitial()
})

onBeforeUnmount(() => {
  dialogs.setCloseGuard(undefined)
  window.removeEventListener('keydown', onWindowKeydown)
})
</script>

<template>
  <section class="config-dialog" role="dialog" aria-modal="true" :aria-label="t('config.editor.title')">
    <header class="topbar">
      <div class="profile-group">
        <div class="profile-select-wrap">
          <select
            ref="profileSelectEl"
            class="profile-select"
            :value="selectedFile"
            :disabled="loading || busy || files.length === 0"
            :aria-label="t('config.editor.profileLabel')"
            @change="onProfileSelectChange"
          >
            <option v-for="entry in files" :key="entry.file" :value="entry.file">
              {{ formatProfileOption(entry) }}
            </option>
          </select>
          <Chevron :size="12" class="select-chevron" />
        </div>

        <button
          v-if="selectedEntry && !selectedEntry.active"
          type="button"
          class="tool-btn primary"
          :disabled="loading || busy"
          :title="t('config.editor.setActiveHint')"
          @click="requestActivateProfile"
        >
          <span>{{ t('config.editor.setActive') }}</span>
        </button>
        <button
          type="button"
          class="tool-btn"
          :disabled="loading || busy"
          :title="t('config.editor.newProfile')"
          @click="openCreateBar"
        >
          <AnimatedIcon name="plus" :size="16" />
          <span>{{ t('config.editor.newProfile') }}</span>
        </button>

        <button
          v-if="selectedEntry && !selectedSubscription"
          type="button"
          class="tool-btn subscribe-btn"
          :disabled="loading || busy"
          :title="t('config.editor.subscription.subscribe')"
          @click="requestOpenSubscriptionEditor"
        >
          <Icon icon="globe-16" />
          <span>{{ t('config.editor.subscription.subscribe') }}</span>
        </button>

        <button
          type="button"
          class="tool-btn icon-only danger"
          :disabled="loading || busy || !canDelete"
          :aria-label="deleteConfirmLabel"
          :title="deleteConfirmLabel"
          @click="requestDeleteProfile"
        >
          <AnimatedIcon name="trash" :size="16" />
        </button>

        <button
          type="button"
          class="tool-btn icon-only"
          :disabled="loading || busy"
          :aria-label="reloadLabel"
          :title="reloadLabel"
          @click="requestReload"
        >
          <AnimatedIcon name="retry" />
        </button>
      </div>

      <div class="topbar-right">
        <Segmented
          :model-value="editorMode"
          :options="modeOptions"
          :label="t('config.editor.modeLabel')"
          @update:model-value="switchEditorMode"
        />
        <button
          type="button"
          class="close-btn"
          :aria-label="t('dialog.close')"
          @click="dialogs.requestClose()"
        >
          <AnimatedIcon name="close" />
        </button>
      </div>
    </header>

    <div v-if="pendingDirtyAction" class="prompt-bar warn" role="alert">
      <div class="prompt-text">
        <strong>{{ t('config.editor.unsavedPrompt') }}</strong>
        <span>{{ t('config.editor.unsavedHint') }}</span>
      </div>
      <div class="prompt-actions">
        <DialogButton small :label="t('dialog.cancel')" @click="pendingDirtyAction = null" />
        <DialogButton
          small
          kind="danger"
          :label="t('config.editor.discard')"
          @click="confirmDiscardAndProceed"
        />
      </div>
    </div>

    <div v-if="creatingProfile" class="prompt-bar neutral create-bar">
      <div class="create-header">
        <Segmented
          :model-value="createMode"
          :options="createModeOptions"
          :label="t('config.editor.createModeLabel')"
          @update:model-value="switchCreateMode"
        />
        <div class="prompt-actions">
          <DialogButton small :label="t('dialog.cancel')" @click="creatingProfile = false" />
          <DialogButton
            small
            kind="primary"
            :label="t('config.editor.create')"
            :disabled="busy"
            @click="submitCreateProfile"
          />
        </div>
      </div>

      <div v-if="createMode === 'local'" class="create-row">
        <input
          v-model="newProfileLabel"
          type="text"
          class="inline-input"
          spellcheck="false"
          :placeholder="t('config.editor.newProfileNamePlaceholder')"
          :aria-label="t('config.editor.newProfileNamePlaceholder')"
          @keydown.enter.prevent="!$event.isComposing && submitCreateProfile()"
        />
        <input
          v-model="newProfileFile"
          type="text"
          class="inline-input file-input"
          spellcheck="false"
          :placeholder="t('config.editor.newProfileFilePlaceholder')"
          :aria-label="t('config.editor.newProfileFilePlaceholder')"
          @keydown.enter.prevent="!$event.isComposing && submitCreateProfile()"
        />
        <label class="clone-toggle">
          <span>{{ t('config.editor.cloneCurrent') }}</span>
          <ToggleSwitch v-model="cloneCurrent" :label="t('config.editor.cloneCurrent')" />
        </label>
      </div>

      <div v-else class="sub-form">
        <div class="sub-form-row">
          <input
            v-model="createSub.url"
            type="url"
            class="inline-input sub-url-input"
            spellcheck="false"
            :placeholder="t('config.editor.subscription.urlPlaceholder')"
            :aria-label="t('config.editor.subscription.urlLabel')"
            @input="createSubError = null"
            @keydown.enter.prevent="!$event.isComposing && submitCreateProfile()"
          />
          <input
            v-model="createSub.name"
            type="text"
            class="inline-input sub-name-input"
            spellcheck="false"
            :placeholder="t('config.editor.subscription.namePlaceholder')"
            :aria-label="t('config.editor.subscription.nameLabel')"
            @keydown.enter.prevent="!$event.isComposing && submitCreateProfile()"
          />
          <input
            v-model="newProfileFile"
            type="text"
            class="inline-input file-input"
            spellcheck="false"
            :placeholder="t('config.editor.newProfileFilePlaceholder')"
            :aria-label="t('config.editor.newProfileFilePlaceholder')"
            @keydown.enter.prevent="!$event.isComposing && submitCreateProfile()"
          />
        </div>
        <div class="sub-form-row">
          <label class="clone-toggle">
            <span>{{ t('config.editor.subscription.autoUpdate') }}</span>
            <ToggleSwitch
              v-model="createSub.autoUpdate"
              :label="t('config.editor.subscription.autoUpdate')"
              @update:model-value="createSubError = null"
            />
          </label>
          <template v-if="createSub.autoUpdate">
            <div class="interval-presets">
              <button
                v-for="preset in INTERVAL_PRESETS"
                :key="preset"
                type="button"
                class="preset-btn"
                :class="{ active: isPresetActive(createSub, preset) }"
                :aria-pressed="isPresetActive(createSub, preset)"
                @click="selectCreatePreset(preset)"
              >
                {{ formatIntervalPreset(preset) }}
              </button>
            </div>
            <label class="interval-custom">
              <span>{{ t('config.editor.subscription.intervalLabel') }}</span>
              <input
                type="number"
                class="inline-input interval-input"
                step="1"
                :value="createSub.intervalRaw"
                :min="MIN_INTERVAL_MINUTES"
                :aria-label="t('config.editor.subscription.intervalLabel')"
                @input="onCreateIntervalInput"
              />
            </label>
            <label class="clone-toggle">
              <span>{{ t('config.editor.subscription.updateOnStartup') }}</span>
              <ToggleSwitch
                v-model="createSub.updateOnStartup"
                :label="t('config.editor.subscription.updateOnStartup')"
              />
            </label>
          </template>
        </div>
        <div v-if="createSubError" class="sub-form-error" role="alert">{{ createSubError }}</div>
      </div>
    </div>

    <div v-if="editingSubscription" class="prompt-bar neutral sub-editor">
      <div class="sub-form">
        <div class="sub-form-row">
          <input
            v-model="editSub.url"
            type="url"
            class="inline-input sub-url-input"
            spellcheck="false"
            :placeholder="t('config.editor.subscription.urlPlaceholder')"
            :aria-label="t('config.editor.subscription.urlLabel')"
            @input="editSubError = null"
            @keydown.enter.prevent="!$event.isComposing && submitSubscriptionEdit()"
          />
          <input
            v-model="editSub.name"
            type="text"
            class="inline-input sub-name-input"
            spellcheck="false"
            :placeholder="t('config.editor.subscription.namePlaceholder')"
            :aria-label="t('config.editor.subscription.nameLabel')"
            @keydown.enter.prevent="!$event.isComposing && submitSubscriptionEdit()"
          />
          <div class="prompt-actions">
            <DialogButton small :label="t('dialog.cancel')" @click="editingSubscription = false" />
            <DialogButton
              small
              kind="primary"
              :label="t('config.editor.subscription.save')"
              :disabled="busy"
              @click="submitSubscriptionEdit"
            />
          </div>
        </div>
        <div class="sub-form-row">
          <label class="clone-toggle">
            <span>{{ t('config.editor.subscription.autoUpdate') }}</span>
            <ToggleSwitch
              v-model="editSub.autoUpdate"
              :label="t('config.editor.subscription.autoUpdate')"
              @update:model-value="editSubError = null"
            />
          </label>
          <template v-if="editSub.autoUpdate">
            <div class="interval-presets">
              <button
                v-for="preset in INTERVAL_PRESETS"
                :key="preset"
                type="button"
                class="preset-btn"
                :class="{ active: isPresetActive(editSub, preset) }"
                :aria-pressed="isPresetActive(editSub, preset)"
                @click="selectEditPreset(preset)"
              >
                {{ formatIntervalPreset(preset) }}
              </button>
            </div>
            <label class="interval-custom">
              <span>{{ t('config.editor.subscription.intervalLabel') }}</span>
              <input
                type="number"
                class="inline-input interval-input"
                step="1"
                :value="editSub.intervalRaw"
                :min="MIN_INTERVAL_MINUTES"
                :aria-label="t('config.editor.subscription.intervalLabel')"
                @input="onEditIntervalInput"
              />
            </label>
            <label class="clone-toggle">
              <span>{{ t('config.editor.subscription.updateOnStartup') }}</span>
              <ToggleSwitch
                v-model="editSub.updateOnStartup"
                :label="t('config.editor.subscription.updateOnStartup')"
              />
            </label>
          </template>
        </div>
        <div v-if="editSubError" class="sub-form-error" role="alert">{{ editSubError }}</div>
      </div>
    </div>

    <div v-if="confirmingDelete" class="prompt-bar danger" role="alert">
      <span class="prompt-text">{{ deletePromptText }}</span>
      <div class="prompt-actions">
        <DialogButton small :label="t('dialog.cancel')" @click="confirmingDelete = false" />
        <DialogButton
          small
          kind="danger"
          :label="deleteConfirmLabel"
          :disabled="busy"
          @click="confirmDeleteProfile"
        />
      </div>
    </div>

    <div v-if="!loading && selectedSubscription" class="subscription-bar">
      <div class="sub-main">
        <div class="sub-meta">
          <Icon icon="globe-16" class="sub-icon" />
          <span class="sub-url">{{ subscriptionHostText }}</span>
          <span class="sub-pill">{{ subscriptionScheduleText }}</span>
          <span v-if="subscriptionTimestampText" class="sub-time" :title="subscriptionTimestampTitle">
            {{ subscriptionTimestampText }}
          </span>
        </div>
        <div class="sub-actions">
          <button
            type="button"
            class="sub-action-btn"
            :disabled="busy"
            @click="requestOpenSubscriptionEditor"
          >
            <Icon icon="pencil-16" />
            <span>{{ t('config.editor.subscription.edit') }}</span>
          </button>
          <button
            type="button"
            class="sub-action-btn danger"
            :disabled="busy"
            @click="requestUnlinkSubscription"
          >
            <span>{{ t('config.editor.subscription.unlink') }}</span>
          </button>
        </div>
      </div>
      <div v-if="selectedSubscription.last_error" class="sub-error" role="alert">
        <Icon icon="error-16" class="sub-icon" />
        <span>{{ selectedSubscription.last_error }}</span>
      </div>
    </div>

    <div v-if="!loading && selectedSubscription && dirty" class="banners">
      <div class="banner warn detach-warning" role="alert">
        <Icon icon="warning-16" class="banner-icon" />
        <span>{{ t('config.editor.subscription.detachWarning') }}</span>
      </div>
    </div>

    <div v-if="!loading && filesInfo" class="banners">
      <div v-if="activeEntry && !activeEntry.exists" class="banner info">
        <Icon icon="info-16" class="banner-icon" />
        <span>{{ t('config.editor.bannerNotCreated') }}</span>
      </div>
      <div v-if="filesInfo.has_jsonc_override" class="banner warn">
        <Icon icon="warning-16" class="banner-icon" />
        <span>{{ t('config.editor.bannerJsoncOverride') }}</span>
      </div>
      <div v-if="filesInfo.env_config_override" class="banner warn">
        <Icon icon="warning-16" class="banner-icon" />
        <span>{{ t('config.editor.bannerEnvOverride', { path: filesInfo.env_config_override }) }}</span>
      </div>
      <div v-if="filesInfo.project_overrides.length > 0" class="banner info">
        <Icon icon="info-16" class="banner-icon" />
        <span>
          {{ t('config.editor.bannerProjectOverrides', { files: filesInfo.project_overrides.join(', ') }) }}
        </span>
      </div>
      <div v-for="(warning, index) in filesInfo.warnings" :key="index" class="banner warn">
        <Icon icon="warning-16" class="banner-icon" />
        <span>{{ warning }}</span>
      </div>
      <div v-if="jsonParseError" class="banner error" role="alert">
        <Icon icon="error-16" class="banner-icon" />
        <span>{{ t('config.editor.bannerParseError', { error: jsonParseError }) }}</span>
      </div>
    </div>

    <div v-if="actionError" class="banners">
      <div class="banner error" role="alert">
        <Icon icon="error-16" class="banner-icon" />
        <span>{{ actionError }}</span>
      </div>
    </div>

    <div v-if="loading" class="loading-pane">{{ t('config.editor.loading') }}</div>

    <div v-else-if="editorMode === 'visual'" class="visual-layout">
      <nav class="nav" :aria-label="t('config.editor.title')">
        <button
          v-for="item in NAV_ITEMS"
          :key="item.id"
          type="button"
          class="nav-item"
          :class="{ active: activeSection === item.id }"
          @click="activeSection = item.id"
        >
          <Icon :icon="item.icon" class="nav-icon" />
          <span>{{ t(`config.editor.nav.${item.id}`) }}</span>
        </button>
      </nav>

      <div class="pane-wrap">
        <div ref="paneEl" class="pane content">
          <GeneralSection
            v-if="activeSection === 'general'"
            :doc="doc"
            :server-models="connection.config?.models ?? []"
            :server-agents="connection.config?.agents ?? []"
            @update:doc="onUpdateDoc"
          />
          <ProvidersSection
            v-else-if="activeSection === 'providers'"
            :doc="doc"
            :env-status="filesInfo?.env_status"
            @update:doc="onUpdateDoc"
          />
          <AgentsSection
            v-else-if="activeSection === 'agents'"
            :doc="doc"
            :server-models="connection.config?.models ?? []"
            @update:doc="onUpdateDoc"
          />
          <PermissionsSection
            v-else-if="activeSection === 'permissions'"
            :doc="doc"
            @update:doc="onUpdateDoc"
          />
          <McpSection
            v-else-if="activeSection === 'mcp'"
            :doc="doc"
            :env-status="filesInfo?.env_status"
            @update:doc="onUpdateDoc"
          />
          <CommandsSection
            v-else-if="activeSection === 'commands'"
            :doc="doc"
            :server-models="connection.config?.models ?? []"
            :server-agents="connection.config?.agents ?? []"
            @update:doc="onUpdateDoc"
          />
        </div>
        <ScrollTrack :target="paneEl" />
      </div>
    </div>

    <div v-else class="json-pane-wrap">
      <div ref="jsonPaneEl" class="json-pane content">
        <TextAreaField
          monospace
          :rows="18"
          :model-value="rawText"
          :label="t('config.editor.modeJson')"
          :disabled="busy"
          @update:model-value="onUpdateRawText"
        />
      </div>
      <ScrollTrack :target="jsonPaneEl" />
    </div>

    <footer class="footer">
      <span class="file-path" :title="footerPath">{{ footerPath }}</span>
      <div class="footer-actions">
        <DialogButton
          v-if="dirty"
          :label="t('config.editor.discard')"
          :disabled="busy"
          @click="discardEdits"
        />
        <DialogButton
          kind="primary"
          :label="busy ? t('config.editor.saving') : t('config.editor.save')"
          :disabled="!canSave"
          @click="save"
        />
      </div>
    </footer>
  </section>
</template>

<style scoped>
.config-dialog {
  display: flex;
  flex-direction: column;
  width: min(var(--config-dialog-width), calc(100vw - 24px));
  height: min(760px, 84vh);
  max-height: 84vh;
  overflow: hidden;
  border-radius: var(--radius-large);
  background: var(--surface);
  box-shadow:
    inset 0 0 0 1px var(--border),
    0 12px 40px #00000040;
}

.topbar {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 10px;
  min-height: var(--dialog-header-height);
  padding: 10px 14px 10px 18px;
  border-bottom: 1px solid var(--border);
}

.profile-group {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  flex: 1 1 320px;
  min-width: 0;
  gap: 6px;
}

.profile-select-wrap {
  position: relative;
  display: flex;
  align-items: center;
  flex: 1;
  min-width: 140px;
  max-width: 360px;
}

.profile-select {
  appearance: none;
  width: 100%;
  height: 32px;
  padding: 0 28px 0 10px;
  border: 0;
  outline: 0;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font: inherit;
  font-size: var(--small-font-size);
  cursor: pointer;
}

.profile-select:focus {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.select-chevron {
  position: absolute;
  right: 9px;
  color: var(--text-muted);
  pointer-events: none;
  rotate: 90deg;
}

.tool-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  height: 32px;
  padding: 0 10px;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font-size: var(--small-font-size);
  white-space: nowrap;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.tool-btn.icon-only {
  width: 32px;
  padding: 0;
  color: var(--text-muted);
}

.tool-btn:not(:disabled):hover {
  background: var(--surface-hover);
  color: var(--text);
}
.tool-btn.primary {
  background: var(--accent);
  box-shadow: none;
  color: var(--on-accent);
}

.tool-btn.primary:not(:disabled):hover {
  background: var(--accent);
  color: var(--on-accent);
  filter: brightness(1.08);
}

.tool-btn.danger:not(:disabled):hover {
  color: var(--danger-text);
}

.tool-btn:disabled {
  opacity: var(--disabled-opacity);
  cursor: default;
}

.topbar-right {
  display: flex;
  align-items: center;
  gap: 10px;
}

.close-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border-radius: 50%;
  color: var(--text-muted);
}

.close-btn:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.prompt-bar {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 10px;
  padding: 10px 18px;
  border-bottom: 1px solid var(--border);
  font-size: var(--small-font-size);
}

.prompt-bar.neutral {
  background: var(--code-background);
}

.prompt-bar.warn {
  background: var(--warning-surface);
  border-bottom-color: var(--warning-border);
  color: var(--warning-text);
}

.prompt-bar.danger {
  background: var(--error-surface);
  border-bottom-color: var(--error-border);
  color: var(--danger-text);
}

.prompt-text {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 1;
  min-width: 180px;
}

.prompt-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.inline-input {
  flex: 1;
  min-width: 160px;
  height: 32px;
  padding: 0 10px;
  border: 0;
  outline: 0;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font: inherit;
}

.clone-toggle {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--text);
  white-space: nowrap;
}

.create-bar,
.sub-editor {
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
}

.create-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
}

.create-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.file-input {
  flex: 0 1 220px;
}

.sub-form {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sub-form-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.sub-url-input {
  flex: 2 1 260px;
}

.sub-name-input {
  flex: 1 1 160px;
}

.interval-presets {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.preset-btn {
  height: 28px;
  padding: 0 9px;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text-muted);
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.preset-btn:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.preset-btn.active {
  background: var(--user-bubble);
  box-shadow: inset 0 0 0 1px var(--user-bubble-border);
  color: var(--text);
  font-weight: 500;
}

.interval-custom {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--text-muted);
  white-space: nowrap;
}

.interval-input {
  flex: none;
  width: 72px;
  min-width: 72px;
  font-variant-numeric: tabular-nums;
}

.sub-form-error {
  color: var(--danger-text);
  font-size: var(--small-font-size);
}

.subscription-bar {
  display: flex;
  flex: none;
  flex-direction: column;
  gap: 6px;
  padding: 8px 18px;
  border-bottom: 1px solid var(--border);
  background: var(--code-background);
  font-size: var(--small-font-size);
}

.sub-main {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
}

.sub-meta {
  display: flex;
  align-items: center;
  flex: 1 1 260px;
  min-width: 0;
  flex-wrap: wrap;
  gap: 8px;
}

.sub-icon {
  flex: none;
  color: var(--text-muted);
}

.sub-url {
  min-width: 0;
  max-width: 340px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  color: var(--text);
}

.sub-pill {
  flex: none;
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--surface);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text-muted);
  white-space: nowrap;
}

.sub-time {
  flex: none;
  color: var(--text-muted);
  white-space: nowrap;
}

.sub-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}

.sub-action-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 26px;
  padding: 0 9px;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font-size: var(--small-font-size);
  white-space: nowrap;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.sub-action-btn:not(:disabled):hover {
  background: var(--surface-hover);
}

.sub-action-btn.danger:not(:disabled):hover {
  color: var(--danger-text);
}

.sub-action-btn:disabled {
  opacity: var(--disabled-opacity);
  cursor: default;
}

.sub-error {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--danger-text);
  line-height: 1.4;
}

.sub-error .sub-icon {
  color: var(--danger-text);
}
.banners {
  display: flex;
  flex: none;
  flex-direction: column;
  gap: 6px;
  padding: 8px 18px 0;
}

.banner {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 7px 10px;
  border-radius: var(--radius-small);
  font-size: var(--small-font-size);
  line-height: 1.4;
}

.banner-icon {
  flex: none;
  margin-top: 1px;
}

.banner.info {
  background: var(--user-bubble);
  box-shadow: inset 0 0 0 1px var(--user-bubble-border);
  color: var(--info-text);
}

.banner.warn {
  background: var(--warning-surface);
  box-shadow: inset 0 0 0 1px var(--warning-border);
  color: var(--warning-text);
}

.banner.error {
  background: var(--error-surface);
  box-shadow: inset 0 0 0 1px var(--error-border);
  color: var(--danger-text);
}

.loading-pane {
  display: flex;
  flex: 1;
  align-items: center;
  justify-content: center;
  color: var(--text-muted);
}

.visual-layout {
  display: flex;
  flex: 1;
  min-height: 0;
}

.nav {
  display: flex;
  flex: 0 0 200px;
  flex-direction: column;
  gap: 2px;
  padding: 12px 10px;
  border-right: 1px solid var(--border);
  overflow-y: auto;
}

.nav-item {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 36px;
  padding: 0 10px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  font-size: var(--secondary-font-size);
  text-align: left;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.nav-item:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.nav-item.active {
  background: var(--user-bubble);
  box-shadow: inset 0 0 0 1px var(--user-bubble-border);
  color: var(--text);
  font-weight: 500;
}

.nav-icon {
  flex: none;
}

.pane-wrap {
  position: relative;
  display: flex;
  flex: 1;
  min-width: 0;
  min-height: 0;
}

.pane {
  flex: 1;
  min-width: 0;
  min-height: 0;
  padding: 14px 22px 22px;
  overflow-y: auto;
}

.pane.overlay-scroll-active {
  padding-right: 32px;
}

.json-pane-wrap {
  position: relative;
  display: flex;
  flex: 1;
  flex-direction: column;
  min-height: 0;
}

.json-pane {
  display: flex;
  flex: 1;
  flex-direction: column;
  min-height: 0;
  padding: 14px 18px;
  overflow-y: auto;
}

.json-pane.overlay-scroll-active {
  padding-right: 28px;
}

.json-pane :deep(.textarea-field),
.json-pane :deep(.textarea) {
  flex: 1;
  min-height: 280px;
}

.footer {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  min-height: 58px;
  padding: 8px 18px;
  border-top: 1px solid var(--border);
}

.file-path {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-muted);
  font-family: var(--font-mono);
  font-size: var(--small-font-size);
  user-select: text;
}

.footer-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}

@media (max-width: 680px) {
  .visual-layout {
    flex-direction: column;
  }

  .nav {
    flex: none;
    flex-direction: row;
    border-right: 0;
    border-bottom: 1px solid var(--border);
    overflow-x: auto;
  }

  .nav-item {
    white-space: nowrap;
  }
}
</style>
