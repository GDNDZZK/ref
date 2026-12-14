<script setup lang="ts">
// Live streaming progress of a context compaction call: open while active,
// replaced by the folded CompactionBlock once finished.
import { computed, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useNow } from '../composables/useNow.ts'
import { useTheme } from '../composables/useTheme.ts'
import { useIncrementalMarkdown } from '../markdown/useIncrementalMarkdown.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { secondsUntil } from '../model/format.ts'
import { collapseWhitespace } from '../model/oneLine.ts'
import { PULSE_DIMMED, usePulse } from '../motion/usePulse.ts'
import { motion } from '../theme/generated/motion.ts'
import { useNoticesStore } from '../stores/notices.ts'
import Chevron from './Chevron.vue'
import Icon from './Icon.vue'
import StatusDot from './StatusDot.vue'
import StreamCaret from './StreamCaret.vue'
import type { CaretAnchor } from './StreamCaret.vue'
import TextButton from './TextButton.vue'

const props = defineProps<{ session: ChatSession }>()

const { t, te } = useI18n()
const { isDark } = useTheme()
const now = useNow()
const notices = useNoticesStore()

function tr(key: string, fallback: string, named?: Record<string, unknown>): string {
  if (!te(key)) {
    if (!named) return fallback
    return fallback.replace(/\{(\w+)\}/g, (_, name: string) => String(named[name] ?? ''))
  }
  return named ? t(key, named) : t(key)
}

const userCollapsed = ref(false)
const stream = computed(() => props.session.compactionStream)
const active = computed(() => Boolean(stream.value?.active))
const expanded = computed(() => active.value && !userCollapsed.value)
const retrying = computed(() => props.session.activity === 'retrying')
const retry = computed(() => props.session.retry)
const retryText = computed(() =>
  retry.value
    ? t('status.retrying', {
        seconds: secondsUntil(retry.value.at, now.value),
        attempt: retry.value.attempt,
        error: collapseWhitespace(retry.value.error),
      })
    : '',
)

const titleEl = useTemplateRef<HTMLElement>('titleEl')
const reasoningHost = useTemplateRef<HTMLElement>('reasoningHost')
const summaryHost = useTemplateRef<HTMLElement>('summaryHost')
const pulsingTitle = computed(() => active.value && !retrying.value)

usePulse(titleEl, pulsingTitle, { dimmed: PULSE_DIMMED, period: motion.calmPulse })

watch(active, (isActive) => {
  if (isActive) userCollapsed.value = false
})

const reasoningParts = useIncrementalMarkdown(() => ({
  text: stream.value.reasoning,
  streaming: stream.value.active,
  isDark: isDark.value,
}))
const summaryParts = useIncrementalMarkdown(() => ({
  text: stream.value.text,
  streaming: stream.value.active,
  isDark: isDark.value,
}))
function textEnd(host: HTMLElement | null): CaretAnchor | undefined {
  if (!host) return undefined
  const walker = document.createTreeWalker(host, NodeFilter.SHOW_TEXT)
  let last: Text | undefined
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (node.textContent?.trim()) last = node as Text
  }
  if (!last) return undefined
  const range = document.createRange()
  range.setStart(last, last.length - 1)
  range.setEnd(last, last.length)
  const rect = range.getBoundingClientRect()
  const origin = host.getBoundingClientRect()
  return { x: rect.right - origin.left, y: rect.top - origin.top, height: rect.height }
}

function retryNow(): void {
  props.session.retryNow().catch((error) => notices.pushError(error))
}
</script>

