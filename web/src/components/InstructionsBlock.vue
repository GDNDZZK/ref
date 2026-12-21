<script setup lang="ts">
// Collapsible pill for directory-scoped instruction files (e.g. AGENTS.md) loaded dynamically after `read`.
// Collapsed by default; expanding lazily parses `<instructions path="...">` sections and renders Markdown.
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { InstructionsBlock } from '../model/blocks.ts'
import { formatBytes } from '../model/format.ts'
import {
  omittedMessageKey,
  parseInstructionsInjection,
  summarizeInstructionPaths,
} from '../model/injectedBlocks.ts'
import Chevron from './Chevron.vue'
import Icon from './Icon.vue'
import RichContent from './RichContent.vue'

const props = defineProps<{ block: InstructionsBlock }>()

const { t } = useI18n()
const expanded = ref(false)
const opened = ref(false)

const parsed = computed(() => parseInstructionsInjection(props.block.text))
const displayPaths = computed(() => {
  if (props.block.paths.length > 0) return props.block.paths
  return parsed.value.entries.map((entry) => entry.path).filter((path) => path !== '')
})
const pathSummary = computed(() => summarizeInstructionPaths(displayPaths.value))
const fullPathsTitle = computed(() => displayPaths.value.join('\n'))

watch(
  () => props.block.key,
  () => {
    expanded.value = false
    opened.value = false
  },
)

function toggle(): void {
  expanded.value = !expanded.value
  opened.value ||= expanded.value
}
</script>

<template>
  <div class="instructions">
    <button
      type="button"
      class="instructions-toggle"
      :aria-expanded="expanded"
      :aria-label="expanded ? t('instructions.collapse') : t('instructions.expand')"
      :title="fullPathsTitle || undefined"
      @click="toggle"
    >
      <Icon icon="file-text-16" class="instructions-icon" />
      <span class="instructions-label">{{ t('instructions.loaded') }}</span>
      <span v-if="pathSummary" class="instructions-paths">· {{ pathSummary }}</span>
      <Chevron class="chevron" :class="{ open: expanded }" />
    </button>
    <div class="instructions-body" :class="{ open: expanded }">
      <div class="instructions-fold">
        <div v-if="opened" class="instructions-content">
          <div
            v-for="(entry, index) in parsed.entries"
            :key="`${block.key}:${index}`"
            class="instruction-entry"
            :class="{ separated: index > 0 }"
          >
            <div v-if="entry.path" class="instruction-header">
              <Icon icon="file-text-16" class="instruction-entry-icon" />
              <span class="instruction-path" :title="entry.path">{{ entry.path }}</span>
              <span v-if="entry.omitted" class="instruction-badge">{{
                t(omittedMessageKey(entry.omitted))
              }}</span>
              <span v-if="entry.omitted && entry.bytes !== undefined" class="instruction-bytes">
                {{ formatBytes(entry.bytes) }}
              </span>
            </div>
            <RichContent
              v-if="entry.body"
              :text="entry.body"
              :key-prefix="`${block.key}:${index}`"
              :message-id="block.messageId"
              :stale="block.stale"
            />
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.instructions {
  width: 100%;
  max-width: 100%;
  min-width: 0;
}

.instructions-toggle {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  min-height: 24px;
  padding: 3px 10px;
  border-radius: 999px;
  background: var(--surface);
  border: 1px solid var(--border);
  color: var(--text-muted);
  font-size: var(--small-font-size);
  line-height: 1.2;
  transition:
    color var(--motion-quick) var(--motion-ease),
    background var(--motion-quick) var(--motion-ease);
}

.instructions-toggle:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.instructions-icon,
.instruction-entry-icon {
  flex: none;
}

.instructions-label {
  flex: none;
  font-weight: 500;
}

.instructions-paths {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  opacity: 0.85;
}

.chevron {
  transition: rotate var(--motion-standard) var(--motion-ease);
}

.chevron.open {
  rotate: 90deg;
}

.instructions-body {
  display: grid;
  grid-template-rows: 0fr;
  grid-template-columns: minmax(0, 1fr);
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.instructions-body.open {
  grid-template-rows: 1fr;
}

.instructions-fold {
  min-height: 0;
  min-width: 0;
  overflow: hidden;
}

.instructions-content {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  margin-top: 6px;
  padding: 10px 12px;
  border-radius: var(--radius-small);
  background: var(--surface);
  border: 1px solid var(--border);
  color: var(--text-muted);
  font-size: 13px;
}

.instruction-entry {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.instruction-entry.separated {
  padding-top: 10px;
  border-top: 1px solid var(--border);
}

.instruction-header {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  color: var(--text);
  font: var(--code-font-size) / 1.4 var(--font-mono);
}

.instruction-path {
  min-width: 0;
  overflow-wrap: anywhere;
}

.instruction-badge {
  flex: none;
  padding: 1px 6px;
  border-radius: var(--radius-small);
  background: var(--warning-surface);
  border: 1px solid var(--warning-border);
  color: var(--warning-text);
  font-size: var(--small-font-size);
}

.instruction-bytes {
  flex: none;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}
</style>
