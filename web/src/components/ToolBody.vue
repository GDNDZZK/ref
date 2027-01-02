<script setup lang="ts">
// The expanded part of a tool card, laid out by tool: a diff for edits, the command and its exit
// status for bash, numbered lines for read and grep, paths for find, and so on. Anything else
// shows its input and output as they are.
import { computed, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useChatSession } from '../composables/chatSessionContext.ts'
import { isFinalToolState } from '../model/blocks.ts'
import type { ToolBlock } from '../model/blocks.ts'
import {
  isWebUrl,
  metaFlag,
  metaNumber,
  metaString,
  metaStringList,
  metaStrings,
  parseBashOptions,
  parseFindFilters,
  parseFound,
  parseGrepFilters,
  parseSourceListing,
  peerName,
  peerTarget,
  stringArg,
} from '../model/toolContent.ts'
import { useNoticesStore } from '../stores/notices.ts'
import { useDialogsStore } from '../stores/dialogs.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import CommandBox from './CommandBox.vue'
import DiffView from './DiffView.vue'
import FoundList from './FoundList.vue'
import Icon from './Icon.vue'
import ImageThumbs from './ImageThumbs.vue'
import QueryBox from './QueryBox.vue'
import type { QueryFilterItem } from './QueryBox.vue'
import RichContent from './RichContent.vue'
import SourceLines from './SourceLines.vue'
import ToolChip from './ToolChip.vue'
import ToolOutput from './ToolOutput.vue'
import ToolSection from './ToolSection.vue'
import ToolText from './ToolText.vue'

const props = withDefaults(defineProps<{ block: ToolBlock; active?: boolean }>(), {
  active: true,
})

const JSON_INDENT = 2
const HTTP_BAD_REQUEST = 400
const PEER_ICONS = {
  send_message: 'chat-send-16',
  create_session: 'chat-plus-16',
  resume_session: 'chat-plus-16',
  read_session: 'chat-16',
  list_sessions: 'chat-list-16',
  message_status: 'chat-send-16',
  close_session: 'chat-x-16',
} as const

const { t } = useI18n()

