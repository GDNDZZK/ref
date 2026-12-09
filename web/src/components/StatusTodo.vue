<script setup lang="ts">
// The to-do list in the status line (the TUI's progress line): the item being worked on and
// done/total, or a tick and done/total once everything is done. A click opens the full list in a
// popover above the button; Esc, a click outside and a change of session close it.
import { computed, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { oneLine } from '../model/oneLine.ts'
import type { Todo } from '../proto/generated'
import { placeInPane } from '../shell/popoverPlacement.ts'
import { currentTodo, todoProgress } from '../shell/sessionRow.ts'
import Icon from './Icon.vue'
import ScrollTrack from './ScrollTrack.vue'
import TodoList from './TodoList.vue'
import TodoMarker from './TodoMarker.vue'
import { Key } from '../keys.ts'

const props = defineProps<{ sessionId: string; todos: readonly Todo[] | undefined }>()

const POPOVER_GAP = 6 // between the button and the popover
const POPOVER_WIDTH = 360
const EDGE_MARGIN = 8

const { t } = useI18n()
const button = useTemplateRef<HTMLElement>('button')
const popover = useTemplateRef<HTMLElement>('popover')
const popoverScroll = useTemplateRef<HTMLElement>('popoverScroll')
const open = ref(false)
const position = ref({ left: 0, width: POPOVER_WIDTH, bottom: 0 })

const progress = computed(() => todoProgress(props.todos))
const current = computed(() => currentTodo(props.todos))
const list = computed(() => [...(props.todos ?? [])])
const countText = computed(() => (progress.value ? `${progress.value.done}/${progress.value.total}` : ''))

// Inside the pane the button belongs to (a split tile, or the single pane), else the viewport.
function place(): void {
  const rect = button.value?.getBoundingClientRect()
  if (!rect) return
  const paneRect = button.value?.closest('[data-pane]')?.getBoundingClientRect()
  const pane = paneRect ?? { left: 0, right: window.innerWidth }
  const { left, width } = placeInPane(rect, pane, POPOVER_WIDTH, EDGE_MARGIN)
  const bottom = window.innerHeight - rect.top + POPOVER_GAP
  const currentPosition = position.value
  if (left !== currentPosition.left || width !== currentPosition.width || bottom !== currentPosition.bottom) {
    position.value = { left, width, bottom }
  }
}

// The button moves when the layout around it does (a tile gets the focus and unfolds its input
// box, the window is resized), so the popover follows it for as long as it is open.
let followFrame = 0
function follow(): void {
  place()
  followFrame = requestAnimationFrame(follow)
}

function close(): void {
  open.value = false
}

function toggle(): void {
  open.value = !open.value
  if (open.value) place()
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key !== Key.Escape) return
  event.preventDefault()
  event.stopPropagation() // not an interrupt, and not for the composer
  close()
}

function onPointerDown(event: PointerEvent): void {
  const target = event.target as Node
  if (!button.value?.contains(target) && !popover.value?.contains(target)) close()
}

// Capture phase: before the composer sees the Esc.
function listen(): void {
  follow()
  window.addEventListener('keydown', onKeydown, true)
  window.addEventListener('pointerdown', onPointerDown, true)
}

function unlisten(): void {
  cancelAnimationFrame(followFrame)
  window.removeEventListener('keydown', onKeydown, true)
  window.removeEventListener('pointerdown', onPointerDown, true)
}

watch(open, (isOpen) => (isOpen ? listen() : unlisten()))
watch(() => props.sessionId, close)
watch(progress, (value) => {
  if (!value) close()
})
onBeforeUnmount(unlisten)
</script>

<template>
  <div v-if="progress" class="todo">
    <button
      ref="button"
      type="button"
      class="summary"
      :class="{ complete: progress.complete }"
      :aria-expanded="open"
      :title="t('todo.show')"
      @click="toggle"
    >
      <template v-if="current">
        <TodoMarker :status="current.status" />
        <span class="current" :class="current.status">{{ oneLine(current.content) }}</span>
        <span class="count">· {{ countText }}</span>
      </template>
      <template v-else>
        <Icon icon="check-16" />
        <span class="count">{{ countText }}</span>
      </template>
    </button>
    <Teleport to="body">
      <Transition name="todo-pop">
        <div
          v-if="open"
          ref="popover"
          class="todo-popover"
          role="region"
          :aria-label="t('todo.title', { done: progress.done, total: progress.total })"
          :style="{
            left: `${position.left}px`,
            width: `${position.width}px`,
            bottom: `${position.bottom}px`,
          }"
        >
          <div class="head">{{ t('todo.title', { done: progress.done, total: progress.total }) }}</div>
          <div class="popover-scroll-wrap">
            <div ref="popoverScroll" class="popover-scroll">
              <TodoList :todos="list" />
            </div>
            <ScrollTrack :target="popoverScroll" />
          </div>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.todo {
  display: flex;
  flex: none;
  max-width: max(180px, 50%);
}

.summary {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  height: 24px;
  padding: 0 6px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.summary:hover {
  background: var(--surface-hover);
}

.summary:focus-visible {
  outline-offset: -2px;
}

.summary.complete {
  color: var(--success-text);
}

.current {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.current.in_progress {
  color: var(--text);
}

.count {
  flex: none;
}

.todo-popover {
  position: fixed;
  z-index: 20;
  display: flex;
  flex-direction: column;
  max-height: 50vh;
  overflow: hidden;
  border-radius: var(--radius);
  background: var(--surface);
  box-shadow:
    inset 0 0 0 1px var(--border),
    0 6px 24px rgb(0 0 0 / 0.18);
}

.head {
  flex: none;
  padding: 10px 14px 6px;
  font-weight: 600;
}

.popover-scroll-wrap {
  position: relative;
  display: flex;
  flex: 1 1 auto;
  flex-direction: column;
  min-height: 0;
}

.popover-scroll {
  flex: 1 1 auto;
  min-height: 0;
  overflow-y: auto;
}

.popover-scroll.overlay-scroll-active {
  padding-right: 16px;
}

.todo-popover :deep(.todos) {
  border-top: 0;
}

.todo-pop-enter-active {
  transition:
    opacity var(--motion-quick) var(--motion-ease),
    translate var(--motion-quick) var(--motion-ease),
    scale var(--motion-quick) var(--motion-ease);
}

.todo-pop-leave-active {
  transition:
    opacity var(--motion-quick) var(--motion-exit-ease),
    scale var(--motion-quick) var(--motion-exit-ease);
}

.todo-pop-enter-from,
.todo-pop-leave-to {
  opacity: 0;
  translate: 0 4px;
  scale: var(--motion-pop-scale);
}
</style>
