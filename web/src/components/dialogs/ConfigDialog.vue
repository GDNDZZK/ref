<script setup lang="ts">
// Graphical and raw JSONC editor for profiles managed by `profiles.json`.
import {
  computed,
  nextTick,
  onBeforeUnmount,
  onMounted,
  reactive,
  ref,
  shallowRef,
  useTemplateRef,
  watch,
} from 'vue'
import { useI18n } from 'vue-i18n'
import { indentedConfigPreview, readConfig, updateVisual } from '../../config/configPreview.ts'
import type { JsonObject } from '../../config/jsonPatch.ts'
import { provideConfigSubEditorHost } from '../../config/subEditorState.ts'
import {
  draftChanges,
  itemsTarget,
  provideEditHost,
  resetTarget,
  validEdits,
  validPreview,
} from '../../config/subscriptionEdits.ts'
import { highlight, type HighlightToken } from '../../highlight/highlighter.ts'
import type { IconKey } from '../../icons/generated/icons.ts'
import { RefError } from '../../net/connection.ts'
import type {
  ConfigChange,
  ConfigFileEntry,
  ConfigFilesInfo,
  ConfigResetPreview,
  ConfigSubscription,
  ConfigSubscriptionInput,
  ResetTarget,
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
import TextButton from '../TextButton.vue'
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
  | { kind: 'delete' }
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
const documentDraft = computed(() => readConfig(rawText.value))
const preview = shallowRef<ConfigResetPreview>()
const releaseIds = computed(() => preview.value?.release_ids ?? [])
const confirmingReset = ref(false)
const original = ref(false)
const tokens = shallowRef<HighlightToken[]>()
const editorKey = ref(0)
let requestSerial = 0
let draftSerial = 0
let highlightSerial = 0
let disposed = false
const verifyBeforeWriting = ref(false)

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
    if (next) switchSection(next)
  },
)