const workspace = useWorkspaceStore()
const notices = useNoticesStore()
const dialogs = useDialogsStore()
const session = useChatSession()
const name = computed(() => props.block.name)
const meta = computed(() => props.block.meta)
const output = computed(() => props.block.output ?? '')
const diff = computed(() => metaString(meta.value, 'diff'))
const showsDiff = computed(() => ['edit', 'write'].includes(name.value) && !!diff.value?.trim())
const command = computed(() => stringArg(props.block.input, 'command'))
const bashOptions = computed(() =>
  name.value === 'bash'
    ? parseBashOptions(props.block.input, !isFinalToolState(props.block.state))
    : undefined,
)
const grepFilters = computed(() => (name.value === 'grep' ? parseGrepFilters(props.block.input) : undefined))
const grepQueryItems = computed<QueryFilterItem[]>(() => {
  const f = grepFilters.value
  if (!f) return []
  const items: QueryFilterItem[] = []
  if (f.path) items.push({ key: t('tool.grep.path'), value: f.path })
  if (f.glob) items.push({ key: t('tool.grep.glob'), value: f.glob })
  if (f.literal) items.push({ flag: true, label: t('tool.grep.literal') })
  if (f.ignoreCase) items.push({ flag: true, label: t('tool.grep.ignoreCase') })
  if (f.context > 0) items.push({ key: t('tool.grep.context'), value: String(f.context) })
  if (f.limit !== undefined) items.push({ key: t('tool.grep.limit'), value: String(f.limit) })
  return items
})
const findFilters = computed(() => (name.value === 'find' ? parseFindFilters(props.block.input) : undefined))
function findTypeLabel(type: string): string {
  if (type === 'file') return t('tool.find.typeFile')
  if (type === 'dir') return t('tool.find.typeDir')
  if (type === 'any') return t('tool.find.typeAny')
  return type
}
const findQueryItems = computed<QueryFilterItem[]>(() => {
  const f = findFilters.value
  if (!f) return []
  const items: QueryFilterItem[] = []
  if (f.path) items.push({ key: t('tool.find.path'), value: f.path })
  if (f.type) items.push({ key: t('tool.find.type'), value: findTypeLabel(f.type) })
  if (f.limit !== undefined) items.push({ key: t('tool.find.limit'), value: String(f.limit) })
  return items
})
const listing = computed(() =>
  ['read', 'grep'].includes(name.value) ? parseSourceListing(output.value) : undefined,
)
const found = computed(() =>
  name.value === 'find' && props.block.state !== 'error' && output.value
    ? parseFound(output.value)
    : undefined,
)
const peerIcon = computed(() => PEER_ICONS[name.value as keyof typeof PEER_ICONS])
const peer = computed(() => peerName(name.value, props.block.input))
const message = computed(
  () => stringArg(props.block.input, 'message') ?? stringArg(props.block.input, 'prompt'),
)
const isGoalTool = computed(() => name.value === 'create_session' || name.value === 'resume_session')
const goalText = computed(() => {
  if (!isGoalTool.value) return ''
  return stringArg(props.block.input, 'goal_text')?.trim() ?? ''
})
const inputGoalFiles = computed(() => {
  if (!isGoalTool.value) return []
  return metaStrings(props.block.input, 'goal_files')
    .map((item) => item.trim())
    .filter((item) => item !== '')
})
const boundGoalFiles = computed(() =>
  isGoalTool.value ? metaStringList(meta.value, 'goal_files') : undefined,
)
const goalFiles = computed(() => boundGoalFiles.value ?? inputGoalFiles.value)
const goalFilesPreviewable = computed(() => boundGoalFiles.value !== undefined)
const hasGoal = computed(() => goalText.value !== '' || goalFiles.value.length > 0)
const url = computed(() => metaString(meta.value, 'url') ?? stringArg(props.block.input, 'url'))

// Which layout applies: the first tool-specific one whose data is there, else the generic one.
const layout = computed(() => {
  if (showsDiff.value) return 'diff'
  if (name.value === 'bash' && command.value !== undefined) return 'bash'
  if (name.value === 'grep' && (grepFilters.value || listing.value)) return 'grep'
  if (listing.value) return name.value
  if (name.value === 'find' && (findFilters.value || found.value)) return 'find'
  if (name.value === 'webfetch' && url.value) return 'webfetch'
  if (peerIcon.value && name.value !== 'list_sessions') return 'peer'
  return 'generic'
})

