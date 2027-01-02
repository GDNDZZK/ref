<script setup lang="ts">
// A tool call (ToolBlock.qml): a header with the eight states, and a body laid out by tool.
// A permission request or a question is part of the card, which opens for it.
import { computed, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useChatScroll } from '../composables/chatScroll.ts'
import { useChatSession } from '../composables/chatSessionContext.ts'
import { useCountdown } from '../composables/useCountdown.ts'
import { useNow } from '../composables/useNow.ts'
import { useStuck } from '../composables/useStuck.ts'
import type { ToolBlock } from '../model/blocks.ts'
import { formatClock, formatDuration, formatElapsed } from '../model/format.ts'
import { oneLine } from '../model/oneLine.ts'
import {
  metaNumber,
  metaString,
  metaStrings,
  parseQuestionAnswers,
  parseTodos,
  peerTarget,
  SESSION_DETAIL_TOOLS,
  stringArg,
  toolDetail,
  toolIcon,
} from '../model/toolContent.ts'
import { useNoticesStore } from '../stores/notices.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import Chevron from './Chevron.vue'
import DiffView from './DiffView.vue'
import Icon from './Icon.vue'
import TodoList from './TodoList.vue'
import ToolBody from './ToolBody.vue'
import ToolPermission from './ToolPermission.vue'
import ToolQuestion from './ToolQuestion.vue'
import ToolStateMark from './ToolStateMark.vue'
import { MS_PER_SECOND } from '../time.ts'

const COLLAPSED_DIFF_ROWS = 8

const props = defineProps<{ block: ToolBlock }>()
const { t } = useI18n()
const chatScroll = useChatScroll()
const session = useChatSession()
const notices = useNoticesStore()
const connection = useConnectionStore()
const workspace = useWorkspaceStore()
const now = useNow()
const root = useTemplateRef<HTMLElement>('root')
const header = useTemplateRef<HTMLElement>('header')
const sentinel = useTemplateRef<HTMLElement>('sentinel')
const stuck = useStuck(sentinel)

const state = computed(() => props.block.state)
const delayed = computed(() => state.value === 'delayed')
const countdown = useCountdown(
  computed(() => props.block.runAt),
  delayed,
)
const delayFraction = computed(() =>
  countdown.total.value > 0 ? countdown.remaining.value / countdown.total.value : 0,
)

const runNowKey = computed(() =>
  typeof navigator !== 'undefined' && /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent || '')
    ? '⌘↵'
    : 'Ctrl+↵',
)
const isTodo = computed(() => props.block.name === 'todo')
const todos = computed(() => (isTodo.value ? parseTodos(props.block.input) : []))
const detail = computed(() => {
  const { name, input, output, meta } = props.block
  if (SESSION_DETAIL_TOOLS.has(name)) {
    const target = peerTarget(name, input, output, meta)
    const label = target.sessionId
      ? workspace.sessionLabelById(target.sessionId)
      : workspace.resolveSessionLabel(target.sessionQuery)
    if (label) {
      if (name === 'send_message') return oneLine(`→ ${label}`)
      if (name === 'create_session') return oneLine(`${label} (${stringArg(input, 'agent') ?? ''})`)
      return oneLine(label)
    }
  }
  return toolDetail(name, input)
})
const answeredSummary = computed(() =>
  props.block.name === 'question' ? parseQuestionAnswers(props.block.input, props.block.meta) : [],
)
const diff = computed(() => metaString(props.block.meta, 'diff'))
const showsDiff = computed(() => ['edit', 'write'].includes(props.block.name) && !!diff.value?.trim())
const diffPath = computed(() => metaString(props.block.meta, 'path') ?? stringArg(props.block.input, 'path'))
const diffAdded = computed(() => metaNumber(props.block.meta, 'added') ?? 0)
const diffRemoved = computed(() => metaNumber(props.block.meta, 'removed') ?? 0)
const diffWarnings = computed(() => metaStrings(props.block.meta, 'warnings'))
const awaitingPermission = computed(() => state.value === 'awaiting_permission')
const awaitingAnswer = computed(() => props.block.question !== undefined)
const hasContent = computed(() => {
  const { input, rawInput, output, images } = props.block
  const hasInput = input !== null && !(typeof input === 'object' && Object.keys(input).length === 0)
  const hasRawInput = rawInput !== ''
  const hasOutput = !!output || images.length > 0
  const hasRequest = !!props.block.permission
  return !isTodo.value && (hasInput || hasRawInput || hasOutput || hasRequest)
})

