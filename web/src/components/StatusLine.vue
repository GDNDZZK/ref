<script setup lang="ts">
// The row above the input box: what the session is doing and for how long, and how full its
// context is. It is always there, so nothing jumps when a run starts.
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useNow } from '../composables/useNow.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { formatElapsed, formatTokens, secondsUntil } from '../model/format.ts'
import { collapseWhitespace } from '../model/oneLine.ts'
import { useNoticesStore } from '../stores/notices.ts'
import { useConnectionStore } from '../stores/connection.ts'
import Icon from './Icon.vue'
import StatusDot from './StatusDot.vue'
import StatusMessagePosition from './StatusMessagePosition.vue'
import StatusTodo from './StatusTodo.vue'
import { SHIMMER_PERIOD_MS } from './toolLimits.ts'

const props = defineProps<{ session: ChatSession; currentSeq?: number }>()
const emit = defineEmits<{ jumpToSeq: [seq: number] }>()
const MIN_ELAPSED_MS = 1000
const PERCENT = 100

const { t } = useI18n()
const now = useNow()

const notices = useNoticesStore()
const connection = useConnectionStore()

function retryNow(): void {
  props.session.retryNow().catch((error) => notices.pushError(error))
}
function onWheel(event: WheelEvent): void {
  const el = event.currentTarget as HTMLElement | null
  if (!el || el.scrollWidth <= el.clientWidth) return
  if (event.deltaX !== 0 || event.deltaY === 0) return
  event.preventDefault()
  el.scrollLeft += event.deltaY
}
const activity = computed(() => props.session.activity)
const retry = computed(() => props.session.retry)
const elapsed = computed(() => {
  const since = props.session.busySince
  if (since === undefined || now.value - since < MIN_ELAPSED_MS) return ''
  return formatElapsed(now.value - since)
})
const retryText = computed(() =>
  retry.value
    ? t('status.retrying', {
        seconds: secondsUntil(retry.value.at, now.value),
        attempt: retry.value.attempt,
        error: collapseWhitespace(retry.value.error),
      })
    : '',
)

const context = computed(() => props.session.context)
const usedFraction = computed(() => {
  const { used, max } = context.value ?? { used: 0, max: 0 }
  return max > 0 ? Math.min(1, used / max) : 0
})
const recommendPercent = computed(() => {
  const ctx = context.value
  if (!ctx || ctx.max <= 0 || ctx.recommend <= 0 || ctx.recommend >= ctx.max) return undefined
  return (ctx.recommend / ctx.max) * PERCENT
})
const autoPercent = computed(() => {
  const ctx = context.value
  if (!ctx || ctx.max <= 0 || ctx.auto <= 0 || ctx.auto >= ctx.max) return undefined
  return (ctx.auto / ctx.max) * PERCENT
})
const contextTone = computed(() => {
  const { used, recommend, auto } = context.value ?? { used: 0, recommend: 0, auto: 0 }
  if (auto > 0 && used >= auto) return 'danger'
  if (recommend > 0 && used >= recommend) return 'warning'
  return ''
})
const contextTitle = computed(() => {
  const { used, max, recommend, auto } = context.value ?? { used: 0, max: 0, recommend: 0, auto: 0 }
  return t('status.contextTitle', {
    used,
    max,
    recommend,
    auto,
    percent: Math.round(usedFraction.value * PERCENT),
  })
})
</script>