const inputIsJson = computed(() => {
  const { input } = props.block
  return !(input === null || (typeof input === 'object' && Object.keys(input).length === 0))
})
const inputText = computed(() =>
  inputIsJson.value ? JSON.stringify(props.block.input, null, JSON_INDENT) : props.block.rawInput,
)
const exitCode = computed(() => metaNumber(meta.value, 'exit_code'))
const bytes = computed(() => metaNumber(meta.value, 'bytes'))
const status = computed(() => metaNumber(meta.value, 'status'))
const truncated = computed(() => metaFlag(meta.value, 'truncated'))
const warnings = computed(() => metaStrings(meta.value, 'warnings'))
const countOf = (key: string) => metaNumber(meta.value, key) ?? 0
const target = computed(() =>
  layout.value === 'peer'
    ? peerTarget(name.value, props.block.input, props.block.output, props.block.meta)
    : undefined,
)
const resolvedPeerId = computed(() => {
  const info = target.value
  if (!info) return undefined
  if (info.sessionId) return workspace.hasSession(info.sessionId) ? info.sessionId : undefined
  return workspace.resolveSessionId(info.sessionQuery)
})
const peerLabel = computed(() => {
  const byId = workspace.sessionLabelById(resolvedPeerId.value)
  if (byId) return byId
  if (!target.value?.sessionId) {
    const byQuery = workspace.resolveSessionLabel(target.value?.sessionQuery)
    if (byQuery) return byQuery
  }
  return peer.value ?? target.value?.sessionQuery ?? target.value?.sessionId
})
const rawPeerTarget = computed(() => target.value?.sessionId || target.value?.sessionQuery)
watch(
  [rawPeerTarget, () => workspace.historyLoaded, () => workspace.resolvedSessions],
  ([peerTarget]) => {
    const trimmed = peerTarget?.trim()
    if (!trimmed) return
    const info = target.value
    if (info?.sessionId) {
      if (!workspace.hasSession(trimmed)) workspace.ensureSessionResolved(trimmed)
      return
    }
    if (!workspace.resolveSessionId(trimmed)) workspace.ensureSessionResolved(trimmed)
  },
  { immediate: true },
)
function openPeer(): void {
  const id = resolvedPeerId.value
  const info = target.value
  if (!id || !info) return
  let run: Promise<void>
  if (info.messageId) {
    run = workspace.openSession(id, { messageId: info.messageId })
  } else if (info.fallbackFirstMessage) {
    run = workspace.openSession(id, { seq: 0 })
  } else {
    run = workspace.openSession(id)
  }
  run.catch((error) => notices.pushError(error))
}
function openGoalFile(path: string): void {
  dialogs.open({
    kind: 'goalFile',
    sessionId: session.id,
    messageId: props.block.messageId,
    callId: props.block.callId,
    path,
  })
}
function open(target: string): void {
  if (!isWebUrl(target)) return
  window.open(target, '_blank', 'noopener,noreferrer')
}
</script>

