<script setup lang="ts">
// A live session in the sidebar (SessionRow.qml): state dot, title, todo progress, where it runs
// and for how long. A session that needs the user (permission, question, error) is drawn apart.
import { computed, nextTick, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useNow } from '../composables/useNow.ts'
import type { SessionInfo } from '../proto/generated'
import {
  dirName,
  needsAttention,
  rowState,
  runningTime,
  sessionLabel,
  todoProgress,
} from '../shell/sessionRow.ts'
import AlertBadge from './AlertBadge.vue'
import AnimatedIcon from './AnimatedIcon.vue'
import ContextMenu from './ContextMenu.vue'
import type { MenuItem } from './ContextMenu.vue'
import Flourish from './Flourish.vue'
import Icon from './Icon.vue'
import SessionDot from './SessionDot.vue'
import { ALERT_RING_REACH } from './sharedMetrics.ts'

const props = withDefaults(
  defineProps<{
    info: SessionInfo
    current: boolean
    tile: boolean
    rootTint?: string
    canDetach?: boolean
    reorderable?: boolean
    dragging?: boolean
    dragOffset?: number
  }>(),
  { rootTint: undefined, canDetach: false, reorderable: false, dragging: false, dragOffset: 0 },
)
const emit = defineEmits<{
  open: []
  detach: []
  close: []
  rename: [title: string]
  pin: [pinned: boolean]
  dragStart: [clientY: number]
  dragMove: [clientY: number]
  dragEnd: []
  filterSpawned: []
}>()
const BADGE_SIZE = 14
const HOLD_DELAY_MS = 280
const MOVE_CANCEL_PX = 6
const UNPIN_ANIM_MS = 340
const UNPIN_SAFETY_MS = 3000
const { t } = useI18n()
const now = useNow()

const state = computed(() => rowState(props.info))
const attention = computed(() => needsAttention(state.value))
const progress = computed(() => todoProgress(props.info.todos))
const title = computed(() => sessionLabel(props.info))
const pinned = computed(() => props.info.pinned_at != null)
const unpinPending = ref(false)
const unpinHold = ref(false)
let unpinTimer: ReturnType<typeof setTimeout> | undefined
let unpinSafetyTimer: ReturnType<typeof setTimeout> | undefined
let unpinHoldTimer: ReturnType<typeof setTimeout> | undefined

const effectivePinned = computed(() => pinned.value && !unpinPending.value)
const unpinning = computed(() => unpinPending.value || unpinHold.value)

function clearUnpinTimer(): void {
  if (unpinTimer === undefined) return
  clearTimeout(unpinTimer)
  unpinTimer = undefined
}

function clearUnpinSafetyTimer(): void {
  if (unpinSafetyTimer === undefined) return
  clearTimeout(unpinSafetyTimer)
  unpinSafetyTimer = undefined
}

function clearUnpinHoldTimer(): void {
  if (unpinHoldTimer === undefined) return
  clearTimeout(unpinHoldTimer)
  unpinHoldTimer = undefined
}

function resetUnpinState(): void {
  clearUnpinTimer()
  clearUnpinSafetyTimer()
  clearUnpinHoldTimer()
  unpinPending.value = false
  unpinHold.value = false
}

function onPinClick(): void {
  if (unpinPending.value) return
  if (pinned.value) {
    clearUnpinHoldTimer()
    unpinHold.value = false
    unpinPending.value = true
    clearUnpinTimer()
    clearUnpinSafetyTimer()
    unpinTimer = setTimeout(() => {
      unpinTimer = undefined
      if (!unpinPending.value) return
      clearUnpinSafetyTimer()
      unpinSafetyTimer = setTimeout(() => {
        unpinSafetyTimer = undefined
        unpinPending.value = false
      }, UNPIN_SAFETY_MS)
      emit('pin', false)
    }, UNPIN_ANIM_MS)
    return
  }
  emit('pin', true)
}

watch([() => props.info.id, pinned] as const, ([nextId, isPinned], [prevId, wasPinned]) => {
  if (nextId !== prevId) {
    resetUnpinState()
    return
  }
  if (isPinned) {
    resetUnpinState()
    return
  }
  if (unpinPending.value) {
    clearUnpinTimer()
    clearUnpinSafetyTimer()
    unpinPending.value = false
    return
  }
  if (wasPinned) {
    unpinHold.value = true
    clearUnpinHoldTimer()
    unpinHoldTimer = setTimeout(() => {
      unpinHoldTimer = undefined
      unpinHold.value = false
    }, UNPIN_ANIM_MS)
  }
})

