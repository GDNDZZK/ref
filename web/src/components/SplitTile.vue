<script setup lang="ts">
// One session in the split view (SplitView.qml's tile): a header with its state and a zoom button,
// and the session itself below. Zoomed, the header folds away and the frame fills the area.
import { computed, nextTick, provide, ref, useTemplateRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { paneVisibleKey } from '../composables/chatSessionContext.ts'
import { useNow } from '../composables/useNow.ts'
import type { ChatSession } from '../model/chatSession.ts'
import type { SessionInfo } from '../proto/generated'
import {
  creatorLabel,
  needsAttention,
  rootTaskOf,
  rowState,
  runningTime,
  sessionLabel,
  todoProgress,
} from '../shell/sessionRow.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import { assignRootColors } from '../theme/agentColor.ts'
import AlertBadge from './AlertBadge.vue'
import AnimatedIcon from './AnimatedIcon.vue'
import ContextMenu from './ContextMenu.vue'
import type { MenuItem } from './ContextMenu.vue'
import Icon from './Icon.vue'
import SessionDot from './SessionDot.vue'
import SessionPane from './SessionPane.vue'
const BADGE_SIZE = 14
const MIN_SCROLLBAR_PX = 1
const INTERACTIVE_TARGETS = [
  'button',
  'a',
  'summary',
  'input',
  'textarea',
  'select',
  'label',
  '[contenteditable]:not([contenteditable="false"])',
  '[role="button"]',
  '[role="link"]',
  '[role="slider"]',
  '[role="scrollbar"]',
  '[role="checkbox"]',
  '[role="radio"]',
  '[role="tab"]',
  '[role="option"]',
  '[role="switch"]',
  '[role="menuitem"]',
  '[role="combobox"]',
  '.scroll-track',
  '.scrubber-track',
  '.session-header',
].join(', ')
const UNFOCUS_EXEMPT_TARGETS = `${INTERACTIVE_TARGETS}, .composer-area`

const props = defineProps<{
  session: ChatSession
  focused: boolean
  zoomed: boolean
  hidden: boolean
  clearance: { left: number; right: number } // header room for the floating window buttons
}>()
const emit = defineEmits<{ focus: []; unfocus: []; zoom: [] }>()

const { t } = useI18n()
const connection = useConnectionStore()
const workspace = useWorkspaceStore()
provide(
  paneVisibleKey,
  computed(() => !props.hidden && workspace.mode === 'split'),
)
const now = useNow()
const tile = useTemplateRef<HTMLElement>('tile')
const pane = useTemplateRef<InstanceType<typeof SessionPane>>('pane')

let pressIgnored = false

function isAxisScrollbarHit(
  hasOverflow: boolean,
  overflowStyle: string,
  cursorPos: number,
  barStart: number,
  barEnd: number,
): boolean {
  if (!hasOverflow || overflowStyle === 'hidden' || overflowStyle === 'clip') return false
  return barEnd - barStart >= MIN_SCROLLBAR_PX && cursorPos >= barStart && cursorPos < barEnd
}

// Assumes LTR layout where the vertical scrollbar sits on the right edge.
function isNativeScrollbarHit(event: MouseEvent): boolean {
  if (!(event.target instanceof HTMLElement)) return false
  const el = event.target
  if (el.clientWidth <= 0 || el.clientHeight <= 0) return false
  const style = getComputedStyle(el)
  if (style.scrollbarWidth === 'none') return false

  const rect = el.getBoundingClientRect()
  const borderBottom = Number.parseFloat(style.borderBottomWidth) || 0
  const borderRight = Number.parseFloat(style.borderRightWidth) || 0

  return (
    isAxisScrollbarHit(
      el.scrollWidth > el.clientWidth,
      style.overflowX,
      event.clientY,
      rect.top + el.clientTop + el.clientHeight,
      rect.bottom - borderBottom,
    ) ||
    isAxisScrollbarHit(
      el.scrollHeight > el.clientHeight,
      style.overflowY,
      event.clientX,
      rect.left + el.clientLeft + el.clientWidth,
      rect.right - borderRight,
    )
  )
}

function isInteractiveHit(event: MouseEvent, selector = INTERACTIVE_TARGETS): boolean {
  const target = event.target instanceof Element ? event.target : null
  return (target !== null && target.closest(selector) !== null) || isNativeScrollbarHit(event)
}

function hasSelectionInTile(): boolean {
  const sel = window.getSelection()
  if (!sel || sel.isCollapsed || sel.toString().length === 0) return false
  return !!tile.value?.contains(sel.anchorNode ?? null) || !!tile.value?.contains(sel.focusNode ?? null)
}

function onPointerDown(event: PointerEvent): void {
  const targets = props.focused ? UNFOCUS_EXEMPT_TARGETS : INTERACTIVE_TARGETS
  pressIgnored = isInteractiveHit(event, targets)
}

// Interactive controls, scrollbars, and text-selection drags inside a tile run without toggling
// composer focus; clicking non-interactive content focuses the tile or unfocuses a focused tile.
async function onClick(event: MouseEvent): Promise<void> {
  const ignoredOnPress = pressIgnored
  pressIgnored = false
  if (ignoredOnPress) return

  const targets = props.focused ? UNFOCUS_EXEMPT_TARGETS : INTERACTIVE_TARGETS
  if (isInteractiveHit(event, targets) || hasSelectionInTile()) return

  if (!props.focused) {
    emit('focus')
    if (!connection.readonly) {
      await nextTick()
      pane.value?.focusComposer()
    }
    return
  }
  if (!props.zoomed) emit('unfocus')
}

const info = computed(() => props.session.info)
const state = computed(() => (info.value ? rowState(info.value) : 'idle'))
const title = computed(() => (info.value ? sessionLabel(info.value) : props.session.id))
const progress = computed(() => todoProgress(info.value?.todos))
const elapsed = computed(() => (info.value ? runningTime(info.value, now.value) : undefined))
const rootTask = computed(() => (info.value ? rootTaskOf(workspace.live, info.value) : undefined))
const rootColors = computed(() => {
  const rootIds: string[] = []
  for (const session of workspace.live) {
    const root = rootTaskOf(workspace.live, session)
    if (root) rootIds.push(root.id)
  }
  return assignRootColors(rootIds)
})
const rootTint = computed(() => (rootTask.value ? rootColors.value.get(rootTask.value.id) : undefined))
const liveById = computed(() => new Map<string, SessionInfo>(workspace.live.map((s) => [s.id, s])))
const headerMenuOpen = ref(false)
const headerMenuMounted = ref(false)
const headerMenuCoords = ref({ x: 0, y: 0 })
const headerMenuItems = computed<MenuItem[]>(() => {
  const items: MenuItem[] = []
  if (info.value?.parent) {
    const parentId = info.value.parent
    items.push({
      label: t('split.filterByCreator', { name: creatorLabel(liveById.value, parentId) }),
      checked: workspace.splitFilter === parentId,
      run: () => workspace.setSplitFilter(parentId),
    })
  }
  items.push({
    label: t('split.filterSpawnedBy', { name: title.value }),
    checked: workspace.splitFilter === props.session.id,
    run: () => workspace.setSplitFilter(props.session.id),
  })
  if (workspace.splitFilter !== 'all') {
    items.push({
      label: t('split.filterAll'),
      separatorBefore: true,
      run: () => workspace.setSplitFilter('all'),
    })
  }
  return items
})

function openHeaderMenu(event: MouseEvent): void {
  headerMenuCoords.value = { x: event.clientX, y: event.clientY }
  headerMenuMounted.value = true
  headerMenuOpen.value = true
}
</script>
<template>
  <div
    ref="tile"
    class="tile"
    :class="{ focused, zoomed, hidden, tinted: !!rootTint }"
    :style="rootTint ? { '--root-tint': rootTint } : undefined"
    :data-tile="session.id"
    @pointerdown.capture="onPointerDown"
    @pointercancel.capture="pressIgnored = false"
    @click="onClick"
  >
    <header
      class="header"
      :class="{ permission: state === 'permission' || state === 'question', error: state === 'error' }"
      :style="{ '--clear-left': `${clearance.left}px`, '--clear-right': `${clearance.right}px` }"
      :inert="zoomed || undefined"
      @dblclick="emit('zoom')"
      @contextmenu.prevent="openHeaderMenu"
    >
      <SessionDot :state="state" :tint="!focused ? rootTint : undefined" />
      <span class="title">{{ title }}</span>
      <span v-if="rootTask" class="root-chip" :title="rootTask.name">⟲ {{ rootTask.name }}</span>
      <span v-if="needsAttention(state)" class="mark">
        <Icon v-if="state === 'permission'" icon="lock-16" class="lock" />
        <Icon v-else-if="state === 'question'" icon="question-16" class="lock" />
        <AlertBadge v-else :size="BADGE_SIZE" />
      </span>
      <span v-else-if="progress" class="progress" :class="{ complete: progress.complete }">
        <Icon v-if="progress.complete" icon="check-16" />{{ progress.done }}/{{ progress.total }}
      </span>
      <span v-if="elapsed" class="elapsed">{{ elapsed }}</span>
      <button
        type="button"
        class="zoom"
        :aria-label="zoomed ? t('split.unzoom') : t('split.zoom')"
        :title="zoomed ? t('split.unzoom') : t('split.zoom')"
        @click="emit('zoom')"
      >
        <AnimatedIcon :name="zoomed ? 'tile-collapse' : 'tile-expand'" :size="20" />
      </button>
    </header>
    <SessionPane
      ref="pane"
      class="body"
      :session="session"
      :composer-shown="!connection.readonly && (focused || zoomed)"
    />
    <ContextMenu
      v-if="headerMenuMounted"
      :open="headerMenuOpen"
      :x="headerMenuCoords.x"
      :y="headerMenuCoords.y"
      :items="headerMenuItems"
      @close="headerMenuOpen = false"
    />
  </div>
</template>

<style scoped>
.tile {
  display: flex;
  flex-direction: column;
  overflow: hidden;
  border-radius: var(--radius);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  transition:
    left var(--geometry-duration) var(--motion-ease),
    top var(--geometry-duration) var(--motion-ease),
    width var(--geometry-duration) var(--motion-ease),
    height var(--geometry-duration) var(--motion-ease),
    box-shadow var(--motion-standard) var(--motion-ease),
    border-radius var(--geometry-duration) var(--motion-ease),
    opacity var(--motion-standard) var(--motion-ease),
    scale var(--motion-standard) var(--motion-ease);
}

.tile:not(.zoomed) {
  --page-padding: var(--tile-padding);
}

.tile.tinted:not(.focused):not(.zoomed) {
  box-shadow: inset 0 0 0 1px var(--root-tint);
}

.tile.focused {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.tile.zoomed {
  border-radius: 0;
  box-shadow: none;
}

.tile.hidden {
  opacity: 0;
  scale: var(--motion-tile-exit-scale);
  pointer-events: none;
}

.header {
  display: flex;
  flex: none;
  align-items: center;
  gap: 10px;
  height: var(--tile-header-height);
  padding: 0 calc(8px + var(--clear-right)) 0 calc(12px + var(--clear-left));
  overflow: hidden;
  background: var(--surface);
  box-shadow: inset 0 -1px 0 var(--border);
  transition:
    height var(--motion-standard) var(--motion-ease),
    opacity var(--motion-standard) var(--motion-ease),
    background-color var(--motion-standard) var(--motion-ease);
  user-select: none;
}

.zoomed .header {
  height: 0;
  opacity: 0;
}

.header.permission {
  background: var(--warning-surface);
}

.header.error {
  background: var(--error-surface);
}

.title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  font-size: calc(var(--font-size) - 2px);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.root-chip {
  flex: 0 1 auto;
  max-width: 120px;
  overflow: hidden;
  padding: 1px 6px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--root-tint) 12%, transparent);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--root-tint) 55%, transparent);
  color: var(--text-muted);
  font-size: 11px;
  line-height: 16px;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.progress,
.elapsed {
  flex: none;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.progress {
  display: flex;
  align-items: center;
  gap: 2px;
}

.progress.complete {
  color: var(--success-text);
}

.mark {
  display: flex;
  flex: none;
}

.lock {
  color: var(--warning-text);
}

.zoom {
  --face: var(--surface);
  display: flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border-radius: 50%;
  background: var(--face);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text-muted);
  transition:
    --face var(--motion-quick) var(--motion-ease),
    background-color var(--motion-quick) var(--motion-ease),
    box-shadow var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease),
    scale 240ms var(--motion-emphasis-ease);
}

.zoom:hover {
  --face: var(--surface-hover);
  box-shadow:
    inset 0 0 0 1px color-mix(in srgb, var(--accent) 48%, var(--border)),
    0 2px 8px -2px color-mix(in srgb, var(--accent) 26%, transparent);
  color: var(--text);
  scale: 1.06;
}

.zoom:active {
  scale: 0.9;
  transition-duration: var(--motion-quick);
  transition-timing-function: var(--motion-ease);
}
.body {
  flex: 1;
  min-height: 0;
}
</style>
