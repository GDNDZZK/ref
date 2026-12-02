<script setup lang="ts">
// Current message position indicator in the status line (`current / total`).
// Clicking opens a popover above the button to jump to a message number, top, or bottom.
import { computed, nextTick, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { clamp } from '../clamp.ts'
import { Key } from '../keys.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { placeInPane } from '../shell/popoverPlacement.ts'

const props = defineProps<{ session: ChatSession; currentSeq?: number }>()
const emit = defineEmits<{ jumpToSeq: [seq: number] }>()

const POPOVER_GAP = 6
const POPOVER_WIDTH = 240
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

const draftNumber = computed(() => parseTarget(jumpDraft.value))
const stepperBase = computed(() => draftNumber.value ?? displaySeq.value)
const canDecrease = computed(() => stepperBase.value > 1)
const canIncrease = computed(() => stepperBase.value < totalMessages.value)

function stepDraft(delta: number): void {
  const total = totalMessages.value
  if (total <= 0) return
  jumpDraft.value = String(clamp(stepperBase.value + delta, 1, total))
}

function submitJump(): void {
  const target = draftNumber.value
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
          <div class="stepper">
            <button
              type="button"
              class="stepper-btn"
              :disabled="!canDecrease"
              aria-label="-1"
              @click="stepDraft(-1)"
            >
              −
            </button>
            <input
              ref="input"
              v-model="jumpDraft"
              type="text"
              inputmode="numeric"
              class="stepper-input"
              :placeholder="t('status.jumpPlaceholder', { total: totalMessages })"
              :aria-label="t('status.jumpToMessage')"
              @keydown.enter.prevent="submitJump"
              @keydown.arrow-up.prevent="stepDraft(1)"
              @keydown.arrow-down.prevent="stepDraft(-1)"
            />
            <button
              type="button"
              class="stepper-btn"
              :disabled="!canIncrease"
              aria-label="+1"
              @click="stepDraft(1)"
            >
              +
            </button>
          </div>
          <div class="action-row">
            <div class="quick-group">
              <button type="button" class="quick-btn" @click="jumpDirect(1)">
                {{ t('status.jumpFirst') }}
              </button>
              <button type="button" class="quick-btn" @click="jumpDirect(totalMessages)">
                {{ t('status.jumpLast') }}
              </button>
            </div>
            <button type="button" class="go-btn" :disabled="draftNumber === undefined" @click="submitJump">
              {{ t('status.jumpGo') }}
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
  user-select: none;
}

.head {
  margin-bottom: 8px;
  font-size: var(--small-font-size);
  font-weight: 600;
  color: var(--text);
}

.stepper {
  display: flex;
  align-items: center;
  width: 100%;
  height: 28px;
  border-radius: 14px;
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  overflow: hidden;
}

.stepper:focus-within {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.stepper-btn {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 100%;
  color: var(--text-muted);
  font-size: var(--font-size);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.stepper-btn:not(:disabled):hover {
  background: var(--surface-hover);
  color: var(--text);
}

.stepper-btn:disabled {
  opacity: 0.4;
  cursor: default;
}

.stepper-input {
  flex: 1;
  min-width: 0;
  height: 100%;
  padding: 0 4px;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--text);
  font: inherit;
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
  text-align: center;
  appearance: textfield;
  -moz-appearance: textfield;
}

.stepper-input::-webkit-inner-spin-button,
.stepper-input::-webkit-outer-spin-button {
  -webkit-appearance: none;
  margin: 0;
}

.action-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 8px;
}

.quick-group {
  display: flex;
  align-items: center;
  gap: 4px;
  min-width: 0;
}

.quick-btn {
  flex: none;
  height: 26px;
  padding: 0 8px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  font-size: var(--small-font-size);
  white-space: nowrap;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.quick-btn:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.go-btn {
  flex: none;
  height: 26px;
  padding: 0 12px;
  border-radius: 13px;
  background: var(--accent);
  color: var(--on-accent);
  font-size: var(--small-font-size);
  font-weight: 500;
  white-space: nowrap;
  transition:
    filter var(--motion-quick) var(--motion-ease),
    opacity var(--motion-quick) var(--motion-ease),
    scale var(--motion-quick) var(--motion-ease);
}

.go-btn:not(:disabled):hover {
  filter: brightness(1.08);
}

.go-btn:not(:disabled):active {
  scale: 0.94;
}

.go-btn:disabled {
  opacity: 0.4;
  cursor: default;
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
