<script setup lang="ts">
// MCP Servers configuration section (`mcp.*`): Local (`command[]`, paste-command splitter, `cwd`,
// `environment`) and Remote (`url`, `headers`), plus `enabled` and `timeout`.
import { computed, reactive, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  getAt,
  getBooleanAt,
  getNumberAt,
  getObjectAt,
  getStringArrayAt,
  getStringAt,
  getStringMapAt,
  isPlainObject,
  setAt,
  type JsonObject,
} from '../../../config/jsonPatch.ts'
import {
  normalizeProseInput,
  normalizeTrimmedString,
  renameObjectKey,
  splitShellWords,
  uniqueObjectKey,
} from '../../../config/sectionHelpers.ts'
import {
  DraftCardBody,
  useConfigSubEditorScope,
  usePendingAddition,
  useInlineRenameDrafts,
} from '../../../config/subEditorState.ts'
import AnimatedIcon from '../../AnimatedIcon.vue'
import Chevron from '../../Chevron.vue'
import DialogButton from '../../DialogButton.vue'
import Icon from '../../Icon.vue'
import Segmented from '../../Segmented.vue'
import ToggleSwitch from '../../ToggleSwitch.vue'
import { FormRow, KeyValueEditor, NumberField, StringListEditor } from '../index.ts'

type McpKind = 'local' | 'remote'

const props = defineProps<{
  doc: JsonObject
  envStatus?: Readonly<Record<string, boolean>>
}>()

const emit = defineEmits<{ 'update:doc': [next: JsonObject] }>()
const { t } = useI18n()

// Missing = never mounted; collapsing must not dispose pending key/value or args rows.
const openServers = reactive(new Map<string, boolean>())
const pasteLines = reactive<Record<string, string>>(Object.create(null))
const commandDrafts = reactive(new Map<string, { executable: string; args: string[] }>())
const addingKind = ref<McpKind | null>(null)
const newServerName = ref('')
const initialSuggestion = ref('')
let lastEmittedDoc: JsonObject | undefined

// Only the Visual host accepts replacements synchronously, ahead of prop feedback.
const pendingDoc = shallowRef<JsonObject>()
// Event-time arbitration only, not a persistent draft or disabled state.
type CommandSource = 'direct' | 'paste'
const commandSources = new Map<string, CommandSource>()

function currentDoc(): JsonObject {
  return pendingDoc.value ?? props.doc
}

function currentMcpMap(): JsonObject {
  return getObjectAt(currentDoc(), ['mcp']) ?? {}
}

const mcpMap = computed(currentMcpMap)
const serverNames = computed(() => Object.keys(mcpMap.value))

function emitDoc(next: JsonObject): void {
  lastEmittedDoc = next
  if (subEditorScope.hasHost) pendingDoc.value = next
  emit('update:doc', next)
}

function clearPasteLines(): void {
  for (const key of Object.keys(pasteLines)) {
    delete pasteLines[key]
  }
}

function hasServer(name: string, kind?: McpKind): boolean {
  return Object.hasOwn(currentMcpMap(), name) && (!kind || kindOf(name) === kind)
}

// A removed key is still bound to the old card until Vue renders the deletion.
function reservedName(name: string): boolean {
  return hasServer(name) || Object.hasOwn(getObjectAt(props.doc, ['mcp']) ?? {}, name)
}

const renames = useInlineRenameDrafts({
  exists: reservedName,
  collisionMessage: () => t('config.editor.renameExists'),
  onCommit(oldName, target) {
    if (!hasServer(oldName)) return
    const renamed = renameObjectKey(currentMcpMap(), oldName, target)
    if (openServers.has(oldName)) {
      openServers.set(target, openServers.get(oldName)!)
      openServers.delete(oldName)
    }
    if (Object.hasOwn(pasteLines, oldName)) {
      pasteLines[target] = pasteLines[oldName]!
      delete pasteLines[oldName]
    }
    const commandDraft = commandDrafts.get(oldName)
    if (commandDraft) {
      commandDrafts.set(target, commandDraft)
      commandDrafts.delete(oldName)
    }
    const source = commandSources.get(oldName)
    if (source) {
      commandSources.set(target, source)
      commandSources.delete(oldName)
    }
    emitDoc(setAt(currentDoc(), ['mcp'], renamed))
  },
})

function hasPaste(name: string): boolean {
  return !!pasteLines[name]
}

