<script setup lang="ts">
// Current message position indicator in the status line (`current / total`).
// Clicking opens a popover above the button to jump to a message number, first, or last.
import { computed, nextTick, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { clamp } from '../clamp.ts'
import { Key } from '../keys.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { placeInPane } from '../shell/popoverPlacement.ts'
import Icon from './Icon.vue'

const props = defineProps<{ session: ChatSession; currentSeq?: number }>()
const emit = defineEmits<{ jumpToSeq: [seq: number] }>()

const POPOVER_GAP = 6
const POPOVER_WIDTH = 220
const EDGE_MARGIN = 8

const { t } = useI18n()
const button = useTemplateRef<HTMLElement>('button')
const popover = useTemplateRef<HTMLElement>('popover')
const input = useTemplateRef<HTMLInputElement>('input')
const open = ref(false)
const jumpDraft = ref('')
const position = ref({ left: 0, width: POPOVER_WIDTH, bottom: 0 })

const totalMessages = computed(() => props.session.totalMessages ?? 0)
const displaySeq = computed(() => {
  const total = totalMessages.value
  if (total <= 0) return 0
  if (props.currentSeq !== undefined && props.currentSeq > 0) return Math.min(props.currentSeq, total)
  return props.session.loadedEnd > 0 ? Math.min(props.session.loadedEnd, total) : total
})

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

function parseTarget(raw: string): number | undefined {
  const trimmed = raw.trim()
  if (trimmed === '') return undefined
  const parsed = Number(trimmed)
  if (!Number.isFinite(parsed)) return undefined
  return clamp(Math.round(parsed), 1, totalMessages.value)
}

function submitJump(): void {
  const target = parseTarget(jumpDraft.value)
  if (target === undefined) return
  emit('jumpToSeq', target)
  close()
}

function jumpDirect(target: number): void {
  if (totalMessages.value <= 0) return
  emit('jumpToSeq', clamp(target, 1, totalMessages.value))
  close()
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key !== Key.Escape) return
  event.preventDefault()
  event.stopPropagation()
  close()
}

function onPointerDown(event: PointerEvent): void {
  const target = event.target as Node
  if (!button.value?.contains(target) && !popover.value?.contains(target)) close()
}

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

watch(open, (isOpen) => {
  if (isOpen) {
    jumpDraft.value = String(displaySeq.value)
    listen()
    void nextTick(() => {
      input.value?.focus()
      input.value?.select()
    })
    return
  }
  unlisten()
})
watch(() => props.session.id, close)
watch(totalMessages, (total) => {
  if (total <= 0) close()
})
onBeforeUnmount(unlisten)
</script>

<template>
  <div v-if="totalMessages > 0" class="message-pos">
    <button
      ref="button"
      type="button"
      class="message-pos-button"
      :aria-expanded="open"
      :title="t('status.messagePosition')"
      :aria-label="t('status.messagePosition')"
      @click="toggle"
    >
      <span class="counts">{{ displaySeq }} / {{ totalMessages }}</span>
    </button>
    <Teleport to="body">
      <Transition name="pos-pop">
        <div
          v-if="open"
          ref="popover"
          class="pos-popover"
          role="dialog"
          :aria-label="t('status.jumpToMessage')"
          :style="{
            left: `${position.left}px`,
            width: `${position.width}px`,
            bottom: `${position.bottom}px`,
          }"
        >
          <div class="head">{{ t('status.jumpToMessage') }}</div>
          <div class="jump-row">
            <input
              ref="input"
              v-model="jumpDraft"
              type="text"
              inputmode="numeric"
              class="jump-input"
              :placeholder="t('status.jumpPlaceholder', { total: totalMessages })"
              :aria-label="t('status.jumpToMessage')"
              @keydown.enter.prevent="submitJump"
            />
            <button
              type="button"
              class="jump-confirm"
              :aria-label="t('question.confirm')"
              @click="submitJump"
            >
              <Icon icon="check-16" />
            </button>
          </div>
          <div class="quick-row">
            <button type="button" class="quick-btn" @click="jumpDirect(1)">
              {{ t('status.jumpFirst') }}
            </button>
            <button type="button" class="quick-btn" @click="jumpDirect(totalMessages)">
              {{ t('status.jumpLast', { total: totalMessages }) }}
            </button>
          </div>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.message-pos {
  display: flex;
  flex: none;
}

.message-pos-button {
  display: flex;
  align-items: center;
  height: 24px;
  padding: 0 6px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.message-pos-button:hover {
  background: var(--surface-hover);
}

.message-pos-button:focus-visible {
  outline-offset: -2px;
}

.pos-popover {
  position: fixed;
  z-index: 20;
  padding: 10px 12px 12px;
  border-radius: var(--radius);
  background: var(--surface);
  box-shadow:
    inset 0 0 0 1px var(--border),
    0 6px 24px rgb(0 0 0 / 0.18);
  box-sizing: border-box;
}

.head {
  margin-bottom: 8px;
  font-size: var(--small-font-size);
  font-weight: 600;
  color: var(--text);
}

.jump-row {
  display: flex;
  align-items: center;
  gap: 6px;
}

.jump-input {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 8px;
  border: 0;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font: inherit;
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
  outline: 0;
}

.jump-input:focus {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.jump-confirm {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border-radius: var(--radius-small);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text-muted);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.jump-confirm:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.quick-row {
  display: flex;
  gap: 6px;
  margin-top: 8px;
}

.quick-btn {
  flex: 1;
  min-width: 0;
  height: 24px;
  padding: 0 8px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.quick-btn:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.pos-pop-enter-active {
  transition:
    opacity var(--motion-quick) var(--motion-ease),
    translate var(--motion-quick) var(--motion-ease),
    scale var(--motion-quick) var(--motion-ease);
}

.pos-pop-leave-active {
  transition:
    opacity var(--motion-quick) var(--motion-exit-ease),
    scale var(--motion-quick) var(--motion-exit-ease);
}

.pos-pop-enter-from,
.pos-pop-leave-to {
  opacity: 0;
  translate: 0 4px;
  scale: var(--motion-pop-scale);
}
</style>
