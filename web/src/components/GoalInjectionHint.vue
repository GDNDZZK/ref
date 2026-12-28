<script setup lang="ts">
// Collapsible pill (standalone) or inline card (embedded) for a session goal snapshot injected into a
// context epoch. Aligned 1:1 with GUI UserBlock.qml (goalChip / goalPanel / embeddedGoalSection).
import { computed, inject, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import type { GoalContextView } from '../model/blocks.ts'
import { formatBytes } from '../model/format.ts'
import { type InjectedFileSection, omittedMessageKey, parseGoalInjection } from '../model/injectedBlocks.ts'
import Chevron from './Chevron.vue'
import Icon from './Icon.vue'
import ImageThumbs from './ImageThumbs.vue'
import RichContent from './RichContent.vue'
import { USER_THUMBNAIL_HEIGHT } from './toolLimits.ts'

const props = withDefaults(
  defineProps<{ goalContext: GoalContextView; blockKey: string; embedded?: boolean }>(),
  { embedded: false },
)

const { t } = useI18n()
const currentSession = inject(chatSessionKey, undefined)
const hasImageLoader = computed(() => typeof currentSession?.imageUrl === 'function')
const expanded = ref(false)
const opened = ref(false)
const expandedFiles = ref(new Set<number>())
const mountedFiles = ref(new Set<number>()) // stays after collapse so the fold animates closed

const parsed = computed(() => parseGoalInjection(props.goalContext.text))

watch(
  () => props.blockKey,
  () => {
    expanded.value = false
    opened.value = false
    expandedFiles.value = new Set()
    mountedFiles.value = new Set()
  },
)

const imagesLabel = computed(() =>
  t('goal.imagesAttached', { count: props.goalContext.images.length }, props.goalContext.images.length),
)

function toggle(): void {
  expanded.value = !expanded.value
  opened.value ||= expanded.value
}

function isFoldable(file: InjectedFileSection): boolean {
  return file.path !== '' && file.body !== ''
}

function toggleFile(index: number): void {
  if (expandedFiles.value.delete(index)) return
  expandedFiles.value.add(index)
  mountedFiles.value.add(index)
}
</script>

<template>
  <div class="goal-hint" :class="{ embedded }">
    <button
      v-if="!embedded"
      type="button"
      class="goal-toggle"
      :aria-expanded="expanded"
      :aria-label="expanded ? t('goal.collapse') : t('goal.expand')"
      @click="toggle"
    >
      <Icon icon="todo-16" class="goal-icon" />
      <span class="goal-label">{{ t('goal.injected') }}</span>
      <span v-if="goalContext.images.length > 0" class="goal-meta"> · {{ imagesLabel }}</span>
      <Chevron class="chevron" :class="{ open: expanded }" />
    </button>
    <div class="goal-body" :class="{ open: embedded || expanded }">
      <div class="goal-fold">
        <div v-if="embedded || opened" class="goal-content" :class="{ embedded }">
          <div v-if="embedded" class="goal-header">
            <Icon icon="todo-16" class="goal-icon" />
            <span class="goal-header-title">{{ t('goal.label') }}</span>
            <span v-if="goalContext.images.length > 0" class="goal-meta"> · {{ imagesLabel }}</span>
          </div>
          <div v-if="parsed.text" class="goal-text">
            <RichContent :text="parsed.text" :key-prefix="`${blockKey}:goal:text`" />
          </div>
          <div
            v-for="(file, index) in parsed.files"
            :key="`${blockKey}:goal:file:${index}`"
            class="goal-file"
            :class="{ separated: Boolean(parsed.text) || index > 0, foldable: isFoldable(file) }"
          >
            <button
              v-if="isFoldable(file)"
              type="button"
              class="goal-file-header goal-file-toggle"
              :aria-expanded="expandedFiles.has(index)"
              @click="toggleFile(index)"
            >
              <Icon icon="file-text-16" class="goal-file-icon" />
              <span class="goal-file-path" :title="file.path">{{ file.path }}</span>
              <span v-if="file.omitted" class="goal-file-badge">{{
                t(omittedMessageKey(file.omitted))
              }}</span>
              <span v-if="file.omitted && file.bytes !== undefined" class="goal-file-bytes">
                {{ formatBytes(file.bytes) }}
              </span>
              <Chevron class="chevron goal-file-chevron" :class="{ open: expandedFiles.has(index) }" />
            </button>
            <div v-else-if="file.path" class="goal-file-header">
              <Icon icon="file-text-16" class="goal-file-icon" />
              <span class="goal-file-path" :title="file.path">{{ file.path }}</span>
              <span v-if="file.omitted" class="goal-file-badge">{{
                t(omittedMessageKey(file.omitted))
              }}</span>
              <span v-if="file.omitted && file.bytes !== undefined" class="goal-file-bytes">
                {{ formatBytes(file.bytes) }}
              </span>
            </div>

            <div v-if="isFoldable(file)" class="goal-file-body" :class="{ open: expandedFiles.has(index) }">
              <div class="goal-fold">
                <div v-if="mountedFiles.has(index)" class="goal-file-text">
                  <RichContent :text="file.body" :key-prefix="`${blockKey}:goal:file:${index}`" />
                </div>
              </div>
            </div>
            <RichContent
              v-else-if="file.body"
              :text="file.body"
              :key-prefix="`${blockKey}:goal:file:${index}`"
            />
          </div>
          <ImageThumbs
            v-if="goalContext.images.length > 0 && hasImageLoader"
            :images="goalContext.images"
            :active="embedded || expanded"
            :height="USER_THUMBNAIL_HEIGHT"
          />
          <div v-else-if="goalContext.images.length > 0" class="goal-images-fallback">
            <Icon icon="image-16" />
            <span>{{ imagesLabel }}</span>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.goal-hint {
  width: 100%;
  max-width: 100%;
  min-width: 0;
}

.goal-toggle {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 24px;
  padding: 0 10px;
  border-radius: 999px;
  background: var(--surface);
  border: 1px solid var(--border);
  color: var(--text-muted);
  font-size: var(--small-font-size);
  line-height: 1;
  transition:
    color var(--motion-quick) var(--motion-ease),
    background var(--motion-quick) var(--motion-ease);
}

.goal-toggle:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.goal-icon,
.goal-file-icon {
  flex: none;
}

.goal-label {
  font-weight: 500;
}

.goal-meta {
  opacity: 0.85;
}

.chevron {
  transition: rotate var(--motion-standard) var(--motion-ease);
}

.chevron.open {
  rotate: 90deg;
}

.goal-body {
  display: grid;
  grid-template-rows: 0fr;
  grid-template-columns: minmax(0, 1fr);
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.goal-body.open {
  grid-template-rows: 1fr;
}

.goal-fold {
  min-height: 0;
  min-width: 0;
  overflow: hidden;
}

.goal-hint.embedded .goal-body {
  transition: none;
}

.goal-content {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  margin-top: 4px;
  padding: 8px 10px;
  border-radius: var(--radius-small);
  background: var(--surface);
  border: 1px solid var(--border);
  color: var(--text-muted);
  font-size: 13px;
}

.goal-content.embedded {
  margin-top: 0;
  gap: 8px;
}

.goal-header {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  line-height: 1.2;
}

.goal-header-title {
  font-weight: 500;
}

.goal-text {
  min-width: 0;
}

.goal-file {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.goal-file.foldable {
  gap: 0;
}

.goal-file.separated {
  padding-top: 10px;
  border-top: 1px solid var(--border);
}

.goal-file-header {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  margin: 0 -6px;
  padding: 4px 6px;
  border-radius: var(--radius-small);
  color: var(--text);
  font: var(--code-font-size) / 1.4 var(--font-mono);
}

.goal-file-toggle {
  text-align: start;
  transition: background var(--motion-quick) var(--motion-ease);
}

.goal-file-toggle:hover {
  background: var(--surface-hover);
}

.goal-file-chevron {
  margin-inline-start: auto;
  color: var(--text-muted);
}

.goal-file-path {
  min-width: 0;
  overflow-wrap: anywhere;
}

.goal-file-badge {
  flex: none;
  padding: 1px 6px;
  border-radius: var(--radius-small);
  background: var(--warning-surface);
  border: 1px solid var(--warning-border);
  color: var(--warning-text);
  font-size: var(--small-font-size);
}

.goal-file-bytes {
  flex: none;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.goal-file-body {
  display: grid;
  grid-template-rows: 0fr;
  grid-template-columns: minmax(0, 1fr);
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.goal-file-body.open {
  grid-template-rows: 1fr;
}

.goal-file-text {
  padding-top: 4px;
  min-width: 0;
}

.goal-images-fallback {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}
</style>