// Line 2: what the session is doing, or else where it is and for how long.
const note = computed(() => {
  switch (state.value) {
    case 'compacting':
      return { text: t('sidebar.compacting'), tone: 'normal' }
    case 'retrying':
      return { text: t('sidebar.retrying'), tone: 'warning' }
    case 'permission':
      return { text: t('sidebar.needsPermission'), tone: 'warning' }
    case 'question':
      return { text: t('sidebar.needsAnswer'), tone: 'warning' }
    case 'error':
      return { text: props.info.last_error ?? '', tone: 'danger' }
    default:
      return undefined
  }
})
const locationLabel = computed(() => {
  const parts = [dirName(props.info.cwd)]
  const elapsed = runningTime(props.info, now.value)
  if (elapsed) parts.push(elapsed)
  const peerName = props.info.name.trim()
  if (peerName && peerName !== title.value.trim()) parts.push(peerName)
  return parts.filter(Boolean).join(' · ')
})

// --- The mark that appears when attention is needed springs in; a second error springs it again.
const mark = useTemplateRef<HTMLElement>('mark')
const flourish = useTemplateRef<InstanceType<typeof Flourish>>('flourish')
watch(
  () => [state.value, props.info.last_error],
  async ([next], [previous]) => {
    if (!needsAttention(next as typeof state.value)) return
    const entering = next !== previous
    await nextTick()
    if (!mark.value) return
    if (entering) flourish.value?.enter(mark.value)
    else flourish.value?.play(mark.value)
  },
)

// --- Renaming in place.
const editing = ref(false)
const draft = ref('')
const field = useTemplateRef<HTMLInputElement>('field')

async function startRename(): Promise<void> {
  cancelPendingHold()
  draft.value = props.info.title.trim() || sessionLabel(props.info)
  editing.value = true
  await nextTick()
  field.value?.select()
}

function commitRename(): void {
  if (!editing.value) return
  editing.value = false
  const next = draft.value.trim()
  const current = props.info.title.trim() || sessionLabel(props.info)
  if (next !== '' && next !== current) emit('rename', next)
}

function cancelRename(): void {
  editing.value = false
}

// --- Right click.
const menuCoords = ref({ x: 0, y: 0 })
const menuOpen = ref(false)
const menuMounted = ref(false)
const menuItems = computed<MenuItem[]>(() => [
  { label: pinned.value ? t('sidebar.unpin') : t('sidebar.pin'), run: () => emit('pin', !pinned.value) },
  { label: t('sidebar.rename'), run: () => void startRename() },
  ...(props.canDetach ? [{ label: t('sidebar.moveToBackground'), run: () => emit('detach') }] : []),
  { label: t('sidebar.filterSpawnedHistory'), run: () => emit('filterSpawned') },
  { label: t('sidebar.close'), danger: true, run: () => emit('close') },
])
function openMenu(event: MouseEvent): void {
  menuCoords.value = { x: event.clientX, y: event.clientY }
  menuMounted.value = true
  menuOpen.value = true
}

// --- Long-press + drag to reorder.
const rowEl = useTemplateRef<HTMLElement>('row')
let holdTimer: ReturnType<typeof setTimeout> | undefined
let suppressTimer: ReturnType<typeof setTimeout> | undefined
let activePointerId: number | undefined
let startX = 0
let startY = 0
let latestClientY = 0
let suppressNextClick = false

function clearHoldTimer(): void {
  if (holdTimer === undefined) return
  clearTimeout(holdTimer)
  holdTimer = undefined
}

function clearSuppressTimer(): void {
  if (suppressTimer === undefined) return
  clearTimeout(suppressTimer)
  suppressTimer = undefined
}

function scheduleSuppressReset(): void {
  clearSuppressTimer()
  suppressTimer = setTimeout(() => {
    suppressTimer = undefined
    suppressNextClick = false
  }, 0)
}

function trySetPointerCapture(pointerId: number): void {
  const element = rowEl.value
  if (!element?.setPointerCapture) return
  try {
    element.setPointerCapture(pointerId)
  } catch (error) {
    // Synthetic test events or pointers ended before the hold timer can raise NotFoundError.
    if (!(error instanceof DOMException && error.name === 'NotFoundError')) throw error
  }
}

function releaseCapture(pointerId: number): void {
  const element = rowEl.value
  if (element?.hasPointerCapture?.(pointerId)) {
    element.releasePointerCapture(pointerId)
  }
}

function cancelPendingHold(): void {
  clearHoldTimer()
  if (!props.dragging) activePointerId = undefined
}