function canEditCommand(name: string): boolean {
  return hasServer(name, 'local') && !hasPaste(name) && commandSources.get(name) !== 'paste'
}

function canStartPaste(name: string, canRename: () => boolean): boolean {
  if (!hasServer(name, 'local')) return false
  if (hasPaste(name)) return true
  if (commandSources.get(name) === 'direct') return false
  return canRename() && !commandDrafts.has(name) && !executableError(name)
}

function updatePaste(name: string, canRename: () => boolean, event: Event): void {
  const input = event.target as HTMLInputElement
  if (canStartPaste(name, canRename)) pasteLines[name] = input.value
  else input.value = pasteLines[name] ?? ''
}

const hasPendingPaste = computed(() =>
  serverNames.value.some((name) => kindOf(name) === 'local' && hasPaste(name)),
)

function flushPendingDrafts(): void {
  renames.flushAll()
  for (const name of Object.keys(currentMcpMap())) {
    if (kindOf(name) === 'local' && hasPaste(name)) applyPastedCommand(name)
  }
}

function executableError(name: string): string | undefined {
  if (kindOf(name) !== 'local') return undefined
  const parts = readCommandParts(name)
  if (parts.executable.trim() === '' && parts.args.length > 0) {
    return t('config.editor.mcp.commandRequiredWithArgs')
  }
  return undefined
}

const hasMissingExecutable = computed(() =>
  serverNames.value.some((name) => executableError(name) !== undefined),
)

const hasCommandDraft = computed(() =>
  serverNames.value.some((name) => kindOf(name) === 'local' && commandDrafts.has(name)),
)

const subEditorScope = useConfigSubEditorScope(
  () => ({
    dirty: renames.hasDirty.value || hasPendingPaste.value || hasCommandDraft.value,
    committable: renames.hasCommittable.value || hasPendingPaste.value,
    invalid: hasMissingExecutable.value || serverNames.value.some(invalidPaste),
  }),
  flushPendingDrafts,
)

watch(
  () => props.doc,
  (nextDoc) => {
    const echo = nextDoc === lastEmittedDoc
    pendingDoc.value = undefined
    lastEmittedDoc = undefined
    commandSources.clear()
    if (echo) return
    renames.reconcileKeys(serverNames.value, !subEditorScope.hasHost)
    if (!subEditorScope.hasHost) {
      cancelAdd()
      clearPasteLines()
      commandDrafts.clear()
    } else {
      const valid = new Set(serverNames.value)
      for (const key of Object.keys(pasteLines)) {
        if (!valid.has(key)) delete pasteLines[key]
      }
      for (const key of commandDrafts.keys()) {
        if (!valid.has(key)) commandDrafts.delete(key)
      }
    }
  },
)

if (subEditorScope.resetVersion) {
  watch(subEditorScope.resetVersion, () => {
    pendingDoc.value = undefined
    lastEmittedDoc = undefined
    commandSources.clear()
    renames.clearAll()
    clearPasteLines()
    commandDrafts.clear()
  })
}

const kindOptions = computed(() => [
  { value: 'local' as const, label: t('config.editor.mcp.typeLocal') },
  { value: 'remote' as const, label: t('config.editor.mcp.typeRemote') },
])

function serverObj(name: string): JsonObject {
  const raw = getAt(currentMcpMap(), [name])
  return isPlainObject(raw) ? raw : {}
}

function kindOf(name: string): McpKind {
  return kindFor(serverObj(name))
}

function kindFor(obj: JsonObject): McpKind {
  const rawType = getStringAt(obj, ['type']) ?? ''
  if (rawType === 'remote' || rawType === 'http' || rawType === 'sse' || rawType === 'streamable-http') {
    return 'remote'
  }
  if (rawType === 'local' || rawType === 'stdio') return 'local'
  if (getAt(obj, ['url']) !== undefined) return 'remote'
  return 'local'
}

function pendingAddition(): boolean {
  return addingKind.value !== null && newServerName.value !== initialSuggestion.value
}

function cancelAdd(): void {
  addingKind.value = null
  initialSuggestion.value = ''
  newServerName.value = ''
}

usePendingAddition(pendingAddition, cancelAdd)

function startAdd(kind: McpKind): void {
  if (pendingAddition()) return
  addingKind.value = kind
  newServerName.value = uniqueObjectKey(mcpMap.value, kind === 'local' ? 'local-mcp' : 'remote-mcp')
  initialSuggestion.value = newServerName.value
}