const changed = computed(() => rawText.value !== savedRawText.value || releaseIds.value.length > 0)
const dirty = computed(() => !loading.value && (changed.value || subEditors.hasUncommittedDraft.value))
const unavailable = computed(() => connection.readonly || connection.backendTooOld)
const writable = computed(() => !unavailable.value && !verifyBeforeWriting.value)
const canSave = computed(
  () =>
    !loading.value &&
    !busy.value &&
    !creatingProfile.value &&
    !editingSubscription.value &&
    !confirmingDelete.value &&
    !confirmingReset.value &&
    writable.value &&
    editable.value &&
    !subEditors.hasValidationError.value &&
    (changed.value || subEditors.hasCommittableDraft.value || missingLocal.value),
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
const edits = computed(() => {
  const data = filesInfo.value?.subscription_edits
  return selectedSubscription.value && validEdits(data) ? data : undefined
})
const missingLocal = computed(() => !selectedSubscription.value && selectedEntry.value?.exists === false)
const editable = computed(() => {
  if (!selectedEntry.value) return false
  if (!selectedSubscription.value) return !filesInfo.value?.subscription_edits
  return edits.value?.status === 'ready' || edits.value?.status === 'conflict'
})
const anchor = computed(() => readConfig(preview.value?.raw_text ?? savedRawText.value))
const changes = computed(() => {
  if (!edits.value) return []
  const marks = preview.value?.changes ?? edits.value.changes
  return draftChanges(anchor.value, documentDraft.value, marks)
})
const warnings = computed(() => {
  const messages = filesInfo.value?.warnings ?? []
  if (messages.length && files.value.some((entry) => entry.subscription)) {
    return [t('config.editor.subscription.warning')]
  }
  return messages
})
const blocked = computed(() => itemsTarget(changes.value?.filter((item) => item.blocked) ?? []))
const canReset = computed(
  () =>
    editable.value &&
    writable.value &&
    !busy.value &&
    !creatingProfile.value &&
    !editingSubscription.value &&
    !confirmingDelete.value &&
    !!changes.value,
)
const statusText = computed(() => {
  if (edits.value?.status === 'ready') return ''
  if (edits.value?.status === 'conflict') {
    return preview.value ? '' : t('config.editor.subscription.config_conflict')
  }
  if (edits.value?.status === 'trust_required') return t('config.editor.subscription.config_trust_required')
  return t('config.editor.subscription.config_unavailable')
})
provideEditHost({
  subscribed: () => !!selectedSubscription.value,
  target: (paths) => resetTarget(changes.value ?? [], paths),
  request: requestReset,
})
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
  try {
    const url = new URL(rawUrl)
    return url.protocol === 'https:' || url.protocol === 'http:' ? url.host : ''
  } catch {
    return ''
  }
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

function saveNoticeText(targetFile: string, wasActive: boolean): string {
  return wasActive
    ? t('config.editor.saved', { file: targetFile })
    : t('config.editor.savedBackup', { file: targetFile })
}

interface DraftState {
  text: string
  preview?: ConfigResetPreview
  mode: EditorMode
  section: ConfigSectionId
  start: number
  end: number
}

type ResetStep = { before: DraftState; after: DraftState }
const undo = shallowRef<ResetStep[]>([])
const redo = shallowRef<ResetStep[]>([])

function snapshot(): DraftState {
  const area = jsonPaneEl.value?.querySelector('textarea')
  return {
    text: rawText.value,
    preview: preview.value,
    mode: editorMode.value,
    section: activeSection.value,
    start: area?.selectionStart ?? 0,
    end: area?.selectionEnd ?? 0,
  }
}

function restoreDraft(state: DraftState): void {
  const serial = ++draftSerial
  rawText.value = state.text
  preview.value = state.preview
  original.value = true
  activeSection.value = state.section
  const parsed = documentDraft.value
  doc.value = parsed?.value ?? {}
  editorMode.value = parsed?.visualSafe ? state.mode : 'json'
  actionError.value = null
  jsonParseError.value = parsed ? null : t('config.editor.invalidJson')
  confirmingReset.value = false
  pendingDirtyAction.value = null
  subEditors.notifyExternalReset()
  // A fresh input starts a native undo stack on this side of the reset boundary.
  editorKey.value++
  void nextTick(() => {
    if (serial !== draftSerial || disposed) return
    jsonPaneEl.value?.querySelector('textarea')?.setSelectionRange(state.start, state.end)
  })
}

function discardEdits(): void {
  undo.value = []
  redo.value = []
  restoreDraft({ ...snapshot(), text: savedRawText.value, preview: undefined, start: 0, end: 0 })
  original.value = false
  if (filesInfo.value?.parse_error) {
    jsonParseError.value = t('config.editor.invalidJson')
    editorMode.value = 'json'
  }
}

function applyFilesInfo(info: ConfigFilesInfo): void {
  if (!info.files.some((entry) => entry.file === info.selected_file)) throw stale()
  filesInfo.value = info
  savedRawText.value = info.raw_text
  verifyBeforeWriting.value = false
  confirmingDelete.value = false
  creatingProfile.value = false
  editingSubscription.value = false
  resetSubscriptionForm(editSub)
  resetSubscriptionForm(createSub)
  createSubError.value = null
  editSubError.value = null
  discardEdits()
}

function stale(): RefError {
  return new RefError('Configuration changed', 'config_stale')
}

function configError(error: unknown): string {
  const code = error instanceof RefError ? error.code : undefined
  switch (code) {
    case 'config_stale':
    case 'config_commit_unknown':
      verifyBeforeWriting.value = true
      return t(`config.editor.subscription.${code}`)
    case 'config_unavailable':
    case 'config_conflict':
    case 'config_trust_required':
    case 'invalid_reset':
      return t(`config.editor.subscription.${code}`)
    default:
      return t('config.editor.subscription.failed')
  }
}

// All async editor actions share a single flight. Check again *between* requests
// so a reload on one backend cannot trigger a read or a save on the next one.
async function runRequest(action: (check: () => void) => Promise<void>): Promise<boolean> {
  if (disposed || busy.value || unavailable.value) return false
  const request = ++requestSerial
  const draft = draftSerial
  const source = filesInfo.value
  const hello = connection.hello
  const revision = edits.value?.revision
  const file = selectedFile.value
  const check = () => {
    if (
      disposed ||
      request !== requestSerial ||
      draft !== draftSerial ||
      unavailable.value ||
      source !== filesInfo.value ||
      hello !== connection.hello ||
      revision !== edits.value?.revision ||
      file !== selectedFile.value
    ) {
      throw stale()
    }
  }
  busy.value = true
  actionError.value = null
  try {
    await action(check)
    return !disposed && request === requestSerial
  } catch (error) {
    if (!disposed && request === requestSerial) {
      actionError.value = configError(error)
      if (profileSelectEl.value) profileSelectEl.value.value = selectedFile.value
    }
    return false
  } finally {
    if (request === requestSerial) busy.value = false
  }
}

async function fetchInitial(): Promise<void> {
  loading.value = true
  if (unavailable.value) actionError.value = t('config.editor.subscription.config_unavailable')
  await runRequest(async (check) => {
    const info = await connection.getConfigFiles(undefined, workspace.effectiveCwd)
    check()
    applyFilesInfo(info)
  })
  loading.value = false
}

function recordEdit(text: string): void {
  if (text === rawText.value) return
  draftSerial++
  redo.value = []
  rawText.value = text
  original.value = true
  confirmingReset.value = false
  confirmingDelete.value = false
  if (jsonParseError.value && documentDraft.value) jsonParseError.value = null
}

function onUpdateDoc(nextDoc: JsonObject): void {
  const parsed = documentDraft.value
  const next = parsed && updateVisual(parsed, nextDoc)
  if (next === undefined) {
    actionError.value = t('config.editor.unsafeVisual')
    return
  }
  doc.value = nextDoc
  recordEdit(next)
}

function onUpdateRawText(nextRaw: string): void {
  // Textareas expose LF even for an untouched CRLF file. Preserve the original
  // prefix/suffix around the edit instead of rewriting unrelated line endings.
  const raw = rawText.value
  if (!raw.includes('\r')) return recordEdit(nextRaw)
  const normalized = raw.replace(/\r\n?/g, '\n')
  if (normalized === nextRaw) return
  let first = 0
  let tail = 0
  while (first < normalized.length && normalized[first] === nextRaw[first]) first++
  const limit = Math.min(normalized.length, nextRaw.length) - first
  while (tail < limit && normalized.at(-1 - tail) === nextRaw.at(-1 - tail)) tail++
  const normalizedOffsets = Array.from(raw.matchAll(/\r\n/g), (match, i) => match.index - i)
  const offset = (index: number) => index + normalizedOffsets.filter((pos) => pos < index).length
  const middle = nextRaw.slice(first, nextRaw.length - tail)
  recordEdit(raw.slice(0, offset(first)) + middle + raw.slice(offset(normalized.length - tail)))
}

function flushForm(): boolean {
  if (
    subEditors.hasValidationError.value ||
    (subEditors.hasUncommittedDraft.value && !subEditors.hasCommittableDraft.value)
  ) {
    actionError.value = t('config.editor.invalidForm')
    return false
  }
  subEditors.flushPendingDrafts()
  return true
}

function switchSection(section: ConfigSectionId): void {
  if (busy.value || activeSection.value === section || !flushForm()) return
  activeSection.value = section
}

function switchEditorMode(target: EditorMode): void {
  if (busy.value || target === editorMode.value || !flushForm()) return
  if (target === 'json') {
    original.value = false
    editorMode.value = 'json'
    return
  }
  const parsed = documentDraft.value
  if (!parsed) {
    jsonParseError.value = t('config.editor.invalidJson')
    return
  }
  if (!parsed.visualSafe) {
    actionError.value = t('config.editor.unsafeVisual')
    return
  }
  doc.value = parsed.value
  jsonParseError.value = null
  subEditors.notifyExternalReset()
  editorMode.value = 'visual'
}

async function refreshPreview(): Promise<void> {
  const serial = ++highlightSerial
  tokens.value = undefined
  if (disposed || original.value || dirty.value || jsonParseError.value || editorMode.value !== 'json') {
    return
  }
  const text = indentedConfigPreview(rawText.value)
  if (!text) return
  try {
    const result = await highlight(text, 'jsonc')
    if (!result || disposed || serial !== highlightSerial || result.text !== text) return
    if (result.tokens.map((token) => token.content).join('') === text) tokens.value = result.tokens
  } catch {
    // Highlighter is optional. Never report source text in diagnostics.
  }
}

watch(
  [editorMode, filesInfo, rawText, dirty, original, jsonParseError, () => connection.hello],
  refreshPreview,
)

function editOriginal(): void {
  original.value = true
  void nextTick(() => jsonPaneEl.value?.querySelector('textarea')?.focus())
}

function requestReset(target: ResetTarget): void {
  if (!canReset.value || pendingDirtyAction.value) return
  if (target.kind === 'all') {
    confirmingReset.value = true
    return
  }
  void previewReset(target)
}

function validDraft(): boolean {
  if (!documentDraft.value || (selectedSubscription.value && documentDraft.value.duplicate)) {
    jsonParseError.value = t('config.editor.invalidJson')
    return false
  }
  jsonParseError.value = null
  return true
}

async function previewReset(target: ResetTarget): Promise<void> {
  confirmingReset.value = false
  const metadata = edits.value
  if (!canReset.value || !metadata || !flushForm() || !validDraft()) return
  const file = selectedFile.value
  await runRequest(async (check) => {
    await nextTick()
    check()
    if (subEditors.hasValidationError.value || subEditors.hasUncommittedDraft.value) {
      throw new RefError('Incomplete draft', 'invalid_reset')
    }
    const result = await connection.previewConfigReset(
      file,
      metadata.revision,
      rawText.value,
      releaseIds.value,
      target,
    )
    check()
    if (!validPreview(result, file, metadata, releaseIds.value, target)) throw stale()
    applyResetDraft(result)
  })
}

function applyResetDraft(result: ConfigResetPreview): void {
  const parsed = readConfig(result.raw_text)
  if (!parsed || parsed.duplicate) throw stale()
  const before = snapshot()
  const after: DraftState = {
    ...before,
    text: result.raw_text,
    preview: result,
    mode: parsed.visualSafe ? before.mode : 'json',
  }
  const history = [...undo.value.slice(-19), { before, after }]
  let size = 0
  for (let i = history.length - 1; i >= 0; i--) {
    const step = history[i]!
    size += step.before.text.length + step.after.text.length
    if (size > 8 * 1024 * 1024 && i < history.length - 1) {
      history.splice(0, i + 1)
      break
    }
  }
  undo.value = history
  redo.value = []
  restoreDraft(after)
}

function undoReset(forward: boolean): void {
  if (busy.value || subEditors.hasUncommittedDraft.value) return
  const from = forward ? redo : undo
  const to = forward ? undo : redo
  const step = from.value.at(-1)
  if (!step) return
  from.value = from.value.slice(0, -1)
  // A deliberate button undo after subsequent typing must also be reversible.
  if (!forward && rawText.value !== step.after.text) step.after = snapshot()
  to.value = [...to.value, step]
  restoreDraft(forward ? step.after : step.before)
}

function changeLabel(change: ConfigChange, index: number): string {
  // Never echo arbitrary dynamic keys (especially removed headers or option keys).
  const [root, field] = change.path
  const simple = /^(?:\$name|model|small_model|default_agent|permission|delay|instructions|skills|tools|proxy)$/
  if (change.path.length === 1 && root && simple.test(root)) return root
  if (change.path.length === 2 && root && field) {
    const safe = /^(?:auto|recommend|threshold|max_delay|respect_headers|respect_body_fields|parse_error_text)$/
    if ((root === 'retry' || root === 'compaction') && safe.test(field)) return `${root}.${field}`
    if (root === 'update' && ['prerelease', 'check', 'auto_download'].includes(field)) return `${root}.${field}`
    if (root === 'tui' && ['sidebar', 'details', 'thinking'].includes(field)) return `${root}.${field}`
  }
  return t('config.editor.subscription.item', { number: index + 1 })
}

function guardDirty(action: PendingDirtyAction): boolean {
  if (busy.value) return false
  confirmingReset.value = false
  if (!dirty.value) return true
  pendingDirtyAction.value = action
  confirmingDelete.value = false
  creatingProfile.value = false
  editingSubscription.value = false
  return false
}

function resetItem(change: ConfigChange): void {
  const target = itemsTarget([change])
  if (target) requestReset(target)
}

async function confirmDiscardAndProceed(): Promise<void> {
  const action = pendingDirtyAction.value
  if (!action || busy.value) return
  discardEdits()
  await nextTick()
  if (!disposed && !dirty.value) await proceed(action)
}

async function proceed(action: PendingDirtyAction): Promise<void> {
  if (action.kind === 'close') return dialogs.close()
  if (action.kind === 'select') return loadProfile(action.file)
  if (action.kind === 'activate') return activateProfile(action.file)
  if (action.kind === 'reload') return reloadCurrent()
  if (action.kind === 'delete') return requestDeleteProfile()
  if (action.kind === 'openCreate') return showCreateBar()
  if (action.kind === 'openSubscribe' || action.kind === 'editSubscription') return showSubscriptionEditor()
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
  await runRequest(async (check) => {
    const info = await connection.getConfigFiles(file, workspace.effectiveCwd)
    check()
    if (info.selected_file !== file) throw stale()
    applyFilesInfo(info)
  })
}

function requestActivateProfile(): void {
  const target = selectedEntry.value
  if (!target || target.active) return
  if (!guardDirty({ kind: 'activate', file: target.file })) return
  void activateProfile(target.file)
}

async function activateProfile(file: string): Promise<void> {
  await runRequest(async (check) => {
    const info = await connection.selectConfigFile(file, workspace.effectiveCwd)
    check()
    if (info.selected_file !== file) throw stale()
    applyFilesInfo(info)
    notices.push('info', t('config.editor.activated'))
  })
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

  if (dirty.value || !writable.value) return
  await runRequest(async (check) => {
    const trimmedLabel = (isUrlMode ? createSub.name : newProfileLabel.value).trim()
    const info = await connection.createConfigFile({
      ...(trimmedLabel !== '' ? { label: trimmedLabel } : {}),
      ...(trimmedFile !== '' ? { file: trimmedFile } : {}),
      cloneCurrent: isUrlMode ? false : cloneCurrent.value,
      ...(isUrlMode ? { subscription: buildSubscriptionInput(createSub) } : {}),
      cwd: workspace.effectiveCwd,
    })
    check()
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
  })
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
  if (!writable.value || dirty.value || (selectedSubscription.value && !edits.value)) return
  editSubError.value = null
  await runRequest(async (check) => {
    const file = selectedFile.value
    const input = buildSubscriptionInput(editSub)
    const cwd = workspace.effectiveCwd
    const info = edits.value
      ? await connection.setConfigSubscription(file, input, cwd, edits.value.revision)
      : await connection.setConfigSubscription(file, input, cwd)
    check()
    const bound = info.files.find((entry) => entry.file === file)?.subscription
    if (info.selected_file !== file || !bound || !validEdits(info.subscription_edits)) throw stale()
    applyFilesInfo(info)
    notices.push('info', t('config.editor.subscription.saved'))
  })
}

function requestUnlinkSubscription(): void {
  if (!selectedSubscription.value) return
  if (!guardDirty({ kind: 'unlinkSubscription', file: selectedFile.value })) return
  void unlinkSubscription(selectedFile.value)
}

async function unlinkSubscription(file: string): Promise<void> {
  const revision = edits.value?.revision
  if (!writable.value || !revision || file !== selectedFile.value) return
  await runRequest(async (check) => {
    const info = await connection.setConfigSubscription(file, null, workspace.effectiveCwd, revision)
    check()
    if (info.selected_file !== file || info.files.find((item) => item.file === file)?.subscription) {
      throw stale()
    }
    applyFilesInfo(info)
    notices.push('info', t('config.editor.subscription.unlinked'))
  })
}

function requestDeleteProfile(): void {
  if (!canDelete.value || !guardDirty({ kind: 'delete' })) return
  creatingProfile.value = false
  editingSubscription.value = false
  pendingDirtyAction.value = null
  confirmingDelete.value = true
}

async function confirmDeleteProfile(): Promise<void> {
  if (!writable.value || dirty.value || (selectedSubscription.value && !edits.value)) return
  const targetFile = selectedFile.value
  const wasActive = selectedEntry.value?.active ?? false
  const wasExternal = isExternal.value
  await runRequest(async (check) => {
    const cwd = workspace.effectiveCwd
    const info = edits.value
      ? await connection.deleteConfigFile(targetFile, cwd, edits.value.revision)
      : await connection.deleteConfigFile(targetFile, cwd)
    check()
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
  })
}

function requestReload(): void {
  if (!guardDirty({ kind: 'reload' })) return
  void reloadCurrent()
}

async function reloadCurrent(): Promise<void> {
  const file = selectedFile.value
  const active = selectedEntry.value?.active ?? false
  const subscribed = !!selectedSubscription.value
  await runRequest(async (check) => {
    let info: ConfigFilesInfo
    try {
      if (active) {
        await connection.reloadConfig(workspace.effectiveCwd)
        check()
        update.clearReleasesCatalog()
      }
      info =
        subscribed && !active
          ? await connection.refreshConfigSubscription(file, workspace.effectiveCwd)
          : await connection.getConfigFiles(file, workspace.effectiveCwd)
      check()
      if (info.selected_file !== file) throw stale()
    } catch (error) {
      check()
      if (dirty.value) throw error
      if (subscribed) {
        const latest = await connection.getConfigFiles(file, workspace.effectiveCwd)
        check()
        if (!dirty.value && latest.selected_file === file) applyFilesInfo(latest)
        throw error
      }
      if (!(error instanceof RefError && error.code === 'not_found')) throw error
      info = await connection.getConfigFiles(undefined, workspace.effectiveCwd)
      check()
    }
    applyFilesInfo(info)
    if (subscribed && (statusText.value || selectedSubscription.value?.last_error)) return
    if (active) notices.push('info', t('command.reload.done'))
    else if (subscribed) notices.push('info', t('config.editor.subscription.refreshed', { file }))
    else notices.push('info', t('config.editor.reloadedFile', { file }))
  })
}

async function save(continueAfter = false): Promise<void> {
  if (!canSave.value || !flushForm() || !validDraft()) return
  if (!changed.value && !missingLocal.value) return
  const action = continueAfter ? pendingDirtyAction.value : null
  pendingDirtyAction.value = null
  const file = selectedFile.value
  const active = selectedEntry.value?.active ?? false
  const revision = edits.value?.revision
  const ok = await runRequest(async (check) => {
    await nextTick()
    check()
    if (subEditors.hasValidationError.value || subEditors.hasUncommittedDraft.value) {
      throw new RefError('Incomplete draft', 'invalid_reset')
    }
    const cwd = workspace.effectiveCwd
    let info: ConfigFilesInfo
    try {
      info = revision
        ? await connection.saveConfigFile(file, rawText.value, cwd, revision, releaseIds.value)
        : await connection.saveConfigFile(file, rawText.value, cwd)
    } catch (error) {
      if (error instanceof RefError && error.code) throw error
      throw new RefError('Unconfirmed save', 'config_commit_unknown')
    }
    check()
    if (subEditors.hasUncommittedDraft.value) throw stale()
    if (info.selected_file !== file) throw stale()
    const subscribed = !!info.files.find((entry) => entry.file === file)?.subscription
    if (subscribed !== !!revision || (subscribed && !validEdits(info.subscription_edits))) throw stale()
    const unchanged = revision && info.subscription_edits?.revision === revision
    if (unchanged && (releaseIds.value.length || info.raw_text !== savedRawText.value)) throw stale()
    applyFilesInfo(info)
    const notice = unchanged ? t('config.editor.subscription.structureOnly') : saveNoticeText(file, active)
    notices.push('info', notice)
  })
  if (ok && action && !disposed && !dirty.value) await proceed(action)
}

function onWindowKeydown(event: KeyboardEvent): void {
  if (disposed || event.isComposing || !(event.ctrlKey || event.metaKey) || event.altKey) return
  const key = event.key.toLowerCase()
  if (key === 's') {
    event.preventDefault()
    void save()
    return
  }
  if (creatingProfile.value || editingSubscription.value || (key !== 'z' && key !== 'y')) return
  const forward = key === 'y' || event.shiftKey
  const step = (forward ? redo : undo).value.at(-1)
  if (!step || subEditors.hasUncommittedDraft.value) return
  const boundary = forward ? step.before : step.after
  // Let the control undo ordinary input until it reaches this exact reset unit.
  if (preview.value !== boundary.preview || rawText.value !== boundary.text) return
  event.preventDefault()
  undoReset(forward)
}

function invalidate(): void {
  disposed = true
  requestSerial++
  draftSerial++
  highlightSerial++
  filesInfo.value = undefined
  savedRawText.value = ''
  rawText.value = ''
  doc.value = {}
  preview.value = undefined
  tokens.value = undefined
  undo.value = []
  redo.value = []
  creatingProfile.value = false
  editingSubscription.value = false
  confirmingDelete.value = false
  confirmingReset.value = false
  resetSubscriptionForm(editSub)
  resetSubscriptionForm(createSub)
  pendingDirtyAction.value = null
  subEditors.notifyExternalReset()
}

const stopSwitch = connection.onBeforeSwitch(() => {
  invalidate()
  if (dialogs.current?.kind === 'config') dialogs.close()
})

watch(unavailable, (blocked) => {
  if (blocked) {
    invalidate()
    dialogs.close()
  }
})

onMounted(() => {
  dialogs.setCloseGuard(() => guardDirty({ kind: 'close' }))
  window.addEventListener('keydown', onWindowKeydown)
  void fetchInitial()
})

onBeforeUnmount(() => {
  stopSwitch()
  invalidate()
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
          :disabled="loading || busy || !canDelete || !writable || (!!selectedSubscription && !edits)"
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
        <DialogButton
          small
          kind="primary"
          :label="t('config.editor.saveContinue')"
          :disabled="!canSave"
          @click="save(true)"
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
            :disabled="busy || !writable || dirty"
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
        <div v-if="editSub.url.trim() !== selectedSubscription?.url" class="prompt-text">
          {{ t('config.editor.subscription.replace') }}
        </div>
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
              :disabled="busy || !writable || dirty"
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
          :disabled="busy || !writable || dirty"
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
            :disabled="busy || !writable || !edits"
            @click="requestOpenSubscriptionEditor"
          >
            <Icon icon="pencil-16" />
            <span>{{ t('config.editor.subscription.edit') }}</span>
          </button>
          <button
            type="button"
            class="sub-action-btn danger"
            :disabled="busy || !writable || !edits"
            @click="requestUnlinkSubscription"
          >
            <span>{{ t('config.editor.subscription.unlink') }}</span>
          </button>
        </div>
      </div>
      <div v-if="edits" class="sub-main">
        <span v-if="changes" class="sub-pill">
          {{ t('config.editor.subscription.count', { count: changes.length }) }}
        </span>
        <span v-else class="sub-error">{{ t('config.editor.subscription.limit') }}</span>
        <TextButton
          v-if="undo.length"
          :disabled="busy || subEditors.hasUncommittedDraft.value"
          :label="t('config.editor.subscription.undo')"
          @click="undoReset(false)"
        />
        <TextButton
          v-if="redo.length"
          :disabled="busy || subEditors.hasUncommittedDraft.value"
          :label="t('config.editor.subscription.redo')"
          @click="undoReset(true)"
        />
        <TextButton
          v-if="blocked"
          :disabled="!canReset"
          :label="t('config.editor.subscription.resetBlocked')"
          @click="blocked && requestReset(blocked)"
        />
        <TextButton
          :disabled="!canReset || (!changes?.length && !dirty)"
          :label="t('config.editor.subscription.resetAll')"
          @click="requestReset({ kind: 'all' })"
        />
      </div>
      <span v-if="dirty">{{ t('config.editor.subscription.draft') }}</span>
      <div v-if="statusText || (selectedSubscription.last_error && !preview)" class="sub-error" role="alert">
        <Icon icon="error-16" class="sub-icon" />
        <span>{{ statusText || t('config.editor.subscription.failed') }}</span>
      </div>
    </div>

    <div v-if="confirmingReset" class="prompt-bar warn" role="alert">
      <span class="prompt-text">{{ t('config.editor.subscription.confirmReset') }}</span>
      <div class="prompt-actions">
        <DialogButton small :label="t('dialog.cancel')" @click="confirmingReset = false" />
        <DialogButton
          small
          kind="danger"
          :label="t('config.editor.subscription.resetAll')"
          :disabled="!canReset"
          @click="previewReset({ kind: 'all' })"
        />
      </div>
    </div>

    <div v-if="changes?.length" class="pane content" role="list">
      <div v-for="(change, index) in changes" :key="index" class="sub-main" role="listitem">
        <span>{{ changeLabel(change, index) }}</span>
        <span class="sub-pill">{{ t(`config.editor.subscription.${change.kind}`) }}</span>
        <span v-if="change.blocked" class="sub-error">{{ t('config.editor.subscription.blocked') }}</span>
        <TextButton :disabled="!canReset" :label="t('config.reset')" @click="resetItem(change)" />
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
      <div v-for="(warning, index) in warnings" :key="index" class="banner warn">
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

    <div
      v-else-if="editorMode === 'visual'"
      class="visual-layout"
      :inert="busy || !editable || creatingProfile || editingSubscription"
    >
      <nav class="nav" :aria-label="t('config.editor.title')">
        <button
          v-for="item in NAV_ITEMS"
          :key="item.id"
          type="button"
          class="nav-item"
          :class="{ active: activeSection === item.id }"
          @click="switchSection(item.id)"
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
        <template v-if="tokens">
          <div class="sub-main">
            <span>{{ t('config.editor.preview') }}</span>
            <TextButton :label="t('config.editor.editOriginal')" @click="editOriginal" />
          </div>
          <pre
            class="source"
          ><span v-for="(token, index) in tokens" :key="index" class="token" :style="token.style">{{ token.content }}</span></pre>
        </template>
        <TextAreaField
          v-else
          :key="editorKey"
          monospace
          :rows="18"
          :model-value="rawText"
          :label="t('config.editor.modeJson')"
          :disabled="busy || !editable || creatingProfile || editingSubscription"
          @focusin="original = true"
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
          @click="save()"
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