function onPointerDown(event: PointerEvent): void {
  if (!props.reorderable || editing.value || event.button !== 0 || activePointerId !== undefined) return
  const target = event.target instanceof Element ? event.target : null
  if (target?.closest('button.close, button.pin, input.edit')) return
  clearSuppressTimer()
  suppressNextClick = false
  activePointerId = event.pointerId
  startX = event.clientX
  startY = event.clientY
  latestClientY = event.clientY
  const pointerId = event.pointerId
  holdTimer = setTimeout(() => {
    holdTimer = undefined
    if (!props.reorderable || editing.value || activePointerId !== pointerId) return
    suppressNextClick = true
    trySetPointerCapture(pointerId)
    emit('dragStart', latestClientY)
  }, HOLD_DELAY_MS)
}

function onPointerMove(event: PointerEvent): void {
  if (activePointerId === undefined || event.pointerId !== activePointerId) return
  latestClientY = event.clientY
  if (props.dragging) {
    emit('dragMove', event.clientY)
    return
  }
  if (
    holdTimer !== undefined &&
    Math.hypot(event.clientX - startX, event.clientY - startY) > MOVE_CANCEL_PX
  ) {
    cancelPendingHold()
  }
}

function finishPointer(event: PointerEvent): void {
  if (activePointerId === undefined || event.pointerId !== activePointerId) return
  const wasDragging = props.dragging
  clearHoldTimer()
  activePointerId = undefined
  releaseCapture(event.pointerId)
  if (wasDragging) {
    scheduleSuppressReset()
    emit('dragEnd')
  }
}

function onPointerLeave(event: PointerEvent): void {
  if (!props.dragging && activePointerId === event.pointerId && holdTimer !== undefined) {
    cancelPendingHold()
  }
}

function onClick(): void {
  if (suppressNextClick) {
    clearSuppressTimer()
    suppressNextClick = false
    return
  }
  if (!editing.value && !props.dragging) emit('open')
}

watch(
  () => props.dragging,
  (isDragging, wasDragging) => {
    if (wasDragging && !isDragging && activePointerId !== undefined) {
      const pointerId = activePointerId
      clearHoldTimer()
      activePointerId = undefined
      releaseCapture(pointerId)
      scheduleSuppressReset()
    }
  },
)

onBeforeUnmount(() => {
  clearHoldTimer()
  clearSuppressTimer()
  resetUnpinState()
  if (activePointerId !== undefined) {
    const pointerId = activePointerId
    activePointerId = undefined
    releaseCapture(pointerId)
  }
  if (props.dragging) emit('dragEnd')
})
</script>

<template>
  <div
    ref="row"
    class="row"
    :class="{ current, attention, [state]: true, tile, dragging }"
    :style="dragging ? { translate: `0 ${dragOffset}px` } : undefined"
    role="button"
    tabindex="0"
    @click="onClick"
    @keydown.enter.self="emit('open')"
    @contextmenu.prevent="openMenu"
    @pointerdown="onPointerDown"
    @pointermove="onPointerMove"
    @pointerup="finishPointer"
    @pointercancel="finishPointer"
    @pointerleave="onPointerLeave"
    @lostpointercapture="finishPointer"
  >
    <span v-if="tile" class="tile-bar" :style="rootTint ? { background: rootTint } : undefined" />
    <SessionDot class="state" :state="state" />
    <input
      v-if="editing"
      ref="field"
      v-model="draft"
      class="title edit"
      @click.stop
      @keydown.enter.prevent="commitRename"
      @keydown.esc.prevent.stop="cancelRename"
      @blur="commitRename"
    />
    <span v-else class="title" @dblclick.stop="startRename">{{ title }}</span>
    <span class="aside">
      <span v-if="attention || progress" class="status">
        <span v-if="attention" ref="mark" class="mark">
          <Flourish ref="flourish" :ring-reach="ALERT_RING_REACH" />
          <Icon v-if="state === 'permission'" icon="lock-16" class="lock" />
          <Icon v-else-if="state === 'question'" icon="question-16" class="lock" />
          <AlertBadge v-else :size="BADGE_SIZE" />
        </span>
        <span v-else-if="progress" class="progress" :class="{ complete: progress.complete }">
          <Icon v-if="progress.complete" icon="check-16" />
          {{ progress.done }}/{{ progress.total }}
        </span>
      </span>
      <button
        type="button"
        class="action pin"
        :class="{ pinned: effectivePinned, unpinning }"
        :title="effectivePinned ? t('sidebar.unpin') : t('sidebar.pin')"
        :aria-label="effectivePinned ? t('sidebar.unpin') : t('sidebar.pin')"
        @click.stop="onPinClick"
      >
        <AnimatedIcon name="pin" :size="14" :active="effectivePinned" />
      </button>
    </span>
    <span class="subtitle" :class="note?.tone">{{ note ? note.text : locationLabel }}</span>
    <button
      type="button"
      class="action close"
      :title="t('sidebar.close')"
      :aria-label="t('sidebar.close')"
      @click.stop="emit('close')"
    >
      <AnimatedIcon name="close" :size="14" />
    </button>
    <ContextMenu
      v-if="menuMounted"
      :open="menuOpen"
      :x="menuCoords.x"
      :y="menuCoords.y"
      :items="menuItems"
      @close="menuOpen = false"
    />
  </div>
