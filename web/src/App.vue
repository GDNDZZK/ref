<script setup lang="ts">
// The window (Main.qml): the sidebar beside the content, which is one session or the split view,
// with the corner buttons, toasts and dialogs on top.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import AnimatedIcon from './components/AnimatedIcon.vue'
import BackendBanner from './components/BackendBanner.vue'
import CircleButton from './components/CircleButton.vue'
import ConnectionBanner from './components/ConnectionBanner.vue'
import ContextMenu from './components/ContextMenu.vue'
import type { MenuItem } from './components/ContextMenu.vue'
import DialogHost from './components/DialogHost.vue'
import Icon from './components/Icon.vue'
import KeyEntry from './components/KeyEntry.vue'
import NoticeList from './components/NoticeList.vue'
import NotificationPrompt from './components/NotificationPrompt.vue'
import SessionPane from './components/SessionPane.vue'
import Sidebar from './components/Sidebar.vue'
import SplitView from './components/SplitView.vue'
import TextButton from './components/TextButton.vue'
import ThemeToggle from './components/ThemeToggle.vue'
import { registerBuiltinCommands } from './commands/builtin.ts'
import { installCustomCommands } from './commands/custom.ts'
import { setBaseTitle } from './composables/useAttention.ts'
import { usePermissionKeys } from './composables/usePermissionKeys.ts'
import { useShortcuts } from './composables/useShortcuts.ts'
import { APP_TITLE } from './notify/center.ts'
import type { SessionInfo } from './proto/generated'
import { creatorLabel, sessionLabel } from './shell/sessionRow.ts'
import { useCommandsStore } from './stores/commands.ts'
import { useConnectionStore } from './stores/connection.ts'
import { useDialogsStore } from './stores/dialogs.ts'
import { useLayoutStore } from './stores/layout.ts'
import { useNoticesStore } from './stores/notices.ts'
import { useNotificationsStore } from './stores/notifications.ts'
import { useSettingsStore } from './stores/settings.ts'
import { useWorkspaceStore } from './stores/workspace.ts'
import { useUpdateStore } from './stores/update.ts'

const { t, te } = useI18n()
const connection = useConnectionStore()
const workspace = useWorkspaceStore()
const commands = useCommandsStore()
const dialogs = useDialogsStore()
const layout = useLayoutStore()
const SPLIT_FILTER_MENU_GAP_PX = 6
const notices = useNoticesStore()
const notifications = useNotificationsStore()
const settings = useSettingsStore()
const update = useUpdateStore()
const offUpdateOpen = connection.onOpen(() => {
  if (connection.backendTooOld || connection.readonly) return
  void update.refreshStatus()
})
const offUpdateFrame = connection.onFrame((frame) => {
  if (frame.kind === 'update_status') {
    update.handleUpdateStatus(frame.status)
  } else if (frame.kind === 'update_applying') {
    update.handleUpdateApplying(frame.from_version, frame.to_version)
  }
})
const offUpdateBeforeSwitch = connection.onBeforeSwitch(() => {
  update.reset()
})
registerBuiltinCommands()
installCustomCommands()
useShortcuts()
usePermissionKeys()

// The tab is named after the open session.
watch(
  () => (workspace.current?.info ? sessionLabel(workspace.current.info) : ''),
  (title) => setBaseTitle(title ? `${title} · ${APP_TITLE}` : APP_TITLE),
  { immediate: true },
)

// Leaving split view while zoomed hands over instantaneously to the full-bleed SessionPane.
const leavingZoomed = ref(false)
let splitZoomedId: string | undefined
watch(
  () => workspace.zoomedId,
  (id) => {
    if (workspace.mode === 'split') splitZoomedId = id
  },
  { flush: 'sync', immediate: true },
)
watch(
  () => workspace.mode,
  (mode, prevMode) => {
    if (mode === 'split') {
      splitZoomedId = workspace.zoomedId
      leavingZoomed.value = false
      return
    }
    if (prevMode === 'split') {
      leavingZoomed.value = splitZoomedId !== undefined
      splitZoomedId = undefined
    }
  },
  { flush: 'sync' },
)

const splitLabel = computed(() => (workspace.mode === 'split' ? t('split.leave') : t('split.enter')))
const showSplitFilter = computed(() => workspace.mode === 'split' && !workspace.zoomedId)
const notifyEnabled = computed(() => settings.settings.notifications.enabled)
const notifyLabel = computed(() => {
  if (notifyEnabled.value) {
    return te('notifySettings.muteTooltip')
      ? t('notifySettings.muteTooltip')
      : 'Notifications on (click to mute)'
  }
  return te('notifySettings.unmuteTooltip')
    ? t('notifySettings.unmuteTooltip')
    : 'Notifications muted (click to enable)'
})