function confirmAdd(): void {
  const kind = addingKind.value
  const name = newServerName.value.trim()
  if (!kind || name === '' || reservedName(name)) return
  cancelAdd()
  openServers.set(name, true)
  const initial: JsonObject =
    kind === 'local' ? { type: 'local', command: ['npx'] } : { type: 'remote', url: 'https://' }
  emitDoc(setAt(currentDoc(), ['mcp', name], initial))
}

function toggleServer(name: string): void {
  if (!hasServer(name)) return
  openServers.set(name, !openServers.get(name))
}

function removeServer(name: string): void {
  if (!hasServer(name)) return
  openServers.delete(name)
  delete pasteLines[name]
  commandDrafts.delete(name)
  commandSources.delete(name)
  renames.remove(name)
  emitDoc(setAt(currentDoc(), ['mcp', name], undefined))
}

function patchServer(name: string, subPath: readonly string[], value: unknown): void {
  if (!hasServer(name)) return
  const nextServer = setAt(serverObj(name), subPath, value)
  emitDoc(setAt(currentDoc(), ['mcp', name], nextServer))
}

function patchServerProse(name: string, subPath: readonly string[], value: string): void {
  if (!hasServer(name, 'local')) return
  patchServer(name, subPath, normalizeProseInput(value))
}

function patchServerString(name: string, subPath: readonly string[], value: string): void {
  if (!hasServer(name, 'local')) return
  patchServer(name, subPath, normalizeTrimmedString(value))
}

function canSwitchKind(name: string, canRename: () => boolean): boolean {
  if (!canRename() || renames.read(name) !== name || hasPaste(name)) return false
  return !commandDrafts.has(name) && !executableError(name)
}

function updateUrl(name: string, canRename: () => boolean, event: Event): void {
  const input = event.target as HTMLInputElement
  const server = serverObj(name)
  if (hasServer(name, 'remote')) {
    const candidate = setAt(server, ['url'], normalizeTrimmedString(input.value))
    if (kindFor(candidate) === 'remote' || canSwitchKind(name, canRename)) {
      emitDoc(setAt(currentDoc(), ['mcp', name], candidate))
      return
    }
  }
  input.value = getStringAt(server, ['url']) ?? ''
}

function switchKind(name: string, nextKind: McpKind, canRename: () => boolean): void {
  if (!hasServer(name) || kindOf(name) === nextKind) return
  if (!canSwitchKind(name, canRename)) return
  patchServer(name, ['type'], nextKind)
}

function readCommandList(name: string): string[] {
  const obj = serverObj(name)
  const raw = getAt(obj, ['command'])
  if (typeof raw === 'string') {
    const base = raw.trim() ? splitShellWords(raw.trim()) : []
    return [...base, ...getStringArrayAt(obj, ['args'])]
  }
  const cmdArr = getStringArrayAt(obj, ['command'])
  if (cmdArr.length === 0) {
    const legacyArgs = getStringArrayAt(obj, ['args'])
    if (legacyArgs.length > 0) return legacyArgs
  }
  return cmdArr
}

function readCommandParts(name: string): { executable: string; args: string[] } {
  const draft = commandDrafts.get(name)
  if (draft) {
    return { executable: draft.executable, args: [...draft.args] }
  }
  const list = readCommandList(name)
  return {
    executable: list[0] ?? '',
    args: list.slice(1),
  }
}

function writeCommandList(name: string, items: readonly string[], source: CommandSource): void {
  if (!hasServer(name, 'local')) return
  const { executable, args } = readCommandParts(name)
  const changed =
    executable !== (items[0] ?? '') ||
    args.length !== Math.max(0, items.length - 1) ||
    args.some((arg, index) => arg !== items[index + 1])
  if (changed && subEditorScope.hasHost) commandSources.set(name, source)
  commandDrafts.delete(name)
  // Deleting the only field first would prune and reappend the server or even mcp.
  let next = setAt(currentDoc(), ['mcp', name, 'command'], [...items])
  next = setAt(next, ['mcp', name, 'args'], undefined)
  emitDoc(next)
}

function writeCommandParts(name: string, executable: string, args: readonly string[]): void {
  if (!canEditCommand(name)) return
  const cleanArgs = [...args]
  if (executable.trim() === '' && cleanArgs.length > 0) {
    commandDrafts.set(name, { executable, args: cleanArgs })
    return
  }
  const nextCommand = executable === '' && cleanArgs.length === 0 ? [] : [executable, ...cleanArgs]
  writeCommandList(name, nextCommand, 'direct')
}

