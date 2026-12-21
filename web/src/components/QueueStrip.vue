<script setup lang="ts">
// The prompts waiting for the session's next safe point, above the input box. Your own can be
// taken back; messages from other sessions and reminders only show who sent them.
import { computed, useTemplateRef } from 'vue'
import type { ComponentPublicInstance } from 'vue'
import { useI18n } from 'vue-i18n'
import { collapseWhitespace } from '../model/oneLine.ts'
import type { Message } from '../proto/generated'
import { components } from '../theme/generated/components.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import Icon from './Icon.vue'
import ScrollTrack from './ScrollTrack.vue'

const QUEUE_MAX_ROWS = components.queueStrip.queueMaxRows

const props = withDefaults(
  defineProps<{ messages: readonly Message[]; removing: ReadonlySet<string>; compactBottom?: boolean }>(),
  { compactBottom: false },
)
defineEmits<{ remove: [messageId: string] }>()

const { t } = useI18n()
const connection = useConnectionStore()
const workspace = useWorkspaceStore()
const rowsRef = useTemplateRef<ComponentPublicInstance>('rowsRef')
const rowsTarget = computed(() => {
  const el = rowsRef.value?.$el
  return el instanceof HTMLElement ? el : undefined
})

interface Row {
  id: string
  text: string
  imageCount: number
  sender: string | undefined // who it is from, when not you
  removable: boolean
}

function senderOf(message: Message): string | undefined {
  const source = message.source
  switch (source.kind) {
    case 'human':
    case 'shell':
    case 'compaction':
    case 'instructions':
      return undefined
    case 'peer':
    case 'spawn':
      return t('message.from', {
        name: workspace.sessionLabelById(source.from_id) ?? (source.from_name || source.from_id),
      })
    case 'reminder':
      return t('composer.queue.reminder')
  }
}

const rows = computed<Row[]>(() =>
  props.messages.map((message) => {
    const text = message.parts.flatMap((part) => (part.type === 'text' ? [part.text] : [])).join('\n\n')
    return {
      id: message.id,
      text: collapseWhitespace(text),
      imageCount: message.parts.filter((part) => part.type === 'image').length,
      sender: senderOf(message),
      removable: message.source.kind === 'human',
    }
  }),
)
</script>

<template>
  <div class="queue" :class="{ shown: rows.length > 0, 'compact-bottom': compactBottom }">
    <div class="queue-inner">
      <div class="rows-wrap">
        <TransitionGroup
          ref="rowsRef"
          tag="ul"
          name="row"
          class="rows"
          :style="{ '--max-rows': QUEUE_MAX_ROWS }"
        >
          <li v-for="row in rows" :key="row.id" class="row" :class="{ removing: removing.has(row.id) }">
            <div class="row-clip">
              <div class="row-content">
                <Icon icon="clock-16" class="muted" />
                <span class="text">{{ row.text }}</span>
                <span v-if="row.imageCount > 0" class="muted images">
                  <Icon icon="image-16" />{{ row.imageCount }}
                </span>
                <span v-if="row.sender" class="muted sender">{{ row.sender }}</span>
                <button
                  v-if="row.removable && !connection.readonly"
                  type="button"
                  class="recall"
                  :disabled="removing.has(row.id)"
                  @click="$emit('remove', row.id)"
                >
                  <Icon icon="recall-16" />{{ t('composer.queue.remove') }}
                </button>
              </div>
            </div>
          </li>
        </TransitionGroup>
        <ScrollTrack :target="rowsTarget" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.queue {
  --queue-gap: var(--composer-queue-gap);
  --row-height: var(--queue-strip-queue-row-height);
  position: relative;
  z-index: 1;
  display: grid;
  grid-template-rows: 0fr;
  opacity: 0;
  transition:
    grid-template-rows var(--motion-standard) var(--motion-ease),
    opacity var(--motion-quick) var(--motion-ease);
}

.queue.shown {
  grid-template-rows: 1fr;
  opacity: 1;
}

.queue-inner {
  min-height: 0;
  overflow: hidden;
}

.rows-wrap {
  position: relative;
  margin: 0 0 var(--queue-gap);
  transition: margin-bottom var(--motion-standard) var(--motion-ease);
}

.queue.compact-bottom .rows-wrap {
  margin-bottom: 0;
}

.rows {
  box-sizing: content-box;
  max-height: calc(var(--max-rows) * (var(--row-height) + 1px));
  overflow-y: auto;
  margin: 0;
  padding: 0;
  list-style: none;
  border-radius: var(--radius);
  background: var(--surface);
  box-shadow: inset 0 0 0 1px var(--border);
}

.rows.overlay-scroll-active .row-content {
  padding-right: 32px;
}

.row {
  display: grid;
  grid-template-rows: 1fr;
  border-top: 1px solid var(--border);
  transition:
    grid-template-rows var(--motion-standard) var(--motion-ease),
    opacity var(--motion-standard) var(--motion-ease);
}

.row:first-child {
  border-top: 0;
}

.row-clip {
  min-height: 0;
  overflow: hidden;
}

.row-content {
  display: flex;
  align-items: center;
  gap: 8px;
  height: var(--row-height);
  padding: 0 12px;
  font-size: var(--small-font-size);
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.row.removing .row-content {
  opacity: var(--queue-strip-removing-opacity);
}

.row-enter-from,
.row-leave-to {
  grid-template-rows: 0fr;
  opacity: 0;
}

.muted {
  color: var(--text-muted);
}

.text {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.images,
.sender {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
}

.recall {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  transition: color var(--motion-quick) var(--motion-ease);
}

.recall:hover:not(:disabled) {
  color: var(--text);
}
</style>