function toggleNotifications(): void {
  const next = !notifyEnabled.value
  settings.update((draft) => {
    draft.notifications.enabled = next
  })
  if (next && notifications.availability === 'available' && notifications.permission === 'default') {
    void notifications.requestPermission()
  }
}
const liveById = computed(() => new Map<string, SessionInfo>(workspace.live.map((s) => [s.id, s])))
const splitCreators = computed(() => {
  const ids = new Set<string>()
  for (const session of workspace.live) {
    if (
      session.live &&
      session.id !== workspace.currentId &&
      (connection.readonly || session.attached === 0) &&
      session.parent
    ) {
      ids.add(session.parent)
    }
  }
  return [...ids].map((id) => ({ id, name: creatorLabel(liveById.value, id) }))
})
const activeCreatorFilterName = computed(() => {
  const filter = workspace.splitFilter
  if (filter === 'all' || filter === 'user') return undefined
  return creatorLabel(liveById.value, filter)
})
const splitFilterButton = useTemplateRef<HTMLButtonElement>('splitFilterButton')
const splitFilterMenuOpen = ref(false)
const splitFilterMenuMounted = ref(false)
const splitFilterMenuCoords = ref({ x: 0, y: 0 })
const splitFilterMenuItems = computed<MenuItem[]>(() => [
  {
    label: t('dialog.sessions.filterAll'),
    checked: workspace.splitFilter === 'all',
    run: () => workspace.setSplitFilter('all'),
  },
  {
    label: t('dialog.sessions.filterUser'),
    checked: workspace.splitFilter === 'user',
    run: () => workspace.setSplitFilter('user'),
  },
  ...splitCreators.value.map((creator, index) => ({
    label: t('dialog.sessions.filterByName', { name: creator.name }),
    checked: workspace.splitFilter === creator.id,
    separatorBefore: index === 0,
    run: () => workspace.setSplitFilter(creator.id),
  })),
])

function toggleSplitFilterMenu(): void {
  if (splitFilterMenuOpen.value) {
    splitFilterMenuOpen.value = false
    return
  }
  const rect = splitFilterButton.value?.getBoundingClientRect()
  splitFilterMenuCoords.value = {
    x: rect ? rect.left : 0,
    y: rect ? rect.bottom + SPLIT_FILTER_MENU_GAP_PX : 0,
  }
  splitFilterMenuMounted.value = true
  splitFilterMenuOpen.value = true
}

function toggleSplit(): void {
  commands.run('watch').catch(notices.pushError)
}

const contentRef = useTemplateRef<HTMLElement>('contentEl')
const leftCornerRef = useTemplateRef<HTMLElement>('leftCorner')
const rightCornerRef = useTemplateRef<HTMLElement>('rightCorner')
const splitFilterCapsuleRef = useTemplateRef<HTMLElement>('splitFilterCapsule')
const SPLIT_FILTER_CORNER_GAP_PX = 8
const SPLIT_FILTER_EDGE_INSET_PX = 14
const splitFilterStacked = ref(layout.narrow)
const splitFilterLeftPx = ref<number | undefined>(undefined)

function updateSplitFilterPosition(): void {
  if (!showSplitFilter.value) {
    splitFilterStacked.value = layout.narrow
    splitFilterLeftPx.value = undefined
    return
  }
  const contentEl = contentRef.value
  const capsuleEl = splitFilterCapsuleRef.value
  const contentRect = contentEl?.getBoundingClientRect()
  if (!contentEl || !capsuleEl || !contentRect || contentRect.width <= 0) {
    splitFilterStacked.value = layout.narrow
    splitFilterLeftPx.value = undefined
    return
  }
  if (layout.narrow) {
    splitFilterStacked.value = true
    splitFilterLeftPx.value = undefined
    return
  }
  const leftRect = leftCornerRef.value?.getBoundingClientRect()
  const rightRect = rightCornerRef.value?.getBoundingClientRect()
  const leftClear =
    (connection.readonly || !layout.sidebarVisible) && leftRect && leftRect.width > 0
      ? leftRect.right - contentRect.left + SPLIT_FILTER_CORNER_GAP_PX
      : SPLIT_FILTER_EDGE_INSET_PX
  const rightClear =
    rightRect && rightRect.width > 0
      ? contentRect.right - rightRect.left + SPLIT_FILTER_CORNER_GAP_PX
      : SPLIT_FILTER_EDGE_INSET_PX
  const available = contentRect.width - leftClear - rightClear
  const needed = Math.max(capsuleEl.scrollWidth, capsuleEl.offsetWidth)
  if (needed <= 0 || available <= 0) {
    splitFilterStacked.value = false
    splitFilterLeftPx.value = undefined
    return
  }
  if (available < needed) {
    splitFilterStacked.value = true
    splitFilterLeftPx.value = undefined
    return
  }
  splitFilterStacked.value = false
  const centered = (contentRect.width - needed) / 2
  splitFilterLeftPx.value = Math.max(leftClear, Math.min(centered, contentRect.width - rightClear - needed))
}