<template>
  <div class="body">
    <template v-if="layout === 'diff'">
      <ToolSection>
        <div class="path">
          <span class="file" :title="metaString(meta, 'path')">{{ metaString(meta, 'path') }}</span>
          <span class="added">+{{ countOf('added') }}</span>
          <span class="removed">-{{ countOf('removed') }}</span>
        </div>
        <DiffView :diff="diff!" :path="metaString(meta, 'path')" :active="active" />
        <div v-if="warnings.length > 0" class="warnings">
          <div v-for="(warning, index) in warnings" :key="index" class="warning">{{ warning }}</div>
        </div>
      </ToolSection>
      <ToolOutput v-if="block.state === 'error' && output.trim().length > 0" :block="block" />
    </template>

    <template v-else-if="layout === 'bash'">
      <ToolSection>
        <CommandBox :command="command!" />
        <div
          v-if="bashOptions && (bashOptions.timeout !== undefined || bashOptions.cwd)"
          class="meta-chips bash-meta"
        >
          <ToolChip v-if="bashOptions.timeout !== undefined" class="bash-timeout">
            {{
              bashOptions.timeout === 0
                ? t('tool.bash.noTimeout')
                : t('tool.bash.timeout', { seconds: bashOptions.timeout })
            }}
          </ToolChip>
          <ToolChip v-if="bashOptions.cwd" class="bash-cwd">
            <span class="chip-key">{{ t('tool.bash.cwd') }}</span>
            <span class="chip-val">{{ bashOptions.cwd }}</span>
          </ToolChip>
        </div>
      </ToolSection>
      <ToolOutput :block="block">
        <template #chips>
          <ToolChip v-if="exitCode !== undefined" :danger="exitCode !== 0">exit {{ exitCode }}</ToolChip>
          <ToolChip v-if="metaFlag(meta, 'timed_out')" danger>{{ t('tool.timedOut') }}</ToolChip>
          <ToolChip v-if="metaFlag(meta, 'cancelled')">{{ t('tool.cancelled') }}</ToolChip>
          <ToolChip v-if="truncated">{{ t('tool.truncated') }}</ToolChip>
        </template>
      </ToolOutput>
    </template>

    <template v-else-if="layout === 'read'">
      <ToolSection v-for="file in listing!.files" :key="file.path">
        <SourceLines :file="file" :grep="false" />
      </ToolSection>
      <div v-for="note in listing!.notes" :key="note" class="note">{{ note }}</div>
    </template>

    <template v-else-if="layout === 'grep'">
      <ToolSection v-if="grepFilters">
        <QueryBox
          class="grep-filters"
          icon="search-16"
          :pattern="grepFilters.pattern"
          :items="grepQueryItems"
        />
      </ToolSection>
      <template v-if="listing">
        <ToolSection v-for="file in listing.files" :key="file.path">
          <SourceLines :file="file" :grep="true" />
        </ToolSection>
        <div v-for="note in listing.notes" :key="note" class="note">{{ note }}</div>
        <ToolSection>
          <div class="meta-chips">
            <ToolChip>
              {{ t('tool.matches', { matches: countOf('matches'), files: countOf('files') }) }}
            </ToolChip>
            <ToolChip v-if="truncated">{{ t('tool.truncated') }}</ToolChip>
          </div>
        </ToolSection>
      </template>
      <ToolOutput v-else :block="block">
        <template v-if="metaNumber(meta, 'matches') !== undefined" #chips>
          <ToolChip>
            {{ t('tool.matches', { matches: countOf('matches'), files: countOf('files') }) }}
          </ToolChip>
        </template>
      </ToolOutput>
    </template>

    <template v-else-if="layout === 'find'">
      <ToolSection v-if="findFilters">
        <QueryBox
          class="find-filters"
          icon="folder-search-16"
          :pattern="findFilters.pattern"
          :items="findQueryItems"
        />
      </ToolSection>
      <template v-if="found && (found.paths.length > 0 || found.notes.length > 0)">
        <ToolSection>
          <FoundList v-if="found.paths.length > 0" :paths="found.paths" />
          <div v-for="note in found.notes" :key="note" class="note">{{ note }}</div>
        </ToolSection>
        <ToolSection>
          <div class="meta-chips">
            <ToolChip>{{ t('tool.results', { count: countOf('count') }) }}</ToolChip>
            <ToolChip v-if="truncated">{{ t('tool.truncated') }}</ToolChip>
          </div>
        </ToolSection>
      </template>
      <ToolOutput v-else :block="block">
        <template v-if="metaNumber(meta, 'count') !== undefined" #chips>
          <ToolChip>{{ t('tool.results', { count: countOf('count') }) }}</ToolChip>
          <ToolChip v-if="truncated">{{ t('tool.truncated') }}</ToolChip>
        </template>
      </ToolOutput>
    </template>

    <template v-else-if="layout === 'webfetch'">
      <ToolSection>
        <div class="path">
          <span class="url">{{ url }}</span>
          <button type="button" class="open" :aria-label="t('tool.openUrl')" @click="open(url!)">
            <Icon icon="external-link-16" />
          </button>
          <ToolChip v-if="status !== undefined" :danger="status >= HTTP_BAD_REQUEST">{{ status }}</ToolChip>
          <ToolChip v-if="bytes !== undefined">{{ bytes }} B</ToolChip>
        </div>
      </ToolSection>
      <ToolOutput :block="block" />
    </template>

    <template v-else-if="layout === 'peer'">
      <ToolSection>
        <div class="peer">
          <Icon :icon="peerIcon!" class="info" />
          <button
            v-if="resolvedPeerId"
            type="button"
            class="peer-link info strong"
            :title="t('tool.openSession')"
            @click="openPeer"
          >
            {{ peerLabel }}
          </button>
          <span v-else class="info strong">{{ peerLabel }}</span>
        </div>
        <div v-if="hasGoal" class="peer-goal">
          <div class="peer-goal-header">
            <Icon icon="todo-16" class="peer-goal-icon" />
            <span>{{ t('goal.label') }}</span>
          </div>
          <div v-if="goalText" class="peer-goal-text">
            <RichContent
              :text="goalText"
              :key-prefix="`${block.key}:goal`"
              :message-id="block.messageId"
              :stale="block.stale"
            />
          </div>
          <div v-if="goalFiles.length > 0" class="peer-goal-files">
            <template v-for="(file, index) in goalFiles" :key="`${index}:${file}`">
              <button
                v-if="goalFilesPreviewable"
                type="button"
                class="peer-goal-file previewable"
                :title="file"
                :aria-label="t('goal.file.open', { path: file })"
                @click="openGoalFile(file)"
              >
                <Icon icon="file-text-16" class="peer-goal-file-icon" />
                <span class="peer-goal-file-path">{{ file }}</span>
              </button>
              <div v-else class="peer-goal-file" :title="file">
                <Icon icon="file-text-16" class="peer-goal-file-icon" />
                <span class="peer-goal-file-path">{{ file }}</span>
              </div>
            </template>
          </div>
        </div>
        <blockquote v-if="message" class="quote">
          <RichContent
            :text="message"
            :key-prefix="`${block.key}:peer`"
            :message-id="block.messageId"
            :stale="block.stale"
          />
        </blockquote>
      </ToolSection>
      <ToolOutput :block="block" />
    </template>

    <template v-else>
      <ToolSection v-if="inputText" :label="t('tool.input')">
        <ToolText :text="inputText" tone="info" :language="inputIsJson ? 'json' : undefined" />
      </ToolSection>
      <ToolOutput :block="block" />
    </template>

    <ToolSection v-if="block.images.length > 0"><ImageThumbs :images="block.images" /></ToolSection>
  </div>