// The default comes from the session; a click flips this card against it.
const flipped = ref(false)
const expanded = computed(() => {
  const showsDetails = session.detailsExpanded !== flipped.value
  return hasContent.value && (awaitingPermission.value || showsDetails)
})
const showPermission = ref(false) // once a request was there, the section stays to fold away
const showQuestion = ref(false) // the same for the questions
const bodyBuilt = ref(false) // built on first open, so a long list stays cheap
const showDelayed = ref(false) // once delayed, the bar stays to fold away

watch(
  () => props.block.permission,
  (request) => {
    if (request) showPermission.value = true
  },
  { immediate: true },
)
watch(
  () => props.block.question,
  (request) => {
    if (request) showQuestion.value = true
  },
  { immediate: true },
)
watch(
  delayed,
  (isDelayed) => {
    if (isDelayed) showDelayed.value = true
  },
  { immediate: true },
)
watch(
  expanded,
  (isExpanded) => {
    if (isExpanded) bodyBuilt.value = true
  },
  { immediate: true },
)
const firstErrorLine = computed(() =>
  state.value === 'error' && !expanded.value
    ? props.block.output
        ?.split('\n')
        .find((line) => line.trim() !== '')
        ?.trim()
    : undefined,
)

const statusText = computed(() => {
  const { time, timeEnd } = props.block
  switch (state.value) {
    case 'streaming':
      return t('tool.writing')
    case 'awaiting_permission':
      return t('tool.needsPermission')
    case 'running':
      if (awaitingAnswer.value) return t('tool.needsAnswer')
      return t('tool.running', { elapsed: formatElapsed(now.value - time) })
    case 'delayed':
      return t('tool.runsIn', { seconds: Math.ceil(countdown.remaining.value / MS_PER_SECOND) })
    case 'done':
      return timeEnd === null ? '' : formatDuration(timeEnd - time)
    case 'error':
      return `${t('tool.error')}${timeEnd === null ? '' : ` ${formatDuration(timeEnd - time)}`}`
    case 'denied':
      return t('tool.denied')
    case 'cancelled':
      return t('tool.cancelledState')
    default:
      return ''
  }
})

function toggle(): void {
  if (!hasContent.value || awaitingPermission.value) return
  if (expanded.value && stuck.value && root.value && header.value) {
    chatScroll.holdHeader(root.value, header.value.offsetHeight)
  }
  flipped.value = !flipped.value
}

function onFolded(event: TransitionEvent): void {
  if (event.propertyName === 'grid-template-rows') chatScroll.releaseHeader()
}

function answer(allow: boolean, always: boolean): void {
  session.answerPermission(props.block.callId, allow, always).catch((error) => notices.pushError(error))
}

function answerQuestion(answers: string[][] | null): void {
  session.answerQuestion(props.block.callId, answers).catch((error) => notices.pushError(error))
}

function cancel(): void {
  session.stop().catch((error) => notices.pushError(error))
}

function runNow(): void {
  session.runDelayedTool(props.block.callId).catch((error) => notices.pushError(error))
}
</script>