<template>
  <div v-if="active" class="compaction-stream-wrap">
    <div class="compaction-stream" :class="{ retrying }">
      <button type="button" class="header" :aria-expanded="expanded" @click="userCollapsed = !userCollapsed">
        <span class="header-left">
          <Chevron class="chevron" :class="{ open: expanded }" />
          <Icon v-if="retrying" icon="retry-16" class="retry-icon" />
          <StatusDot v-else running :failed="false" />
          <span ref="titleEl" class="title" :class="{ warning: retrying }">
            {{
              retrying
                ? tr('compaction.retryingTitle', 'Compaction retrying…')
                : tr('compaction.streamingTitle', 'Compacting context…')
            }}
          </span>
        </span>
        <span v-if="stream.model" class="model">{{ stream.model }}</span>
      </button>

      <div class="body" :class="{ open: expanded }">
        <div class="fold">
          <div class="content-wrap">
            <span class="rule" :class="{ warning: retrying }" />
            <div class="content">
              <div v-if="retrying && retryText" class="retry-banner">
                <span class="retry-text" :title="retry?.error || undefined">{{ retryText }}</span>
                <TextButton :label="t('status.retryNow')" @click="retryNow" />
              </div>
              <p v-else-if="stream.note" class="note">{{ stream.note }}</p>

              <div v-if="stream.reasoning" ref="reasoningHost" class="stream-prose reasoning">
                <div class="prose">
                  <!-- eslint-disable-next-line vue/no-v-html -->
                  <div v-for="seg in reasoningParts" :key="seg.key" class="prose-segment" v-html="seg.html" />
                </div>
                <StreamCaret v-if="!retrying && !stream.text" :anchor="() => textEnd(reasoningHost)" />
              </div>

              <div v-if="stream.text" ref="summaryHost" class="stream-prose summary">
                <div class="prose">
                  <!-- eslint-disable-next-line vue/no-v-html -->
                  <div v-for="seg in summaryParts" :key="seg.key" class="prose-segment" v-html="seg.html" />
                </div>
                <StreamCaret v-if="!retrying" :anchor="() => textEnd(summaryHost)" />
              </div>

              <p v-if="!retrying && !stream.note && !stream.reasoning && !stream.text" class="waiting">
                {{ tr('compaction.waitingSummary', 'Waiting for summary…') }}
              </p>
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.compaction-stream-wrap {
  width: 100%;
  max-width: var(--content-width);
  margin: var(--block-spacing) auto 0;
}

.compaction-stream {
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: var(--radius);
  background: var(--surface);
}

.compaction-stream.retrying {
  border-color: var(--warning-border);
}

.header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  min-height: 24px;
  text-align: left;
}

.header-left {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.chevron {
  color: var(--text-muted);
  transition: rotate var(--motion-standard) var(--motion-ease);
}

.chevron.open {
  rotate: 90deg;
}

.retry-icon {
  flex: none;
  color: var(--warning-text);
}

.title {
  color: var(--accent-text);
  font-size: calc(var(--small-font-size) + 1px);
  font-weight: 500;
}

.title.warning {
  color: var(--warning-text);
  font-weight: 600;
}

.model {
  flex: 0 1 auto;
  max-width: 40%;
  overflow: hidden;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.body {
  display: grid;
  grid-template-rows: 0fr;
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.body.open {
  grid-template-rows: 1fr;
}

.fold {
  min-height: 0;
  overflow: hidden;
}

.content-wrap {
  position: relative;
  margin-top: 8px;
  padding-left: 16px;
}

.rule {
  position: absolute;
  top: 0;
  bottom: 0;
  left: 4px;
  width: 2px;
  border-radius: 1px;
  background: var(--accent);
}

.rule.warning {
  background: var(--warning);
}

.content {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.retry-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  border: 1px solid var(--warning-border);
  border-radius: var(--radius-small);
  background: var(--warning-surface);
}

.retry-text {
  min-width: 0;
  color: var(--warning-text);
  font-size: var(--small-font-size);
}

.note,
.waiting {
  margin: 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.stream-prose {
  position: relative;
  font-size: calc(var(--font-size) - 1px);
}

.stream-prose.reasoning {
  color: var(--text-muted);
}

.stream-prose.summary {
  color: var(--text);
}
</style>
