<script setup lang="ts">
// A session from history in the sidebar (HistoryRow.qml): title, directory and when it was last used.
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { SessionInfo } from '../proto/generated'
import { relativeTimeText } from '../shell/relativeTimeText.ts'
import { dirName, relativeTime, sessionLabel } from '../shell/sessionRow.ts'
import AnimatedIcon from './AnimatedIcon.vue'
import ContextMenu from './ContextMenu.vue'
import type { MenuItem } from './ContextMenu.vue'

const props = defineProps<{ info: SessionInfo; creatorName?: string }>()
const emit = defineEmits<{
  open: []
  remove: []
  filterByCreator: [creatorId: string]
  pin: [pinned: boolean]
}>()

const UNPIN_ANIM_MS = 340
const UNPIN_SAFETY_MS = 3000
const { t, locale } = useI18n()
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

onBeforeUnmount(() => {
  resetUnpinState()
})

const title = computed(() => sessionLabel(props.info))

const subtitle = computed(() => {
  const when = relativeTimeText(relativeTime(props.info.updated_at, Date.now()), t, locale.value)
  const creator = props.info.parent ? `⟲ ${props.creatorName ?? props.info.parent}` : ''
  const rawPeer = props.info.name.trim()
  const peerName = rawPeer && rawPeer !== title.value.trim() ? rawPeer : ''
  return [dirName(props.info.cwd), when, creator, peerName].filter(Boolean).join(' · ')
})

const menuCoords = ref({ x: 0, y: 0 })
const menuOpen = ref(false)
const menuMounted = ref(false)
const menuItems = computed<MenuItem[]>(() => [
  { label: pinned.value ? t('sidebar.unpin') : t('sidebar.pin'), run: () => emit('pin', !pinned.value) },
  ...(props.info.parent
    ? [{ label: t('sidebar.filterByCreator'), run: () => emit('filterByCreator', props.info.parent!) }]
    : []),
  { label: t('sidebar.filterSpawnedHistory'), run: () => emit('filterByCreator', props.info.id) },
  { label: t('sidebar.delete'), danger: true, separatorBefore: true, run: () => emit('remove') },
])

function openMenu(event: MouseEvent): void {
  menuCoords.value = { x: event.clientX, y: event.clientY }
  menuMounted.value = true
  menuOpen.value = true
}
</script>

<template>
  <div
    class="history-row"
    :class="{ pinned: effectivePinned }"
    role="button"
    tabindex="0"
    @click="emit('open')"
    @keydown.enter.self="emit('open')"
    @contextmenu.prevent="openMenu"
  >
    <div class="main">
      <span class="title">{{ title }}</span>
      <span class="subtitle">{{ subtitle }}</span>
    </div>
    <button
      type="button"
      class="pin"
      :class="{ pinned: effectivePinned, unpinning }"
      :title="effectivePinned ? t('sidebar.unpin') : t('sidebar.pin')"
      :aria-label="effectivePinned ? t('sidebar.unpin') : t('sidebar.pin')"
      @click.stop="onPinClick"
    >
      <AnimatedIcon name="pin" :size="16" :active="effectivePinned" />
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
.history-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 8px;
  height: var(--sidebar-history-row-height);
  padding: 0 12px;
  border-radius: var(--radius);
  cursor: pointer;
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.history-row:hover {
  background: var(--surface-hover);
}

.main {
  display: flex;
  flex: 1;
  flex-direction: column;
  justify-content: center;
  min-width: 0;
}

.title,
.subtitle {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.title {
  font-size: calc(var(--font-size) - 2px);
}

.subtitle {
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.pin {
  position: absolute;
  right: 12px;
  display: flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  opacity: 0;
  pointer-events: none;
  transition:
    opacity var(--motion-quick) var(--motion-ease),
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.pin:hover {
  background: var(--surface);
  color: var(--text);
}

.pin.pinned,
.pin.unpinning {
  position: static;
  opacity: 1;
  pointer-events: auto;
}

.pin.pinned {
  color: var(--accent-text);
}

.pin.pinned:hover {
  color: var(--accent-text);
}

.history-row:hover .pin,
.history-row:focus-within .pin {
  opacity: 1;
  pointer-events: auto;
}
</style>