</template>

<style scoped>
.row {
  position: relative;
  display: grid;
  grid-template-columns: 8px minmax(0, 1fr) auto;
  grid-template-rows: auto auto;
  row-gap: 3px;
  column-gap: 10px;
  align-items: center;
  align-content: center;
  height: var(--sidebar-row-height);
  padding: 0 12px;
  border-radius: var(--radius);
  box-shadow: inset 0 0 0 1px transparent;
  cursor: pointer;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    box-shadow var(--motion-quick) var(--motion-ease),
    scale var(--motion-quick) var(--motion-ease),
    translate var(--motion-quick) var(--motion-ease);
}

.row:hover {
  background: var(--surface-hover);
}

.row:active:not(.dragging) {
  scale: 0.98;
}

.row.dragging {
  z-index: 2;
  cursor: grabbing;
  user-select: none;
  touch-action: none;
  box-shadow: inset 0 0 0 1px var(--accent-text);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    box-shadow var(--motion-quick) var(--motion-ease);
}
.row.current {
  background: var(--user-bubble);
  box-shadow: inset 0 0 0 1px var(--user-bubble-border);
}

.row.attention.permission,
.row.attention.question {
  background: var(--warning-surface);
  box-shadow: inset 0 0 0 1px var(--warning-border);
}

.row.attention.error {
  background: var(--error-surface);
  box-shadow: inset 0 0 0 1px var(--error-border);
}

.tile-bar {
  position: absolute;
  left: 0;
  top: 8px;
  bottom: 8px;
  width: 2px;
  border-radius: 1px;
  background: var(--text-muted);
  transition: background-color var(--motion-standard) var(--motion-ease);
}

.state {
  grid-row: 1;
  grid-column: 1;
}

.title {
  grid-row: 1;
  grid-column: 2;
  min-width: 0;
  overflow: hidden;
  font-size: calc(var(--font-size) - 2px);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.edit {
  padding: 0;
  border: 0;
  outline: 0;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: 0 0 0 2px var(--accent-text); /* the field's focus ring */
  color: var(--text);
  font: inherit;
  font-size: calc(var(--font-size) - 2px);
}

.aside {
  grid-row: 1;
  grid-column: 3;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  height: 20px;
}

.status {
  display: flex;
  align-items: center;
}

.progress {
  display: flex;
  align-items: center;
  gap: 2px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.progress.complete {
  color: var(--success-text);
}

.mark {
  position: relative;
  display: flex;
}

.lock {
  color: var(--warning-text);
}

.action {
  position: relative;
  z-index: 1;
  display: flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  opacity: 0;
  pointer-events: none;
  transition:
    opacity var(--motion-quick) var(--motion-ease),
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease),
    width var(--motion-quick) var(--motion-ease),
    margin-left var(--motion-quick) var(--motion-ease);
}

.action:hover {
  z-index: 2;
  background: var(--surface);
  color: var(--text);
}

.pin {
  width: 0;
  overflow: hidden;
}

.status + .pin.pinned,
.status + .pin.unpinning {
  margin-left: 4px;
}

.pin.pinned,
.pin.unpinning {
  width: 20px;
  overflow: visible;
  opacity: 1;
  pointer-events: auto;
}

.pin.pinned {
  color: var(--accent-text);
}

.pin.pinned:hover {
  color: var(--accent-text);
}

.row:hover .pin,
.row:focus-within .pin {
  width: 20px;
  overflow: visible;
  opacity: 1;
  pointer-events: auto;
}

.row:hover .status + .pin,
.row:focus-within .status + .pin {
  margin-left: 4px;
}

.close {
  grid-row: 2;
  grid-column: 3;
  justify-self: end;
  align-self: center;
}

.row:hover .close,
.row:focus-within .close {
  opacity: 1;
  pointer-events: auto;
}

.subtitle {
  grid-row: 2;
  grid-column: 2 / 4;
  min-width: 0;
  overflow: hidden;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  text-overflow: ellipsis;
  white-space: nowrap;
  transition: padding-right var(--motion-quick) var(--motion-ease);
}

.row:hover .subtitle,
.row:focus-within .subtitle {
  padding-right: 24px;
}

.subtitle.warning {
  color: var(--warning-text);
}

.subtitle.danger {
  color: var(--danger-text);
}
</style>