<template>
  <div
    ref="root"
    class="tool"
    :class="{
      warn: awaitingPermission || awaitingAnswer || delayed,
      muted: state === 'denied' || state === 'cancelled',
      denied: state === 'denied',
    }"
  >
    <span ref="sentinel" class="sentinel" />
    <div
      ref="header"
      class="header"
      :class="{ stuck, clickable: hasContent && !awaitingPermission }"
      :role="hasContent ? 'button' : undefined"
      :tabindex="hasContent && !awaitingPermission ? 0 : undefined"
      :aria-expanded="hasContent ? expanded : undefined"
      @click="toggle"
      @keydown.enter.self.prevent="toggle"
      @keydown.space.self.prevent="toggle"
    >
      <ToolStateMark :state="state" :delay-fraction="delayFraction" />
      <Icon :icon="toolIcon(block.name)" class="type" />
      <span class="title">
        <span class="name">{{ block.name }}</span>
        <span v-if="block.purpose" class="purpose">{{ block.purpose }}</span>
        <span v-if="detail" class="detail">{{ detail }}</span>
      </span>
      <span class="status" :class="[state, { 'awaiting-answer': awaitingAnswer }]">{{ statusText }}</span>
      <span v-if="block.time > 0" class="clock">{{ formatClock(block.time) }}</span>
      <Chevron class="chevron" :class="{ open: expanded, hidden: !hasContent || awaitingPermission }" />
    </div>
    <TodoList v-if="isTodo" :todos="todos" />
    <ToolQuestion
      v-if="showQuestion || (!expanded && answeredSummary.length > 0)"
      :form="block.question && session.questionForm(block.question)"
      :sending="session.isSendingAnswer(block.callId)"
      :answered="!expanded ? answeredSummary : undefined"
      @answer="answerQuestion"
    />
    <div v-if="firstErrorLine" class="error-line">└ {{ firstErrorLine }}</div>
    <Transition name="diff-fold">
      <div v-if="!expanded && showsDiff" class="diff-slot">
        <div class="fold">
          <div class="diff-preview">
            <div class="diff-path">
              <span class="diff-file" :title="diffPath">{{ diffPath }}</span>
              <span class="diff-added">+{{ diffAdded }}</span>
              <span class="diff-removed">-{{ diffRemoved }}</span>
            </div>
            <DiffView :diff="diff!" :max-rows="COLLAPSED_DIFF_ROWS" :path="diffPath" />
            <div v-if="diffWarnings.length > 0" class="diff-warnings">
              <div v-for="(warning, index) in diffWarnings" :key="index" class="diff-warning">
                {{ warning }}
              </div>
            </div>
          </div>
        </div>
      </div>
    </Transition>
    <div
      class="body"
      :class="{ open: expanded }"
      @transitionend.self="onFolded"
      @transitioncancel.self="onFolded"
    >
      <div class="fold">
        <ToolBody v-if="bodyBuilt" :block="block" :active="expanded" />
      </div>
    </div>
    <!-- After the body, as in the GUI: the end of the conversation shows the buttons, not the input. -->
    <ToolPermission
      v-if="showPermission"
      :request="block.permission"
      :waiting="Math.max(0, session.permissions.length - 1)"
      @answer="answer"
    />
    <div v-if="showDelayed && !connection.readonly" class="delay-bar" :class="{ open: delayed }">
      <div class="fold">
        <div class="section">
          <div class="choices">
            <button type="button" class="choice success" data-delay-action="run-now" @click="runNow">
              <Icon icon="check-16" />
              <span class="label">{{ t('tool.runNow') }}</span>
              <kbd>{{ runNowKey }}</kbd>
            </button>
            <button type="button" class="choice danger" data-delay-action="cancel" @click="cancel">
              <Icon icon="close-16" />
              <span class="label">{{ t('tool.cancel') }}</span>
              <kbd>Esc</kbd>
            </button>
          </div>
        </div>
      </div>
    </div>
    <span class="outline" />
  </div>
</template>