<template>
  <div class="statusline" :style="{ '--shimmer-period': `${SHIMMER_PERIOD_MS}ms` }" @wheel="onWheel">
    <div class="left">
      <template v-if="activity === 'thinking' || activity === 'running'">
        <StatusDot running :failed="false" />
        <span class="label shimmer">{{
          activity === 'thinking' ? t('status.working') : t('status.runningTools')
        }}</span>
      </template>
      <template v-else-if="activity === 'waiting_permission'">
        <Icon icon="lock-16" class="warning" />
        <span class="label warning">{{ t('status.waitingPermission') }}</span>
      </template>
      <template v-else-if="activity === 'waiting_question'">
        <Icon icon="question-16" class="warning" />
        <span class="label warning">{{ t('status.waitingQuestion') }}</span>
      </template>
      <template v-else-if="activity === 'compacting'">
        <StatusDot running :failed="false" />
        <span class="label shimmer accent">{{ t('status.compacting') }}</span>
      </template>
      <template v-else-if="activity === 'retrying'">
        <button
          type="button"
          class="retry-button warning"
          :disabled="connection.readonly"
          :title="connection.readonly ? undefined : t('status.retryNow')"
          :aria-label="t('status.retryNow')"
          @click="retryNow"
        >
          <Icon icon="retry-16" />
        </button>
        <span class="label warning" :title="retry?.error || undefined">{{ retryText }}</span>
      </template>
      <span v-if="elapsed && activity !== 'idle'" class="elapsed">· {{ elapsed }}</span>
    </div>
    <StatusTodo :session-id="session.id" :todos="session.info?.todos" />
    <StatusMessagePosition
      :session="session"
      :current-seq="currentSeq"
      @jump-to-seq="(seq) => emit('jumpToSeq', seq)"
    />
    <div v-if="context && context.max > 0" class="context" :class="contextTone" :title="contextTitle">
      <span>{{ formatTokens(context.used) }} / {{ formatTokens(context.max) }}</span>
      <span class="bar">
        <span class="track"><span class="fill" :style="{ width: `${usedFraction * PERCENT}%` }" /></span>
        <span
          v-if="recommendPercent !== undefined"
          class="tick recommend"
          aria-hidden="true"
          :style="{ left: `${recommendPercent}%` }"
        />
        <span
          v-if="autoPercent !== undefined"
          class="tick auto"
          aria-hidden="true"
          :style="{ left: `${autoPercent}%` }"
        />
      </span>
    </div>
  </div>
</template>

<style scoped>
.statusline {
  display: flex;
  align-items: center;
  gap: 12px;
  height: 28px;
  min-width: 0;
  max-width: 100%;
  overflow-x: auto;
  overflow-y: hidden;
  scrollbar-width: none;
  -webkit-overflow-scrolling: touch;
  overscroll-behavior-x: contain;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  user-select: none;
}

.statusline::-webkit-scrollbar {
  display: none;
}

.left {
  display: flex;
  flex: 1 0 auto;
  align-items: center;
  gap: 8px;
  white-space: nowrap;
}

.left:empty {
  margin-right: -12px;
}

.label {
  flex: none;
  white-space: nowrap;
}

.elapsed {
  flex: none;
}

.warning {
  color: var(--warning-text);
}

.retry-button {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  margin: -3px 0;
  border-radius: var(--radius-small);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    scale var(--motion-quick) var(--motion-ease);
}

.retry-button:hover:not(:disabled) {
  background: var(--surface-hover);
}

.retry-button:active:not(:disabled) {
  scale: 0.94;
}

.retry-button:disabled {
  cursor: default;
  opacity: 0.7;
}

.retry-button:focus-visible {
  outline-offset: -2px;
}

/* A highlight three characters wide sweeps over the label once per period. */
.shimmer {
  --shimmer-high: var(--text);
  background: linear-gradient(
    90deg,
    var(--text-muted) calc(50% - 1.5ch),
    var(--shimmer-high) 50%,
    var(--text-muted) calc(50% + 1.5ch)
  );
  background-size: 250% 100%;
  background-clip: text;
  color: transparent;
  animation: shimmer var(--shimmer-period) linear infinite;
}

.shimmer.accent {
  --shimmer-high: var(--accent-text);
}

@keyframes shimmer {
  from {
    background-position: 100% 0;
  }

  to {
    background-position: 0 0;
  }
}

.context {
  display: flex;
  flex: none;
  align-items: center;
  gap: 8px;
}

.context.warning {
  color: var(--warning-text);
}

.context.danger {
  color: var(--danger-text);
}

.bar {
  position: relative;
  width: 56px;
  height: 5px;
  border-radius: 2.5px;
  background: var(--border);
}

.track {
  position: absolute;
  inset: 0;
  overflow: hidden;
  border-radius: inherit;
}

.fill {
  display: block;
  height: 100%;
  background: var(--accent);
  transition: width var(--motion-standard) var(--motion-ease);
}

.tick {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 2px;
  border-radius: 1px;
  transform: translateX(-50%);
  pointer-events: none;
}

.tick.recommend {
  background: var(--warning);
}

.tick.auto {
  background: var(--danger);
}

.context.warning .fill {
  background: var(--warning);
}

.context.danger .fill {
  background: var(--danger);
}
</style>