function updateExecutable(name: string, event: Event): void {
  const input = event.target as HTMLInputElement
  const { executable, args } = readCommandParts(name)
  if (!canEditCommand(name)) {
    input.value = executable
    return
  }
  writeCommandParts(name, input.value.trim() === '' ? '' : input.value, args)
}

function commitExecutable(name: string, event: Event): void {
  const input = event.target as HTMLInputElement
  const { executable, args } = readCommandParts(name)
  if (!canEditCommand(name)) {
    input.value = executable
    return
  }
  writeCommandParts(name, input.value.trim(), args)
}

function executableHasSpaces(name: string): boolean {
  return /\s/.test(readCommandParts(name).executable.trim())
}

function splitExecutableIntoArgs(name: string): void {
  if (!canEditCommand(name)) return
  const { executable, args } = readCommandParts(name)
  const trimmed = executable.trim()
  if (trimmed === '') return
  const parts = splitShellWords(trimmed)
  if (parts.length === 0) return
  const nextExec = parts[0]!
  const nextArgs = [...parts.slice(1), ...args]
  writeCommandParts(name, nextExec, nextArgs)
}

function invalidPaste(name: string): boolean {
  return hasPaste(name) && !splitShellWords(pasteLines[name]!.trim())[0]?.trim()
}

function applyPastedCommand(name: string): void {
  if (!hasServer(name, 'local') || commandSources.get(name) === 'direct') return
  if (!hasPaste(name) || commandDrafts.has(name) || executableError(name)) return
  const argv = splitShellWords(pasteLines[name]!.trim())
  if (!argv[0]?.trim()) return
  pasteLines[name] = ''
  writeCommandList(name, argv, 'paste')
}

function readEnvironment(name: string): Record<string, string> {
  const obj = serverObj(name)
  if (getObjectAt(obj, ['environment'])) return getStringMapAt(obj, ['environment'])
  return getStringMapAt(obj, ['env'])
}

function allowEmptyEnvironment(name: string, canRename: () => boolean): boolean {
  if (!hasServer(name, 'local')) return false
  const server = getObjectAt(currentMcpMap(), [name])
  if (!server) return false
  // An empty map removes both spellings. Only the final result can unmount this card.
  const keys = Object.keys(server)
  const pruned = keys.length > 0 && keys.every((key) => key === 'env' || key === 'environment')
  return !pruned || canSwitchKind(name, canRename)
}

function writeEnvironment(name: string, map: Record<string, string>): void {
  if (!hasServer(name, 'local')) return
  let next = setAt(currentDoc(), ['mcp', name, 'environment'], Object.keys(map).length > 0 ? map : undefined)
  next = setAt(next, ['mcp', name, 'env'], undefined)
  emitDoc(next)
}

function writeHeaders(name: string, map: Record<string, string>): void {
  if (!hasServer(name, 'remote')) return
  patchServer(name, ['headers'], Object.keys(map).length > 0 ? map : undefined)
}
</script>

