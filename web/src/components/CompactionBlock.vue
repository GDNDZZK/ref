<script setup lang="ts">
// The message that summarizes the earlier conversation: a divider with a pill in the middle.
// A click unfolds the summary.
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { CompactionBlock } from '../model/blocks.ts'
import { formatClock } from '../model/format.ts'
import Chevron from './Chevron.vue'
import CopyArea from './CopyArea.vue'
import GoalInjectionHint from './GoalInjectionHint.vue'
import Icon from './Icon.vue'
import RichContent from './RichContent.vue'

const props = defineProps<{ block: CompactionBlock }>()

const { t } = useI18n()
const expanded = ref(false)
const opened = ref(false) // the summary is rendered on first unfold
const goalSummaryTooltip = computed(() => {
  const goal = props.block.goalContext
  if (!goal) return ''
  if (goal.images.length === 0) return t('goal.injected')
  const images = t('goal.imagesAttached', { count: goal.images.length }, goal.images.length)
  return `${t('goal.injected')} · ${images}`
})
function toggle(): void {
  expanded.value = !expanded.value
  opened.value ||= expanded.value
}
</script>

<template>
  <div class="compaction">
    <div class="line">
      <span class="rule" />
      <button type="button" class="pill" :aria-expanded="expanded" @click="toggle">
        <Icon icon="history-16" />
        <span class="title">{{ t('compaction.title') }}</span>
        <span class="time">{{ formatClock(block.time) }}</span>
        <span
          v-if="block.goalContext"
          class="goal-indicator"
          :title="goalSummaryTooltip"
          :aria-label="goalSummaryTooltip"
          role="img"
        >
          <Icon icon="todo-16" />
        </span>
        <Chevron class="chevron" :class="{ open: expanded }" />
      </button>
      <span class="rule" />
    </div>
    <div class="summary" :class="{ open: expanded }">
      <div class="fold">
        <GoalInjectionHint
          v-if="opened && block.goalContext"
          :goal-context="block.goalContext"
          :block-key="block.key"
          embedded
          class="goal-embedded"
        />
        <CopyArea :text="block.text">
          <div class="text">
            <RichContent
              v-if="opened"
              :text="block.displayText"
              :key-prefix="block.key"
              :message-id="block.messageId"
              :stale="block.stale"
            />
          </div>
        </CopyArea>
      </div>
    </div>
  </div>
</template>

<style scoped>
.line {
  display: flex;
  align-items: center;
  gap: 12px;
}

.rule {
  flex: 1;
  height: 1px;
  background: var(--border);
}

.pill {
  display: flex;
  align-items: center;
  gap: 8px;
  color: var(--accent-text);
}

.title {
  font-size: 13px;
  font-weight: bold;
}

.time {
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.goal-indicator {
  display: inline-flex;
  align-items: center;
  flex: none;
  color: var(--text-muted);
  opacity: 0.85;
}

.chevron {
  color: var(--text-muted);
  transition: rotate var(--motion-standard) var(--motion-ease);
}

.chevron.open {
  rotate: 90deg;
}

.summary {
  display: grid;
  grid-template-rows: 0fr;
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.summary.open {
  grid-template-rows: 1fr;
}

.fold {
  min-height: 0;
  overflow: hidden;
}

.text {
  margin-top: 10px;
  padding-left: 12px;
  border-left: 2px solid var(--accent);
  color: var(--text-muted);
  font-size: 13px;
}

.goal-embedded {
  margin-top: 10px;
}
</style>