</template>

<style scoped>
.body {
  min-width: 0;
  padding: 10px 14px;
  border-top: 1px solid var(--border);
}

.path {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  margin-bottom: 6px;
  font: var(--small-font-size) / 18px var(--font-mono);
}

.file {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.url {
  min-width: 0;
  overflow-wrap: anywhere;
  color: var(--info-text);
}

.open {
  display: grid;
  place-items: center;
  color: var(--text-muted);
}

.added {
  flex: none;
  color: var(--diff-added);
}

.removed {
  flex: none;
  color: var(--diff-removed);
}

.warnings {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin-top: 8px;
}

.warning {
  color: var(--warning-text);
  font-size: var(--small-font-size);
  line-height: 18px;
  overflow-wrap: anywhere;
}
.note {
  margin-top: 6px;
  color: var(--text-muted);
  font: var(--small-font-size) / 18px var(--font-mono);
}

.peer {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
}

.info {
  color: var(--info-text);
}

.strong {
  font-weight: bold;
}

.peer-link {
  min-width: 0;
  padding: 0;
  border: 0;
  background: none;
  text-align: left;
  cursor: pointer;
  overflow-wrap: anywhere;
}

.peer-link:hover {
  text-decoration: underline;
  text-underline-offset: 2px;
}

.peer-goal {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  margin-top: 8px;
  padding: 8px 10px;
  border-radius: var(--radius-small);
  background: var(--surface);
  border: 1px solid var(--border);
}

.peer-goal-header {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  font-weight: 500;
}

.peer-goal-icon,
.peer-goal-file-icon {
  flex: none;
  color: var(--text-muted);
}

.peer-goal-text {
  color: var(--text);
  font-size: 13px;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.peer-goal-files {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  min-width: 0;
}

.peer-goal-file {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 100%;
  min-width: 0;
  padding: 2px 8px;
  border-radius: 999px;
  border: 1px solid var(--border);
  background: var(--code-background);
  color: var(--text-muted);
  font: var(--small-font-size) / 1.3 var(--font-mono);
}

.peer-goal-file.previewable {
  cursor: pointer;
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.peer-goal-file.previewable:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.peer-goal-file.previewable:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}

.peer-goal-file-path {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.quote {
  margin: 8px 0 0;
  padding-left: 10px;
  border-left: 3px solid var(--info);
  font-size: 13px;
  overflow-wrap: anywhere;
}

.meta-chips {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.bash-meta {
  margin-top: 8px;
}

.chip-key {
  color: var(--text-muted);
}

.chip-val {
  color: var(--text);
}
</style>