let splitFilterObserver: ResizeObserver | undefined
onMounted(() => {
  if (typeof ResizeObserver !== 'undefined') {
    splitFilterObserver = new ResizeObserver(() => updateSplitFilterPosition())
    if (contentRef.value) splitFilterObserver.observe(contentRef.value)
    if (rightCornerRef.value) splitFilterObserver.observe(rightCornerRef.value)
    if (leftCornerRef.value) splitFilterObserver.observe(leftCornerRef.value)
    if (splitFilterCapsuleRef.value) splitFilterObserver.observe(splitFilterCapsuleRef.value)
  }
  updateSplitFilterPosition()
})
onBeforeUnmount(() => {
  splitFilterObserver?.disconnect()
  offUpdateOpen()
  offUpdateFrame()
  offUpdateBeforeSwitch()
})
watch(
  [
    showSplitFilter,
    () => layout.narrow,
    () => layout.sidebarVisible,
    () => connection.readonly,
    () => workspace.splitFilter,
    splitCreators,
  ],
  async () => {
    await nextTick()
    if (splitFilterObserver) {
      if (leftCornerRef.value) splitFilterObserver.observe(leftCornerRef.value)
      if (splitFilterCapsuleRef.value) splitFilterObserver.observe(splitFilterCapsuleRef.value)
    }
    updateSplitFilterPosition()
  },
  { flush: 'post' },
)

const splitFilterStyle = computed(() =>
  !splitFilterStacked.value && splitFilterLeftPx.value !== undefined
    ? { left: `${splitFilterLeftPx.value}px`, translate: '0 0' }
    : undefined,
)
</script>