<template>
  <div class="section-body">
    <div class="top-actions">
      <DialogButton
        small
        kind="primary"
        :label="`+ ${t('config.editor.mcp.addLocal')}`"
        :disabled="pendingAddition()"
        @click="startAdd('local')"
      />
      <DialogButton
        small
        :label="`+ ${t('config.editor.mcp.addRemote')}`"
        :disabled="pendingAddition()"
        @click="startAdd('remote')"
      />
    </div>

    <div v-if="addingKind" class="add-panel">
      <FormRow :label="t('config.editor.mcp.serverNamePlaceholder')">
        <input
          v-model="newServerName"
          type="text"
          class="text-input mono"
          spellcheck="false"
          :placeholder="t('config.editor.mcp.serverNamePlaceholder')"
          @keydown.enter.prevent="!$event.isComposing && confirmAdd()"
        />
      </FormRow>
      <p v-if="pendingAddition()" role="status">{{ t('config.editor.pendingAddition') }}</p>
      <div class="add-panel-footer">
        <DialogButton small :label="t('dialog.cancel')" @click="cancelAdd" />
        <DialogButton
          small
          kind="primary"
          :label="t('config.editor.create')"
          :disabled="newServerName.trim() === '' || Object.hasOwn(mcpMap, newServerName.trim())"
          @click="confirmAdd"
        />
      </div>
    </div>

    <p v-if="serverNames.length === 0 && !addingKind" class="empty">{{ t('config.editor.mcp.empty') }}</p>

    <div v-for="name in serverNames" :key="name" class="card">
      <div class="card-head">
        <button type="button" class="expand-btn" @click="toggleServer(name)">
          <Chevron :open="!!openServers.get(name)" :size="12" />
          <span class="card-id">{{ name }}</span>
          <span class="meta-pill">{{ kindOf(name) }}</span>
        </button>
        <div class="head-right">
          <ToggleSwitch
            :model-value="getBooleanAt(serverObj(name), ['enabled']) ?? true"
            :label="t('config.editor.mcp.enabled')"
            @update:model-value="patchServer(name, ['enabled'], $event)"
          />
          <button
            type="button"
            class="icon-btn danger"
            :aria-label="t('config.editor.delete')"
            :title="t('config.editor.delete')"
            @click="removeServer(name)"
          >
            <AnimatedIcon name="trash" :size="16" />
          </button>
        </div>
      </div>

      <DraftCardBody v-if="openServers.has(name)" v-show="openServers.get(name)" v-slot="{ canRename }">
        <FormRow :label="t('config.editor.rename')" :error="renames.errorOf(name)">
          <div class="rename-row">
            <input
              :value="renames.read(name)"
              type="text"
              class="text-input mono"
              spellcheck="false"
              @input="hasServer(name) && renames.set(name, ($event.target as HTMLInputElement).value)"
              @blur="hasServer(name) && canRename() && renames.blur(name)"
              @keydown.enter.prevent="
                !$event.isComposing && hasServer(name) && canRename() && renames.commit(name)
              "
            />
            <DialogButton
              small
              :label="t('config.editor.rename')"
              :disabled="!canRename() || !renames.canCommit(name)"
              @mousedown.prevent
              @click="hasServer(name) && canRename() && renames.commit(name)"
            />
          </div>
        </FormRow>

        <FormRow :subscription-paths="[['mcp', name, 'type']]" :label="t('config.editor.mcp.type')">
          <div :inert="!canSwitchKind(name, canRename)" :aria-disabled="!canSwitchKind(name, canRename)">
            <Segmented
              :model-value="kindOf(name)"
              :options="kindOptions"
              :label="t('config.editor.mcp.type')"
              @update:model-value="switchKind(name, $event, canRename)"
            />
          </div>
          <p v-if="!canSwitchKind(name, canRename)" role="status">{{ t('config.editor.invalidForm') }}</p>
        </FormRow>

        <FormRow :subscription-paths="[['mcp', name, 'timeout']]" :label="t('config.editor.mcp.timeout')">
          <NumberField
            :model-value="getNumberAt(serverObj(name), ['timeout'])"
            :min="1"
            :step="1000"
            placeholder="30000"
            @update:model-value="patchServer(name, ['timeout'], $event)"
          />
        </FormRow>

        <template v-if="kindOf(name) === 'local'">
          <FormRow vertical :label="t('config.editor.mcp.pasteCommand')">
            <div class="paste-row">
              <input
                :disabled="!canStartPaste(name, canRename)"
                :value="pasteLines[name] ?? ''"
                type="text"
                class="text-input mono"
                spellcheck="false"
                :placeholder="t('config.editor.mcp.pasteCommandPlaceholder')"
                @input="updatePaste(name, canRename, $event)"
                @keydown.enter.prevent="!$event.isComposing && applyPastedCommand(name)"
              />
              <DialogButton
                small
                :label="t('config.editor.mcp.splitCommand')"
                :disabled="!(pasteLines[name] ?? '').trim()"
                @click="applyPastedCommand(name)"
              />
            </div>
          </FormRow>

          <FormRow
            vertical
            whole-field
            :subscription-paths="[
              ['mcp', name, 'command'],
              ['mcp', name, 'args'],
            ]"
            :label="t('config.editor.mcp.command')"
            :description="t('config.editor.mcp.commandDesc')"
            :error="executableError(name)"
          >
            <input
              :disabled="hasPaste(name)"
              :value="readCommandParts(name).executable"
              type="text"
              class="text-input mono mcp-exec-input"
              spellcheck="false"
              autocomplete="off"
              placeholder="npx"
              @input="updateExecutable(name, $event)"
              @blur="commitExecutable(name, $event)"
            />
            <div v-if="executableHasSpaces(name)" class="warn-banner" role="alert">
              <div class="warn-banner-head">
                <Icon icon="warning-16" class="warn-icon" />
                <span>{{ t('config.editor.mcp.commandSpacesWarning') }}</span>
              </div>
              <DialogButton
                small
                :label="t('config.editor.mcp.splitIntoCommandAndArgs')"
                :disabled="hasPaste(name)"
                @click="splitExecutableIntoArgs(name)"
              />
            </div>
          </FormRow>

          <FormRow
            vertical
            whole-field
            :subscription-paths="[
              ['mcp', name, 'command'],
              ['mcp', name, 'args'],
            ]"
            :label="t('config.editor.mcp.args')"
            :description="t('config.editor.mcp.argsDesc')"
          >
            <StringListEditor
              class="mcp-args-editor"
              :disabled="hasPaste(name)"
              :can-edit-now="() => canEditCommand(name)"
              monospace
              :model-value="readCommandParts(name).args"
              :placeholder="t('config.editor.mcp.argsPlaceholder')"
              @update:model-value="writeCommandParts(name, readCommandParts(name).executable, $event)"
            />
          </FormRow>

          <FormRow :subscription-paths="[['mcp', name, 'cwd']]" :label="t('config.editor.mcp.cwd')">
            <input
              :value="getStringAt(serverObj(name), ['cwd']) ?? ''"
              type="text"
              class="text-input mono"
              spellcheck="false"
              placeholder="/path/to/dir"
              @input="patchServerProse(name, ['cwd'], ($event.target as HTMLInputElement).value)"
              @blur="patchServerString(name, ['cwd'], ($event.target as HTMLInputElement).value)"
            />
          </FormRow>

          <FormRow
            vertical
            :subscription-paths="[
              ['mcp', name, 'environment'],
              ['mcp', name, 'env'],
            ]"
            :label="t('config.editor.mcp.environment')"
          >
            <KeyValueEditor
              secret-values
              :allow-empty-map="() => allowEmptyEnvironment(name, canRename)"
              :model-value="readEnvironment(name)"
              :env-status="envStatus"
              @update:model-value="writeEnvironment(name, $event)"
            />
          </FormRow>
        </template>

        <template v-else>
          <FormRow :subscription-paths="[['mcp', name, 'url']]" :label="t('config.editor.mcp.url')">
            <input
              :value="getStringAt(serverObj(name), ['url']) ?? ''"
              type="text"
              class="text-input mono"
              spellcheck="false"
              placeholder="https://mcp.example.com/mcp"
              @input="updateUrl(name, canRename, $event)"
            />
          </FormRow>

          <FormRow
            vertical
            :subscription-paths="[['mcp', name, 'headers']]"
            :label="t('config.editor.mcp.headers')"
          >
            <KeyValueEditor
              :model-value="getStringMapAt(serverObj(name), ['headers'])"
              :env-status="envStatus"
              @update:model-value="writeHeaders(name, $event)"
            />
          </FormRow>
        </template>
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
  margin: 4px 0;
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
  flex-wrap: wrap;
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

.head-right {
  display: flex;
  align-items: center;
  flex: none;
  gap: 8px;
}

.card-id {
  min-width: 0;
  overflow-wrap: anywhere;
  font-family: var(--font-mono);
  font-size: var(--font-size);
  font-weight: 600;
}

.meta-pill {
  flex: none;
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--surface);
  color: var(--text-muted);
  font-size: var(--micro-font-size);
  white-space: nowrap;
}

.card-body {
  padding: 4px 16px 16px;
  border-top: 1px solid var(--border);
}

.rename-row,
.paste-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  width: 100%;
}

.rename-row .text-input,
.paste-row .text-input {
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

.warn-banner {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 8px;
  margin-top: 8px;
  padding: 8px 10px;
  border-radius: var(--radius-small);
  background: var(--warning-surface);
  box-shadow: inset 0 0 0 1px var(--warning-border);
  color: var(--warning-text);
  font-size: var(--small-font-size);
  line-height: 1.4;
}

.warn-banner-head {
  display: flex;
  align-items: flex-start;
  gap: 8px;
}

.warn-icon {
  flex: none;
  margin-top: 2px;
}
</style>