<style scoped>
.tool {
  --card: var(--surface);
  --edge: var(--border);
  position: relative;
  container-type: inline-size;
  border-radius: var(--radius);
  background: var(--card);
  overflow: clip;
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.tool.warn {
  --edge: color-mix(in srgb, var(--warning) 60%, transparent);
}

.tool:has(.header.clickable:hover) {
  --card: var(--surface-hover);
}

/* The border sits on top, so a pinned header does not cover it. */
.outline {
  position: absolute;
  inset: 0;
  border-radius: inherit;
  box-shadow: inset 0 0 0 1px var(--edge);
  pointer-events: none;
  transition: box-shadow var(--motion-standard) var(--motion-ease);
}

.sentinel {
  position: absolute;
  top: 0;
  left: 0;
  width: 1px;
  height: 1px;
  pointer-events: none;
}

/* Pinned to the top of the view while the output scrolls past under it. */
.header {
  position: sticky;
  top: 0;
  z-index: 1;
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  height: 38px;
  padding: 0 14px;
  background: var(--card);
  box-shadow: 0 1px 0 transparent;
  text-align: left;
  cursor: default;
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.header.clickable {
  cursor: pointer;
}

.header.stuck {
  box-shadow: 0 1px 0 var(--border);
}

.type {
  flex: none;
  color: var(--text-muted);
}

.title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 13px;
}

.name {
  font: bold var(--code-font-size) var(--font-mono);
}

.purpose,
.detail {
  margin-left: 10px;
}

.detail {
  color: var(--text-muted);
  font: var(--small-font-size) var(--font-mono);
}

.muted .purpose,
.muted .name {
  color: var(--text-muted);
}

.denied .name {
  text-decoration: line-through;
}

.status {
  flex: none;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  transition: color var(--motion-standard) var(--motion-ease);
}

.status.awaiting_permission,
.status.awaiting-answer,
.status.delayed {
  color: var(--warning-text);
}

.status.running:not(.awaiting-answer) {
  color: var(--accent-text);
}

.status.error {
  color: var(--danger-text);
}

.clock {
  display: none;
  flex: none;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

@container (min-width: 560px) {
  .clock {
    display: inline;
  }
}

.chevron {
  margin-left: -2px;
  color: var(--text-muted);
  transition:
    rotate var(--motion-standard) var(--motion-ease),
    opacity var(--motion-standard) var(--motion-ease);
}

.chevron.open {
  rotate: 90deg;
}

.chevron.hidden {
  opacity: 0;
}

.error-line {
  padding: 0 14px 8px;
  overflow: hidden;
  color: var(--danger-text);
  font: var(--small-font-size) var(--font-mono);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.body {
  display: grid;
  grid-template-rows: 0fr;
  grid-template-columns: minmax(0, 1fr);
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.body.open {
  grid-template-rows: 1fr;
}

.fold {
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}

.diff-slot {
  display: grid;
  grid-template-rows: 1fr;
  grid-template-columns: minmax(0, 1fr);
  transition:
    grid-template-rows var(--motion-standard) var(--motion-ease),
    opacity var(--motion-standard) var(--motion-ease);
}

.diff-fold-enter-from,
.diff-fold-leave-to {
  grid-template-rows: 0fr;
  opacity: 0;
}

.diff-preview {
  min-width: 0;
  padding: 10px 14px;
  border-top: 1px solid var(--border);
}

.diff-path {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  margin-bottom: 6px;
  font: var(--small-font-size) / 18px var(--font-mono);
}

.diff-file {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.diff-added {
  flex: none;
  color: var(--diff-added);
}

.diff-removed {
  flex: none;
  color: var(--diff-removed);
}

.diff-warnings {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin-top: 8px;
}

.diff-warning {
  color: var(--warning-text);
  font-size: var(--small-font-size);
  line-height: 18px;
  overflow-wrap: anywhere;
}

.delay-bar {
  display: grid;
  grid-template-rows: 0fr;
  grid-template-columns: minmax(0, 1fr);
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.delay-bar.open {
  grid-template-rows: 1fr;
}

.section {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 8px;
  padding: 10px 14px;
  border-top: 1px solid var(--border);
}

.choices {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.choice {
  --tone: var(--accent);
  --tone-text: var(--accent-text);
  display: flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 10px;
  border-radius: var(--radius-small);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--tone) 50%, transparent);
  color: var(--tone-text);
  font-size: var(--small-font-size);
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.choice.success {
  --tone: var(--success);
  --tone-text: var(--success-text);
}

.choice.danger {
  --tone: var(--danger);
  --tone-text: var(--danger-text);
}

.choice:hover {
  background: color-mix(in srgb, var(--tone) 12%, transparent);
}

.choice:active {
  background: color-mix(in srgb, var(--tone) 22%, transparent);
}

kbd {
  display: grid;
  place-items: center;
  min-width: 18px;
  width: auto;
  height: 18px;
  padding: 0 5px;
  border-radius: 4px;
  box-shadow: inset 0 0 0 1px var(--tone-text);
  font: 11px var(--font-mono);
  white-space: nowrap;
}
</style>