<template>
  <KeyEntry v-if="connection.keyRequired" />
  <div v-else class="app">
    <div class="shell" :inert="dialogs.current !== undefined || update.applyingOverlay !== null">
      <Sidebar v-if="!connection.readonly" />
      <Transition name="fade">
        <div
          v-if="!connection.readonly && layout.narrow && layout.sidebarVisible"
          class="drawer-scrim"
          @click="layout.closeDrawer()"
        />
      </Transition>
      <main ref="contentEl" class="content">
        <BackendBanner />
        <ConnectionBanner />
        <NotificationPrompt />
        <div class="stage">
          <SessionPane
            v-if="workspace.mode !== 'split' && workspace.current"
            :key="workspace.current.id"
            :session="workspace.current"
          />
          <div
            v-else-if="workspace.mode !== 'split' && connection.state === 'open' && !connection.backendTooOld"
            class="empty-workspace"
          >
            <p class="empty-title">{{ t('workspace.empty') }}</p>
            <div class="empty-actions">
              <TextButton
                class="primary-action"
                :label="t('sidebar.newSessionIn')"
                @click="dialogs.open({ kind: 'newSession' })"
              />
              <TextButton
                :label="t('sidebar.newSession')"
                @click="commands.run('new').catch(notices.pushError)"
              />
            </div>
            <p v-if="workspace.cwd" class="empty-cwd">{{ workspace.cwd }}</p>
          </div>
          <Transition name="split-fade" :css="!leavingZoomed">
            <SplitView v-if="workspace.mode === 'split'" :filter-stacked="splitFilterStacked" />
          </Transition>
        </div>

        <Transition name="fade">
          <div v-if="connection.readonly || !layout.sidebarVisible" ref="leftCorner" class="corner left">
            <div v-if="connection.readonly" class="observer-badge" :title="t('observer.badgeTitle')">
              <Icon icon="eye-16" />
              <span>{{ t('observer.badge') }}</span>
            </div>
            <template v-else>
              <CircleButton :label="t('sidebar.show')" @click="layout.toggleSidebar()">
                <AnimatedIcon name="sidebar" :size="20" />
              </CircleButton>
              <CircleButton
                tone="success"
                :label="t('sidebar.newSession')"
                @click="commands.run('new').catch(notices.pushError)"
              >
                <AnimatedIcon name="plus" :size="20" />
              </CircleButton>
            </template>
          </div>
        </Transition>
        <Transition name="fade">
          <div
            v-if="showSplitFilter"
            ref="splitFilterCapsule"
            class="split-filter"
            :class="{ stacked: splitFilterStacked }"
            :style="splitFilterStyle"
            role="group"
            :aria-label="t('split.filterLabel')"
          >
            <button
              type="button"
              class="split-filter-pill"
              :class="{ active: workspace.splitFilter === 'all' }"
              :aria-pressed="workspace.splitFilter === 'all'"
              @click="workspace.setSplitFilter('all')"
            >
              {{ t('dialog.sessions.filterAll') }}
            </button>
            <button
              type="button"
              class="split-filter-pill"
              :class="{ active: workspace.splitFilter === 'user' }"
              :aria-pressed="workspace.splitFilter === 'user'"
              @click="workspace.setSplitFilter('user')"
            >
              {{ t('dialog.sessions.filterUser') }}
            </button>
            <button
              v-if="activeCreatorFilterName"
              type="button"
              class="split-filter-pill active creator-pill"
              :title="t('split.clearFilter')"
              @click="workspace.setSplitFilter('all')"
            >
              {{ t('dialog.sessions.filterByName', { name: activeCreatorFilterName }) }} ×
            </button>
            <button
              v-if="splitCreators.length > 0"
              ref="splitFilterButton"
              type="button"
              class="split-filter-more"
              :aria-label="t('split.filterCreators')"
              :title="t('split.filterCreators')"
              :aria-expanded="splitFilterMenuOpen"
              aria-haspopup="menu"
              @click="toggleSplitFilterMenu"
            >
              <Icon icon="filter-16" />
            </button>
            <ContextMenu
              v-if="splitFilterMenuMounted"
              :open="splitFilterMenuOpen"
              :x="splitFilterMenuCoords.x"
              :y="splitFilterMenuCoords.y"
              :items="splitFilterMenuItems"
              @close="splitFilterMenuOpen = false"
            />
          </div>
        </Transition>
        <div ref="rightCorner" class="corner right">
          <CircleButton
            v-if="workspace.mode === 'split' && workspace.zoomedId"
            class="unzoom-button"
            :label="t('split.unzoom')"
            @click="workspace.unzoom()"
          >
            <AnimatedIcon name="tile-collapse" :size="20" />
          </CircleButton>
          <CircleButton
            v-if="!connection.readonly"
            class="split-button"
            :active="workspace.mode === 'split'"
            :label="splitLabel"
            @click="toggleSplit"
          >
            <AnimatedIcon name="split" :size="20" :active="workspace.mode === 'split'" />
          </CircleButton>
          <CircleButton
            v-if="!connection.readonly"
            class="notify-button"
            :tone="notifyEnabled ? 'warning' : 'neutral'"
            :label="notifyLabel"
            @click="toggleNotifications"
          >
            <AnimatedIcon :name="notifyEnabled ? 'bell' : 'bell-off'" :size="20" />
          </CircleButton>
          <CircleButton
            v-if="connection.readonly && connection.backendSource !== 'direct'"
            class="sign-out-button"
            :label="t('observer.signOut')"
            @click="connection.signOut()"
          >
            <svg
              width="20"
              height="20"
              viewBox="0 0 20 20"
              fill="none"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
            >
              <path d="M8 17H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3" />
              <path d="M13 14l4-4-4-4" />
              <path d="M17 10H8" />
            </svg>
          </CircleButton>
          <ThemeToggle />
        </div>
      </main>
      <NoticeList />
    </div>
    <DialogHost />
    <Transition name="fade">
      <div
        v-if="update.applyingOverlay"
        class="update-overlay"
        role="alertdialog"
        aria-modal="true"
        aria-live="assertive"
        :aria-label="t('update.applyingTitle')"
      >
        <div class="update-overlay-card">
          <span class="update-spinner" aria-hidden="true" />
          <h2 class="update-overlay-title">
            {{
              t('update.applyingHeading', {
                from: update.applyingOverlay.fromVersion,
                to: update.applyingOverlay.toVersion,
              })
            }}
          </h2>
          <p class="update-overlay-body">{{ t('update.applyingBody') }}</p>
        </div>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
