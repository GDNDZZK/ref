<script setup lang="ts">
// Thin overlay scrollbar track and thumb for any vertical scroll host.
import { computed, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { clamp } from '../clamp.ts'

const props = defineProps<{ target: HTMLElement | null | undefined }>()

const THUMB_MIN_HEIGHT = 32
const SCROLL_IDLE_MS = 700

const trackEl = useTemplateRef<HTMLElement>('trackEl')
const thumbEl = useTemplateRef<HTMLElement>('thumbEl')

const scrollTopRef = ref(0)
const scrollHeightRef = ref(0)
const clientHeightRef = ref(0)
const trackHeightRef = ref(0)
const scrolling = ref(false)
const dragging = ref(false)

let activePointerId: number | undefined
let dragGrabOffset = 0
let attachedTarget: HTMLElement | null = null
let observedFirstChild: Element | null = null
let resizeObserver: ResizeObserver | undefined
let mutationObserver: MutationObserver | undefined
let scrollIdleTimer: ReturnType<typeof setTimeout> | undefined

const visible = computed(() => clientHeightRef.value > 0 && scrollHeightRef.value > clientHeightRef.value + 1)

const effectiveTrackHeight = computed(() =>
  trackHeightRef.value > 0 ? trackHeightRef.value : clientHeightRef.value,
)

const thumbHeight = computed(() => {
  const track = effectiveTrackHeight.value
  const total = scrollHeightRef.value
  if (track <= 0 || total <= 0) return THUMB_MIN_HEIGHT
  const minHeight = Math.min(THUMB_MIN_HEIGHT, track)
  const ratio = clientHeightRef.value / total
  return clamp(Math.round(track * ratio), minHeight, track)
})

const maxScrollTop = computed(() => Math.max(0, scrollHeightRef.value - clientHeightRef.value))

const thumbTop = computed(() => {
  const maxTop = Math.max(0, effectiveTrackHeight.value - thumbHeight.value)
  if (maxTop <= 0 || maxScrollTop.value <= 0) return 0
  return clamp(scrollTopRef.value / maxScrollTop.value, 0, 1) * maxTop
})

function clearScrollIdleTimer(): void {
  if (scrollIdleTimer === undefined) return
  clearTimeout(scrollIdleTimer)
  scrollIdleTimer = undefined
}

function syncTrackHeight(): void {
  trackHeightRef.value = trackEl.value ? trackEl.value.clientHeight : 0
}

function syncMetrics(): void {
  const host = attachedTarget
  if (!host) return
  scrollTopRef.value = host.scrollTop
  clientHeightRef.value = host.clientHeight
  scrollHeightRef.value = host.scrollHeight
  syncTrackHeight()
  host.classList.add('overlay-scroll-host')
  host.classList.toggle('overlay-scroll-active', host.scrollHeight > host.clientHeight + 1)
}

function refreshResizeObservations(): void {
  if (!resizeObserver) return
  resizeObserver.disconnect()
  observedFirstChild = attachedTarget?.firstElementChild ?? null
  if (attachedTarget) {
    resizeObserver.observe(attachedTarget)
    if (observedFirstChild) resizeObserver.observe(observedFirstChild)
  }
  if (trackEl.value) {
    resizeObserver.observe(trackEl.value)
  }
}

function onTargetScroll(): void {
  syncMetrics()
  scrolling.value = true
  clearScrollIdleTimer()
  scrollIdleTimer = setTimeout(() => {
    scrollIdleTimer = undefined
    scrolling.value = false
  }, SCROLL_IDLE_MS)
}

function detach(): void {
  clearScrollIdleTimer()
  dragging.value = false
  activePointerId = undefined
  scrolling.value = false
  resizeObserver?.disconnect()
  resizeObserver = undefined
  mutationObserver?.disconnect()
  mutationObserver = undefined
  observedFirstChild = null
  if (attachedTarget) {
    attachedTarget.removeEventListener('scroll', onTargetScroll)
    attachedTarget.classList.remove('overlay-scroll-host', 'overlay-scroll-active')
    attachedTarget = null
  }
  scrollTopRef.value = 0
  scrollHeightRef.value = 0
  clientHeightRef.value = 0
  trackHeightRef.value = 0
}

function attach(host: HTMLElement): void {
  attachedTarget = host
  host.classList.add('overlay-scroll-host')
  host.addEventListener('scroll', onTargetScroll, { passive: true })
  if (typeof ResizeObserver === 'function') {
    resizeObserver = new ResizeObserver(() => {
      syncMetrics()
    })
  }
  if (typeof MutationObserver === 'function') {
    mutationObserver = new MutationObserver(() => {
      if (attachedTarget && attachedTarget.firstElementChild !== observedFirstChild) {
        refreshResizeObservations()
      }
      syncMetrics()
    })
    mutationObserver.observe(host, { childList: true, subtree: true })
  }
  refreshResizeObservations()
  syncMetrics()
}

function applyThumbTop(pointerY: number, trackHeight: number): void {
  const host = attachedTarget
  if (!host) return
  const currentThumbHeight = thumbHeight.value
  const maxTop = Math.max(0, trackHeight - currentThumbHeight)
  const maxScroll = Math.max(0, host.scrollHeight - host.clientHeight)
  const nextTop = clamp(pointerY - dragGrabOffset, 0, maxTop)
  const progress = maxTop > 0 ? nextTop / maxTop : 0
  host.scrollTop = progress * maxScroll
  syncMetrics()
}

function measureTrack(track: HTMLElement): { top: number; height: number } {
  const rect = track.getBoundingClientRect()
  if (rect.height > 0) return { top: rect.top, height: rect.height }
  return { top: rect.top, height: effectiveTrackHeight.value }
}

function trySetPointerCapture(track: HTMLElement, pointerId: number): void {
  if (!track.setPointerCapture) return
  try {
    track.setPointerCapture(pointerId)
  } catch (error) {
    if (!(error instanceof DOMException && error.name === 'NotFoundError')) throw error
  }
}

function onPointerDown(event: PointerEvent): void {
  if (event.button !== 0 || !attachedTarget || !visible.value) return
  const track = trackEl.value
  if (!track) return
  event.preventDefault()
  trySetPointerCapture(track, event.pointerId)
  dragging.value = true
  activePointerId = event.pointerId

  const { top, height } = measureTrack(track)
  const pointerY = event.clientY - top
  const currentThumbTop = thumbTop.value
  const currentThumbHeight = thumbHeight.value
  const hitThumb =
    (event.target instanceof Node && thumbEl.value?.contains(event.target)) ||
    (pointerY >= currentThumbTop && pointerY <= currentThumbTop + currentThumbHeight)

  if (hitThumb) {
    dragGrabOffset = clamp(pointerY - currentThumbTop, 0, currentThumbHeight)
    return
  }
  dragGrabOffset = currentThumbHeight / 2
  applyThumbTop(pointerY, height)
}

function onPointerMove(event: PointerEvent): void {
  if (!dragging.value || event.pointerId !== activePointerId) return
  const track = trackEl.value
  if (!track) return
  const { top, height } = measureTrack(track)
  applyThumbTop(event.clientY - top, height)
}

function finishDrag(event: PointerEvent): void {
  if (!dragging.value || event.pointerId !== activePointerId) return
  dragging.value = false
  activePointerId = undefined
  const track = trackEl.value
  if (track?.hasPointerCapture?.(event.pointerId)) {
    track.releasePointerCapture?.(event.pointerId)
  }
}

function onLostPointerCapture(event: PointerEvent): void {
  if (!dragging.value) return
  if (activePointerId !== undefined && event.pointerId !== activePointerId) return
  dragging.value = false
  activePointerId = undefined
}

watch(
  () => props.target,
  (next) => {
    const normalized = next ?? null
    if (normalized === attachedTarget) return
    detach()
    if (normalized) attach(normalized)
  },
  { immediate: true, flush: 'post' },
)

watch(trackEl, () => {
  refreshResizeObservations()
  syncTrackHeight()
})

onBeforeUnmount(detach)
</script>

<template>
  <div
    v-if="visible"
    ref="trackEl"
    class="scroll-track"
    :class="{ scrolling, dragging }"
    aria-hidden="true"
    @mousedown.prevent
    @pointerdown="onPointerDown"
    @pointermove="onPointerMove"
    @pointerup="finishDrag"
    @pointercancel="finishDrag"
    @lostpointercapture="onLostPointerCapture"
  >
    <div
      ref="thumbEl"
      class="scroll-thumb"
      :style="{ height: `${thumbHeight}px`, transform: `translateY(${thumbTop}px)` }"
    />
  </div>
</template>

<style scoped>
.scroll-track {
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  z-index: 3;
  width: 28px;
  cursor: pointer;
  touch-action: none;
  user-select: none;
}

@media (pointer: coarse) {
  .scroll-track {
    width: 32px;
  }
}

.scroll-thumb {
  position: absolute;
  top: 0;
  right: 2px;
  width: 4px;
  border-radius: 999px;
  background: var(--scroll-handle);
  opacity: 0.45;
  transition:
    width var(--motion-quick) var(--motion-ease),
    opacity var(--motion-quick) var(--motion-ease),
    background-color var(--motion-quick) var(--motion-ease);
}

.scroll-track:hover .scroll-thumb,
.scroll-track.scrolling .scroll-thumb,
.scroll-track.dragging .scroll-thumb {
  opacity: 0.9;
}

.scroll-track:hover .scroll-thumb,
.scroll-track:active .scroll-thumb,
.scroll-track.dragging .scroll-thumb {
  width: 6px;
}

.scroll-track.dragging .scroll-thumb {
  background: var(--scroll-handle-pressed);
}
</style>
