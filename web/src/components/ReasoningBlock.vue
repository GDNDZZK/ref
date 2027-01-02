<script setup lang="ts">
// The model's reasoning: open while it streams, folded away once it ends (ReasoningBlock.qml).
import { computed, onBeforeUnmount, ref, shallowRef, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useChatScroll } from '../composables/chatScroll.ts'
import { useChatSession } from '../composables/chatSessionContext.ts'
import { useStuck } from '../composables/useStuck.ts'
import { useTheme } from '../composables/useTheme.ts'
import { useIncrementalMarkdown } from '../markdown/useIncrementalMarkdown.ts'
import type { MarkdownSegment } from '../markdown/useIncrementalMarkdown.ts'
import type { ReasoningBlock } from '../model/blocks.ts'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'
import { PULSE_DIMMED, usePulse } from '../motion/usePulse.ts'
import { motion } from '../theme/generated/motion.ts'
import Chevron from './Chevron.vue'

const props = defineProps<{ block: ReasoningBlock }>()

const { t } = useI18n()
const { isDark } = useTheme()
const chatScroll = useChatScroll()
const session = useChatSession()
const root = useTemplateRef<HTMLElement>('root')
const header = useTemplateRef<HTMLElement>('header')
const title = useTemplateRef<HTMLElement>('title')
const body = useTemplateRef<HTMLElement>('body')
const sentinel = useTemplateRef<HTMLElement>('sentinel')
const stuck = useStuck(sentinel)

// Open while it streams, or when the session shows all reasoning; a click flips this block against that.
const flipped = ref(false)
const expanded = computed(() => (props.block.streaming || session.thinkingExpanded) !== flipped.value)
const streaming = computed(() => props.block.streaming)
const closingSegments = shallowRef<readonly MarkdownSegment[] | undefined>()
let holdingHeader = false

const liveSegments = useIncrementalMarkdown(() =>
  expanded.value
    ? { text: props.block.text, streaming: props.block.streaming, isDark: isDark.value }
    : { text: '', streaming: false, isDark: false },
)
usePulse(title, streaming, { dimmed: PULSE_DIMMED, period: motion.calmPulse })

function canAnimateFold(): boolean {
  if (prefersReducedMotion()) return false
  const el = body.value
  if (!el || typeof getComputedStyle !== 'function') return false
  const durations = getComputedStyle(el).transitionDuration
  if (!durations) return false
  return durations.split(',').some((part) => Number.parseFloat(part) > 0)
}

function releaseHeader(): void {
  if (!holdingHeader) return
  holdingHeader = false
  chatScroll.releaseHeader()
}

watch(
  expanded,
  (isExpanded, wasExpanded) => {
    if (isExpanded) {
      closingSegments.value = undefined
      releaseHeader()
      return
    }
    if (wasExpanded && canAnimateFold() && liveSegments.value.length > 0) {
      closingSegments.value = liveSegments.value
      return
    }
    closingSegments.value = undefined
    releaseHeader()
  },
  { flush: 'sync' },
)

onBeforeUnmount(() => {
  closingSegments.value = undefined
  releaseHeader()
})

const renderedSegments = computed(() => {
  if (expanded.value) return liveSegments.value
  return closingSegments.value ?? []
})
const showThoughts = computed(() => expanded.value || closingSegments.value !== undefined)

function toggle(): void {
  if (expanded.value && stuck.value && root.value && header.value && canAnimateFold()) {
    chatScroll.holdHeader(root.value, header.value.offsetHeight)
    holdingHeader = true
  }
  flipped.value = !flipped.value
}

function onFolded(event: TransitionEvent): void {
  if (event.propertyName !== 'grid-template-rows') return
  if (!expanded.value) closingSegments.value = undefined
  releaseHeader()
}
</script>

<template>
  <div ref="root" class="reasoning">
    <span ref="sentinel" class="sentinel" />
    <button
      ref="header"
      type="button"
      class="header"
      :class="{ stuck }"
      :aria-expanded="expanded"
      @click="toggle"
    >
      <Chevron class="chevron" :class="{ open: expanded }" />
      <span ref="title" class="title">{{ block.streaming ? t('chat.thinking') : t('chat.thought') }}</span>
    </button>
    <div
      ref="body"
      class="body"
      :class="{ open: expanded }"
      @transitionend.self="onFolded"
      @transitioncancel.self="onFolded"
    >
      <div class="fold">
        <div v-if="showThoughts" class="thoughts">
          <span class="rule" />
          <div class="prose">
            <!-- eslint-disable-next-line vue/no-v-html -->
            <div v-for="seg in renderedSegments" :key="seg.key" class="prose-segment" v-html="seg.html" />
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.reasoning {
  position: relative;
}

.sentinel {
  position: absolute;
  top: 0;
  left: 0;
  width: 1px;
  height: 1px;
  pointer-events: none;
}

/* Pinned to the top of the view while the thoughts scroll past under it. */
.header {
  position: sticky;
  top: 0;
  z-index: 1;
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  line-height: 1.3;
  padding: 0;
  background: var(--background);
  box-shadow: 0 1px 0 transparent;
  color: var(--text-muted);
  font-size: calc(var(--small-font-size) + 1px);
  text-align: left;
}

.header.stuck {
  padding-bottom: 4px;
  box-shadow: 0 1px 0 var(--border);
}

.chevron {
  transition: rotate var(--motion-standard) var(--motion-ease);
}

.chevron.open {
  rotate: 90deg;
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

.thoughts {
  position: relative;
  padding: 4px 0 0 18px;
  color: var(--text-muted);
  font-size: calc(var(--font-size) - 1px);
}

.rule {
  position: absolute;
  top: 4px;
  bottom: 0;
  left: 5px;
  width: 2px;
  border-radius: 1px;
  background: var(--border);
}
</style>