.app,
.shell {
  display: flex;
  height: 100%;
}

.app {
  position: relative;
}

.shell {
  flex: 1;
  min-width: 0;
}

.content {
  position: relative;
  display: flex;
  flex: 1;
  flex-direction: column;
  min-width: 0;
  background: var(--background);
}

.stage {
  position: relative;
  display: flex;
  flex: 1;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
}

.empty-workspace {
  display: flex;
  flex: 1;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: var(--page-padding);
  color: var(--text-muted);
}

.empty-title {
  margin: 0;
}

.empty-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 6px;
}

.primary-action :deep(.face) {
  color: var(--accent-text);
}

.empty-cwd {
  margin: 0;
  max-width: min(var(--content-width), 100%);
  overflow: hidden;
  font: var(--small-font-size) var(--font-mono);
  opacity: 0.75;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.corner {
  position: absolute;
  top: var(--corner-inset);
  z-index: 5;
  display: flex;
  gap: var(--corner-gap);
}

.corner.left {
  left: var(--corner-inset);
}

.corner.right {
  right: var(--corner-inset);
}

.observer-badge {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 34px;
  padding: 0 12px;
  border-radius: 17px;
  background: var(--surface);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text-muted);
  font-size: var(--small-font-size);
  white-space: nowrap;
  user-select: none;
}
.split-filter {
  position: absolute;
  top: var(--corner-inset);
  left: 50%;
  translate: -50% 0;
  z-index: 5;
  display: flex;
  align-items: center;
  gap: 2px;
  height: 34px;
  max-width: calc(100% - 2 * var(--corner-inset));
  padding: 3px;
  border-radius: 17px;
  background: var(--surface);
  box-shadow: inset 0 0 0 1px var(--border);
  overflow-x: auto;
  scrollbar-width: none;
  user-select: none;
}

.split-filter::-webkit-scrollbar {
  display: none;
}

.split-filter.stacked {
  top: var(--sidebar-header-height);
  left: 50%;
  translate: -50% 0;
}

.split-filter-pill,
.split-filter-more {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 28px;
  border-radius: 14px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  white-space: nowrap;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.split-filter-pill {
  padding: 0 10px;
}

.creator-pill {
  max-width: 150px;
  overflow: hidden;
  text-overflow: ellipsis;
}

.split-filter-more {
  width: 28px;
}

.split-filter-pill:hover,
.split-filter-more:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.split-filter-pill.active {
  background: var(--user-bubble);
  box-shadow: inset 0 0 0 1px var(--user-bubble-border);
  color: var(--text);
}

.drawer-scrim {
  position: fixed;
  inset: 0;
  z-index: 14;
  background: var(--scrim);
}

.fade-enter-active,
.fade-leave-active {
  transition: opacity var(--motion-standard) var(--motion-ease);
}

.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}

.split-fade-enter-active,
.split-fade-leave-active {
  transition: opacity var(--motion-standard) var(--motion-ease);
}

.split-fade-leave-active {
  position: absolute;
  inset: 0;
  z-index: 2;
  pointer-events: none;
}

.split-fade-enter-from,
.split-fade-leave-to {
  opacity: 0;
}

.update-overlay {
  position: fixed;
  inset: 0;
  z-index: 60;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  background: var(--scrim);
  backdrop-filter: blur(4px);
}

.update-overlay-card {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  width: min(420px, 100%);
  padding: 28px 26px;
  border-radius: var(--radius-large);
  background: var(--surface);
  box-shadow:
    inset 0 0 0 1px var(--border),
    0 14px 42px #00000040;
  text-align: center;
}

.update-spinner {
  width: 28px;
  height: 28px;
  border: 2.5px solid var(--border);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: update-spin 0.9s linear infinite;
}

@keyframes update-spin {
  to {
    rotate: 360deg;
  }
}

.update-overlay-title {
  margin: 0;
  color: var(--text);
  font-size: calc(var(--font-size) + 1px);
  font-weight: 600;
}

.update-overlay-body {
  margin: 0;
  color: var(--text-muted);
  font-size: var(--secondary-font-size);
  line-height: 1.5;
}

@media (prefers-reduced-motion: reduce) {
  .update-spinner {
    animation: none;
    border-color: var(--accent);
    opacity: 0.7;
  }
}
</style>
