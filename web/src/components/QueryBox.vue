<script setup lang="ts">
// Single-row horizontal query criteria bar for grep and find: icon, pattern (with copy), and filters.
import { useI18n } from 'vue-i18n'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import type { IconKey } from '../icons/generated/icons.ts'
import { motion } from '../theme/generated/motion.ts'
import Icon from './Icon.vue'

export type QueryFilterItem = { flag?: false; key: string; value: string } | { flag: true; label: string }

const props = defineProps<{
  icon: IconKey
  pattern?: string
  items: QueryFilterItem[]
}>()

const { t } = useI18n()
const { copied, copy } = useCopyFeedback(
  () => navigator.clipboard.writeText(props.pattern ?? ''),
  motion.slow,
)

function onWheel(event: WheelEvent): void {
  const el = event.currentTarget as HTMLElement | null
  if (!el || el.scrollWidth <= el.clientWidth) return
  if (event.deltaX !== 0 || event.deltaY === 0) return
  const maxScroll = el.scrollWidth - el.clientWidth
  const next = Math.max(0, Math.min(maxScroll, el.scrollLeft + event.deltaY))
  if (next === el.scrollLeft) return
  event.preventDefault()
  el.scrollLeft = next
}
</script>

<template>
  <div class="query-box">
    <div class="query-scroll" :class="{ 'has-copy': Boolean(pattern) }" @wheel="onWheel">
      <Icon :icon="icon" class="query-icon" />
      <code v-if="pattern" class="query-pattern">{{ pattern }}</code>
      <template v-for="(item, index) in items" :key="index">
        <span v-if="pattern || index > 0" class="meta-sep" aria-hidden="true">·</span>
        <span v-if="item.flag" class="meta-flag">{{ item.label }}</span>
        <span v-else class="meta-pair">
          <span class="meta-key">{{ item.key }}</span>
          <span class="meta-val">{{ item.value }}</span>
        </span>
      </template>
    </div>
    <button
      v-if="pattern"
      type="button"
      class="copy"
      :aria-label="t('code.copy')"
      :title="t('code.copy')"
      @click="copy"
    >
      <Icon :icon="copied ? 'check-16' : 'copy-16'" />
    </button>
  </div>
</template>

<style scoped>
.query-box {
  position: relative;
  border-radius: var(--radius-small);
  background: var(--code-background);
  border: 1px solid color-mix(in srgb, var(--border) 75%, transparent);
}

.query-scroll {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 30px;
  padding: 0 10px;
  min-width: 0;
  max-width: 100%;
  overflow-x: auto;
  overflow-y: hidden;
  white-space: nowrap;
  scrollbar-width: none;
  -webkit-overflow-scrolling: touch;
  overscroll-behavior-x: contain;
}

.query-scroll::-webkit-scrollbar {
  display: none;
}

.query-scroll.has-copy {
  padding-right: 32px;
}

.query-icon {
  flex: none;
  color: var(--text-muted);
}

.query-pattern {
  flex: none;
  font: 500 var(--small-font-size) / 18px var(--font-mono);
  color: var(--info-text);
  white-space: nowrap;
}

.meta-sep {
  flex: none;
  color: var(--text-muted);
  opacity: 0.6;
  user-select: none;
}

.meta-pair {
  flex: none;
  display: inline-flex;
  align-items: baseline;
  gap: 4px;
  white-space: nowrap;
  font: var(--small-font-size) / 18px var(--font-mono);
}

.meta-key {
  color: var(--text-muted);
}

.meta-val {
  color: var(--text);
}

.meta-flag {
  flex: none;
  border-radius: 4px;
  padding: 1px 6px;
  background: color-mix(in srgb, var(--info) 12%, transparent);
  color: var(--info-text);
  font: 11px / 16px var(--font-mono);
  white-space: nowrap;
}

.copy {
  position: absolute;
  top: 3px;
  right: 3px;
  display: grid;
  place-items: center;
  width: 24px;
  height: 24px;
  border-radius: var(--radius-small);
  background: var(--surface);
  color: var(--text-muted);
  opacity: 0;
  transition:
    opacity var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.query-box:hover .copy,
.copy:focus-visible {
  opacity: 1;
}

.copy:hover {
  color: var(--text);
}
</style>
