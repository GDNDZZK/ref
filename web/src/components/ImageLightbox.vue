<script setup lang="ts">
// A picture fitted to the window over a scrim (ImageBlock.qml) with prev/next, zoom, and pan.
import { computed, nextTick, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { clamp } from '../clamp.ts'
import type { ExportImage } from '../composables/imageExport.ts'
import { useImageMenu } from '../composables/useImageMenu.ts'
import { Key } from '../keys.ts'
import { colors } from '../theme/generated/theme.ts'
import AnimatedIcon from './AnimatedIcon.vue'
import Chevron from './Chevron.vue'
import ContextMenu from './ContextMenu.vue'
import Icon from './Icon.vue'
import { LIGHTBOX_MARGIN } from './toolLimits.ts'

export interface LightboxItem {
  url: string
  caption: string
  selectionId?: number
  error?: string
  svgBackdrop?: 'light' | 'dark'
  decodeFailed?: () => void
  exportImage?: ExportImage
}

const MIN_SCALE = 0.25
const MAX_SCALE = 5
const BUTTON_ZOOM_STEP = 0.25
const WHEEL_ZOOM_FACTOR = 1.15
const PINCH_WHEEL_SENSITIVITY = 0.01
const WHEEL_LINE_PX = 16
const WHEEL_PAGE_PX = 400
const CTRL_WHEEL_DELTA_CLAMP = 40
const TOUCHPAD_WHEEL_MAX_STEP_PX = 40
const WHEEL_GESTURE_IDLE_MS = 180
const DOUBLE_CLICK_SCALE = 2
const DRAG_THRESHOLD_PX = 3
const PERCENT = 100
const CHEVRON_SIZE = 18
const DOUBLE_TAP_DELAY_MS = 300
const DOUBLE_TAP_MAX_DIST_PX = 32
const TAP_MAX_MOVE_PX = 10

const props = withDefaults(
  defineProps<{
    open?: boolean
    images?: readonly LightboxItem[]
    index?: number
    url?: string
    caption?: string
  }>(),
  { open: true, images: () => [], index: 0, url: '', caption: '' },
)
const emit = defineEmits<{ close: []; 'update:index': [index: number]; retry: [index: number] }>()

const { t } = useI18n()

const localIndex = ref(props.index)
watch(
  () => props.index,
  (next) => {
    localIndex.value = next
  },
  { flush: 'sync' },
)

const items = computed<readonly LightboxItem[]>(() => {
  if (props.images && props.images.length > 0) return props.images
  return props.url ? [{ url: props.url, caption: props.caption }] : []
})
const currentIndex = computed(() =>
  items.value.length === 0 ? 0 : clamp(localIndex.value, 0, items.value.length - 1),
)
const currentItem = computed(() => items.value[currentIndex.value])
const pictureKey = computed((): string => {
  const item = currentItem.value
  return item?.selectionId !== undefined
    ? JSON.stringify(['selection', item.selectionId, item.url])
    : JSON.stringify(['index', currentIndex.value, item?.url])
})
const hasMultiple = computed(() => items.value.length > 1)
const canPrev = computed(() => currentIndex.value > 0)
const canNext = computed(() => currentIndex.value < items.value.length - 1)

const scale = ref(1)
const panX = ref(0)
const panY = ref(0)
interface TouchPoint {
  x: number
  y: number
}

const stageRef = useTemplateRef<HTMLElement>('stageRef')
const pictureRef = useTemplateRef<HTMLImageElement>('pictureRef')
const pictureReady = ref(false)
const {
  menu: imageMenu,
  errorText: exportError,
  open: openImageMenu,
  close: closeImageMenu,
  cancel: cancelImageMenu,
} = useImageMenu()
const dragging = ref(false)
const pinching = ref(false)
const wheelPanning = ref(false)
interface TapRecord {
  time: number
  x: number
  y: number
}
let dragPointerId: number | undefined
let dragStartX = 0
let dragStartY = 0
let startPanX = 0
let startPanY = 0
let didDrag = false
const activeTouchPointers = new Map<number, TouchPoint>()
let pinchStartDistance = 0
let pinchStartMidpoint: TouchPoint = { x: 0, y: 0 }
let pinchStartScale = 1
let pinchStartPanX = 0
let pinchStartPanY = 0
let tapPointerId: number | undefined
let tapStartX = 0
let tapStartY = 0
let tapMoved = false
let lastTap: TapRecord | undefined
let lastHandledPointerEvent: Event | undefined
let suppressScrimClick = false
let suppressTimer: ReturnType<typeof setTimeout> | undefined
let wheelGestureMode: 'pan' | 'zoom' | undefined
let wheelGestureTimer: ReturnType<typeof setTimeout> | undefined

const zoomPercent = computed(() => Math.round(scale.value * PERCENT))
const pictureStyle = computed(() => ({
  transform: `translate3d(${panX.value}px, ${panY.value}px, 0) scale(${scale.value})`,
}))

function clearSuppressTimer(): void {
  if (suppressTimer === undefined) return
  clearTimeout(suppressTimer)
  suppressTimer = undefined
}

function scheduleSuppressScrimClick(): void {
  clearSuppressTimer()
  suppressScrimClick = true
  suppressTimer = setTimeout(() => {
    suppressTimer = undefined
    suppressScrimClick = false
  }, 0)
}

function stopDragging(): void {
  dragging.value = false
  dragPointerId = undefined
  didDrag = false
}

function clearWheelGesture(): void {
  if (wheelGestureTimer !== undefined) {
    clearTimeout(wheelGestureTimer)
    wheelGestureTimer = undefined
  }
  wheelGestureMode = undefined
  wheelPanning.value = false
}

function resetView(): void {
  scale.value = 1
  panX.value = 0
  panY.value = 0
  stopDragging()
  pinching.value = false
  clearWheelGesture()
  pinchStartDistance = 0
  activeTouchPointers.clear()
  tapPointerId = undefined
  tapMoved = false
  lastTap = undefined
}

function setScale(next: number): void {
  const clamped = clamp(Math.round(next * PERCENT) / PERCENT, MIN_SCALE, MAX_SCALE)
  scale.value = clamped
  if (clamped <= 1) {
    panX.value = 0
    panY.value = 0
  }
}

function zoomIn(): void {
  setScale(scale.value + BUTTON_ZOOM_STEP)
}

function zoomOut(): void {
  setScale(scale.value - BUTTON_ZOOM_STEP)
}

function toggleDoubleClickZoom(): void {
  if (scale.value === 1) setScale(DOUBLE_CLICK_SCALE)
  else resetView()
}

function goPrev(): void {
  if (!canPrev.value) return
  const next = currentIndex.value - 1
  localIndex.value = next
  emit('update:index', next)
}

function goNext(): void {
  if (!canNext.value) return
  const next = currentIndex.value + 1
  localIndex.value = next
  emit('update:index', next)
}

function normalizeWheelDelta(delta: number, deltaMode: number): number {
  if (deltaMode === WheelEvent.DOM_DELTA_LINE) {
    return delta * WHEEL_LINE_PX
  }
  if (deltaMode === WheelEvent.DOM_DELTA_PAGE) {
    return delta * WHEEL_PAGE_PX
  }
  return delta
}

function onWheel(event: WheelEvent): void {
  event.preventDefault()
  event.stopPropagation()
  if (event.ctrlKey || event.metaKey) {
    clearWheelGesture()
    if (event.deltaY === 0) return
    const clampedDelta = clamp(
      normalizeWheelDelta(event.deltaY, event.deltaMode),
      -CTRL_WHEEL_DELTA_CLAMP,
      CTRL_WHEEL_DELTA_CLAMP,
    )
    setScale(scale.value * Math.exp(-clampedDelta * PINCH_WHEEL_SENSITIVITY))
    return
  }

  const dx = normalizeWheelDelta(event.deltaX, event.deltaMode)
  const dy = normalizeWheelDelta(event.deltaY, event.deltaMode)
  if (dx === 0 && dy === 0) return

  const isPixelMode = event.deltaMode === WheelEvent.DOM_DELTA_PIXEL
  const hasHorizontal = event.deltaX !== 0
  const isFractional = !Number.isInteger(event.deltaX) || !Number.isInteger(event.deltaY)
  const isFinePixelStep = isPixelMode && Math.abs(event.deltaY) < TOUCHPAD_WHEEL_MAX_STEP_PX
  const nextMode: 'pan' | 'zoom' =
    hasHorizontal || wheelGestureMode === 'pan' || (isPixelMode && (isFinePixelStep || isFractional))
      ? 'pan'
      : 'zoom'

  wheelGestureMode = nextMode
  if (wheelGestureTimer !== undefined) clearTimeout(wheelGestureTimer)
  wheelGestureTimer = setTimeout(() => {
    wheelGestureTimer = undefined
    wheelGestureMode = undefined
    wheelPanning.value = false
  }, WHEEL_GESTURE_IDLE_MS)

  if (nextMode === 'pan') {
    if (scale.value > 1) {
      wheelPanning.value = true
      panX.value -= dx
      panY.value -= dy
    }
    return
  }

  wheelPanning.value = false
  if (dy === 0) return
  const next = dy < 0 ? scale.value * WHEEL_ZOOM_FACTOR : scale.value / WHEEL_ZOOM_FACTOR
  setScale(next)
}

function isIgnorablePointerCaptureError(error: unknown): boolean {
  return (
    error instanceof DOMException && (error.name === 'NotFoundError' || error.name === 'InvalidStateError')
  )
}

function trySetPointerCapture(target: HTMLElement | null, pointerId: number): void {
  if (!target?.setPointerCapture) return
  try {
    target.setPointerCapture(pointerId)
  } catch (error) {
    if (!isIgnorablePointerCaptureError(error)) throw error
  }
}

function tryReleasePointerCapture(target: HTMLElement | null, pointerId: number): void {
  if (!target?.hasPointerCapture?.(pointerId)) return
  try {
    target.releasePointerCapture(pointerId)
  } catch (error) {
    if (!isIgnorablePointerCaptureError(error)) throw error
  }
}

function getPinchPoints(): [TouchPoint, TouchPoint] | undefined {
  const iter = activeTouchPointers.values()
  const first = iter.next().value
  const second = iter.next().value
  if (!first || !second) return undefined
  return [first, second]
}

function pinchGeometry(a: TouchPoint, b: TouchPoint): { distance: number; midpoint: TouchPoint } {
  return {
    distance: Math.hypot(b.x - a.x, b.y - a.y),
    midpoint: { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 },
  }
}

function claimPointerEvent(event: Event): boolean {
  if (event === lastHandledPointerEvent) return false
  lastHandledPointerEvent = event
  return true
}

function startDragging(pointerId: number, clientX: number, clientY: number, initialDidDrag = false): void {
  dragging.value = true
  dragPointerId = pointerId
  dragStartX = clientX
  dragStartY = clientY
  startPanX = panX.value
  startPanY = panY.value
  didDrag = initialDidDrag
}

function beginPinch(): void {
  stopDragging()
  tapPointerId = undefined
  tapMoved = false
  lastTap = undefined
  const points = getPinchPoints()
  if (!points) return
  const { distance, midpoint } = pinchGeometry(points[0], points[1])
  pinchStartDistance = distance
  pinchStartMidpoint = midpoint
  pinchStartScale = scale.value
  pinchStartPanX = panX.value
  pinchStartPanY = panY.value
  pinching.value = true
}

function handlePointerDown(event: PointerEvent): void {
  if (!claimPointerEvent(event)) return
  const captureHost = stageRef.value ?? (event.currentTarget as HTMLElement | null)

  if (event.pointerType === 'touch') {
    trySetPointerCapture(captureHost, event.pointerId)
    activeTouchPointers.set(event.pointerId, { x: event.clientX, y: event.clientY })
    if (activeTouchPointers.size === 1) {
      tapPointerId = event.pointerId
      tapStartX = event.clientX
      tapStartY = event.clientY
      tapMoved = false
      if (scale.value > 1) {
        startDragging(event.pointerId, event.clientX, event.clientY)
      }
      return
    }
    if (activeTouchPointers.size === 2) {
      beginPinch()
    }
    return
  }

  if (event.button !== 0 || scale.value <= 1 || pinching.value || dragging.value) return
  event.preventDefault()
  startDragging(event.pointerId, event.clientX, event.clientY)
  trySetPointerCapture(captureHost, event.pointerId)
}

function handlePointerMove(event: PointerEvent): void {
  if (!claimPointerEvent(event)) return

  if (event.pointerType === 'touch') {
    if (!activeTouchPointers.has(event.pointerId)) return
    activeTouchPointers.set(event.pointerId, { x: event.clientX, y: event.clientY })
    if (activeTouchPointers.size >= 2) {
      const points = getPinchPoints()
      if (!points) return
      const { distance, midpoint } = pinchGeometry(points[0], points[1])
      if (pinchStartDistance <= 0) {
        pinchStartDistance = distance
        pinchStartMidpoint = midpoint
        pinchStartScale = scale.value
        pinchStartPanX = panX.value
        pinchStartPanY = panY.value
        return
      }
      setScale(pinchStartScale * (distance / pinchStartDistance))
      if (scale.value > 1) {
        panX.value = pinchStartPanX + (midpoint.x - pinchStartMidpoint.x)
        panY.value = pinchStartPanY + (midpoint.y - pinchStartMidpoint.y)
      }
      return
    }
    if (tapPointerId === event.pointerId) {
      if (Math.hypot(event.clientX - tapStartX, event.clientY - tapStartY) > TAP_MAX_MOVE_PX) {
        tapMoved = true
      }
    }
    if (dragging.value && event.pointerId === dragPointerId) {
      const dx = event.clientX - dragStartX
      const dy = event.clientY - dragStartY
      if (Math.hypot(dx, dy) > DRAG_THRESHOLD_PX) didDrag = true
      panX.value = startPanX + dx
      panY.value = startPanY + dy
    }
    return
  }

  if (!dragging.value || event.pointerId !== dragPointerId) return
  const dx = event.clientX - dragStartX
  const dy = event.clientY - dragStartY
  if (Math.hypot(dx, dy) > DRAG_THRESHOLD_PX) didDrag = true
  panX.value = startPanX + dx
  panY.value = startPanY + dy
}

function handlePointerEnd(event: PointerEvent): void {
  if (!claimPointerEvent(event)) return
  const captureHost = stageRef.value ?? (event.currentTarget as HTMLElement | null)
  const isTouchCleanup = event.pointerType === 'touch' || activeTouchPointers.has(event.pointerId)

  if (isTouchCleanup) {
    tryReleasePointerCapture(captureHost, event.pointerId)
    const removed = activeTouchPointers.delete(event.pointerId)
    if (!removed && !(dragging.value && event.pointerId === dragPointerId)) return

    if (pinching.value && activeTouchPointers.size < 2) {
      pinching.value = false
      pinchStartDistance = 0
      scheduleSuppressScrimClick()
      if (activeTouchPointers.size === 1 && scale.value > 1) {
        const remaining = activeTouchPointers.entries().next().value
        if (remaining) {
          startDragging(remaining[0], remaining[1].x, remaining[1].y, true)
        }
      }
      return
    }

    const hadDrag = dragging.value && event.pointerId === dragPointerId && didDrag
    if (dragging.value && event.pointerId === dragPointerId) {
      if (didDrag) scheduleSuppressScrimClick()
      stopDragging()
    }

    const isQuickTap =
      event.type === 'pointerup' &&
      tapPointerId === event.pointerId &&
      !tapMoved &&
      !hadDrag &&
      activeTouchPointers.size === 0
    if (tapPointerId === event.pointerId) {
      tapPointerId = undefined
      tapMoved = false
    }
    if (isQuickTap) {
      const now = Date.now()
      const isDoubleTap =
        lastTap !== undefined &&
        now - lastTap.time <= DOUBLE_TAP_DELAY_MS &&
        Math.hypot(event.clientX - lastTap.x, event.clientY - lastTap.y) <= DOUBLE_TAP_MAX_DIST_PX
      if (isDoubleTap) {
        lastTap = undefined
        toggleDoubleClickZoom()
        scheduleSuppressScrimClick()
      } else {
        lastTap = { time: now, x: event.clientX, y: event.clientY }
      }
    }
    return
  }

  if (!dragging.value || event.pointerId !== dragPointerId) return
  tryReleasePointerCapture(captureHost, event.pointerId)
  if (didDrag) {
    scheduleSuppressScrimClick()
  }
  stopDragging()
}

function onScrimClick(): void {
  if (suppressScrimClick) {
    clearSuppressTimer()
    suppressScrimClick = false
    return
  }
  emit('close')
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === Key.Escape) {
    event.stopPropagation()
    event.preventDefault()
    if (imageMenu.value) {
      event.stopImmediatePropagation()
      closeImageMenu()
      return
    }
    emit('close')
    return
  }
  if (event.ctrlKey || event.metaKey || event.altKey) return
  switch (event.key) {
    case Key.ArrowLeft:
      event.stopPropagation()
      event.preventDefault()
      goPrev()
      return
    case Key.ArrowRight:
      event.stopPropagation()
      event.preventDefault()
      goNext()
      return
    case '+':
    case '=':
      event.stopPropagation()
      event.preventDefault()
      zoomIn()
      return
    case '-':
    case '_':
      event.stopPropagation()
      event.preventDefault()
      zoomOut()
      return
    case '0':
      event.stopPropagation()
      event.preventDefault()
      resetView()
  }
}

watch([() => props.open, pictureKey], () => {
  pictureReady.value = false
  cancelImageMenu()
  resetView()
})

function matchesPictureUrl(image: HTMLImageElement, url: string): boolean {
  return image.getAttribute('src') === url || image.src === url
}

function isPictureReady(image: HTMLImageElement | null, url: string): boolean {
  if (!image || !image.isConnected || !matchesPictureUrl(image, url)) return false
  if (pictureReady.value) return true
  return image.complete && image.naturalWidth > 0
}

function onPictureLoad(event: Event): void {
  const image = event.target as HTMLImageElement
  const url = currentItem.value?.url
  if (url && image.isConnected && matchesPictureUrl(image, url)) {
    pictureReady.value = true
  }
}

function decodeFailed(event: Event): void {
  const image = event.target as HTMLImageElement
  const url = currentItem.value?.url
  if (url && image.isConnected && matchesPictureUrl(image, url)) {
    pictureReady.value = false
    cancelImageMenu()
    currentItem.value?.decodeFailed?.()
  }
}

function onImageMenu(event: MouseEvent): void {
  const item = currentItem.value
  if (!props.open || !item || !item.url || !item.exportImage) return
  const target = event.currentTarget as HTMLImageElement | null
  if (!isPictureReady(target, item.url)) return
  const capturedKey = pictureKey.value
  const capturedUrl = item.url
  const capturedExport = item.exportImage
  openImageMenu(
    event,
    capturedExport,
    () =>
      props.open &&
      pictureKey.value === capturedKey &&
      currentItem.value?.url === capturedUrl &&
      currentItem.value?.exportImage === capturedExport &&
      isPictureReady(pictureRef.value, capturedUrl),
  )
}

const closeButton = useTemplateRef<HTMLButtonElement>('closeButton')
let returnFocus: HTMLElement | undefined

function restoreFocus(): void {
  if (returnFocus?.isConnected) returnFocus.focus({ preventScroll: true })
  returnFocus = undefined
}

// Capture phase: the composer and the permission keys must not see these shortcuts while open.
watch(
  () => props.open && currentItem.value !== undefined,
  (isOpen) => {
    if (isOpen) {
      if (document.activeElement instanceof HTMLElement) returnFocus = document.activeElement
      window.addEventListener('keydown', onKeydown, true)
      void nextTick(() => closeButton.value?.focus({ preventScroll: true }))
    } else {
      window.removeEventListener('keydown', onKeydown, true)
      restoreFocus()
    }
  },
  { immediate: true },
)

onBeforeUnmount(() => {
  cancelImageMenu()
  restoreFocus()
  clearSuppressTimer()
  clearWheelGesture()
  activeTouchPointers.clear()
  lastHandledPointerEvent = undefined
  window.removeEventListener('keydown', onKeydown, true)
})
</script>

<template>
  <Teleport to="body">
    <Transition name="lightbox" appear>
      <div
        v-if="open && currentItem"
        class="scrim"
        :style="{
          '--margin': `${LIGHTBOX_MARGIN}px`,
          '--svg-backdrop-light': colors.light.background,
          '--svg-backdrop-dark': colors.dark.background,
        }"
        role="dialog"
        @click.self="onScrimClick"
        @wheel="onWheel"
      >
        <div class="toolbar" @click.stop>
          <span v-if="hasMultiple" class="counter">{{ currentIndex + 1 }} / {{ items.length }}</span>
          <button
            type="button"
            class="tool-btn zoom-out"
            :disabled="scale <= MIN_SCALE"
            :aria-label="t('tool.zoomOut')"
            :title="t('tool.zoomOut')"
            @click="zoomOut"
          >
            <AnimatedIcon name="minus" :size="16" />
          </button>
          <button
            type="button"
            class="tool-btn zoom-reset"
            :aria-label="t('tool.zoomReset')"
            :title="t('tool.zoomReset')"
            @click="resetView"
          >
            {{ zoomPercent }}%
          </button>
          <button
            type="button"
            class="tool-btn zoom-in"
            :disabled="scale >= MAX_SCALE"
            :aria-label="t('tool.zoomIn')"
            :title="t('tool.zoomIn')"
            @click="zoomIn"
          >
            <AnimatedIcon name="plus" :size="16" />
          </button>
        </div>

        <button
          ref="closeButton"
          type="button"
          class="close"
          :aria-label="t('tool.closeImage')"
          @click.stop="emit('close')"
        >
          <AnimatedIcon name="close" />
        </button>

        <button
          v-if="hasMultiple"
          type="button"
          class="nav prev"
          :disabled="!canPrev"
          :aria-label="t('tool.previousImage')"
          :title="t('tool.previousImage')"
          @click.stop="goPrev"
        >
          <Chevron :size="CHEVRON_SIZE" class="prev-chevron" />
        </button>

        <button
          v-if="hasMultiple"
          type="button"
          class="nav next"
          :disabled="!canNext"
          :aria-label="t('tool.nextImage')"
          :title="t('tool.nextImage')"
          @click.stop="goNext"
        >
          <Chevron :size="CHEVRON_SIZE" />
        </button>

        <figure class="figure" @click.self="onScrimClick">
          <div
            ref="stageRef"
            class="stage"
            @click.self="onScrimClick"
            @pointerdown="handlePointerDown"
            @pointermove="handlePointerMove"
            @pointerup="handlePointerEnd"
            @pointercancel="handlePointerEnd"
            @lostpointercapture="handlePointerEnd"
          >
            <img
              v-if="currentItem.url"
              :key="pictureKey"
              ref="pictureRef"
              class="picture"
              :class="{
                zoomed: scale > 1,
                dragging,
                pinching,
                'wheel-panning': wheelPanning,
                'svg-backdrop-light': currentItem.svgBackdrop === 'light',
                'svg-backdrop-dark': currentItem.svgBackdrop === 'dark',
              }"
              :src="currentItem.url"
              :alt="currentItem.caption"
              draggable="false"
              :style="pictureStyle"
              @load="onPictureLoad"
              @error="decodeFailed"
              @contextmenu="onImageMenu"
              @dblclick.stop="toggleDoubleClickZoom"
              @pointerdown="handlePointerDown"
              @pointermove="handlePointerMove"
              @pointerup="handlePointerEnd"
              @pointercancel="handlePointerEnd"
              @lostpointercapture="handlePointerEnd"
            />
            <div v-else-if="currentItem.error" class="preview-error" role="status" @pointerdown.stop>
              {{ currentItem.error }}
              <button type="button" @click.stop="emit('retry', currentIndex)">
                {{ t('chat.preview.retry') }}
              </button>
            </div>
            <div v-else class="loading-placeholder" role="status" :aria-label="t('chat.preview.loading')">
              <Icon icon="image-20" />
            </div>
          </div>
          <figcaption v-if="currentItem.caption" class="caption">{{ currentItem.caption }}</figcaption>
        </figure>
        <div v-if="exportError" class="export-error" role="status" @click.stop>
          {{ exportError }}
        </div>
      </div>
    </Transition>
  </Teleport>
  <ContextMenu
    v-if="imageMenu"
    :x="imageMenu.x"
    :y="imageMenu.y"
    :items="imageMenu.items"
    over-lightbox
    @close="closeImageMenu"
  />
</template>

<style scoped>
.scrim {
  position: fixed;
  inset: 0;
  z-index: 100;
  display: grid;
  place-items: center;
  background: rgb(0 0 0 / 0.72);
  overscroll-behavior: contain;
  touch-action: none;
  overflow: hidden;
}

.toolbar {
  position: absolute;
  top: 14px;
  left: 50%;
  z-index: 2;
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 4px 6px;
  border-radius: 999px;
  background: rgb(0 0 0 / 0.56);
  box-shadow: inset 0 0 0 1px rgb(255 255 255 / 0.14);
  color: white;
  transform: translateX(-50%);
  user-select: none;
}

.counter {
  padding: 0 8px 0 6px;
  border-right: 1px solid rgb(255 255 255 / 0.16);
  margin-right: 2px;
  color: rgb(255 255 255 / 0.85);
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
}

.tool-btn {
  display: grid;
  place-items: center;
  min-width: 28px;
  height: 26px;
  padding: 0 6px;
  border-radius: 999px;
  color: white;
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.tool-btn:hover:not(:disabled) {
  background: rgb(255 255 255 / 0.16);
}

.tool-btn:disabled {
  opacity: 0.35;
  cursor: default;
}

.nav {
  position: absolute;
  top: 50%;
  z-index: 2;
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
  border-radius: 50%;
  background: rgb(255 255 255 / 0.14);
  color: white;
  transform: translateY(-50%);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    opacity var(--motion-quick) var(--motion-ease);
}

.nav:hover:not(:disabled) {
  background: rgb(255 255 255 / 0.24);
}

.nav:disabled {
  opacity: 0.28;
  cursor: default;
}

.nav.prev {
  left: 16px;
}

.nav.next {
  right: 16px;
}

.prev-chevron {
  rotate: 180deg;
}

.figure {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  width: 100%;
  height: 100%;
  padding: var(--margin) 0;
  margin: 0;
  touch-action: none;
}

.stage {
  display: grid;
  place-items: center;
  flex: 1 1 auto;
  width: 100%;
  min-width: 0;
  min-height: 0;
  padding: 0 var(--margin);
  overflow: visible;
  touch-action: none;
}

.picture {
  min-height: 0;
  max-width: 100%;
  object-fit: contain;
  /* leaves room for the caption and top toolbar */
  max-height: calc(100vh - 2 * var(--margin) - 28px);
  cursor: zoom-in;
  user-select: none;
  touch-action: none;
  transform-origin: center center;
  -webkit-touch-callout: none;
  -webkit-user-drag: none;
  transition: transform var(--motion-quick) var(--motion-ease);
}

@media (max-width: 600px) {
  .stage {
    padding: 0 12px;
  }
}

.picture.zoomed {
  cursor: grab;
}

.picture.dragging {
  cursor: grabbing;
  transition: none;
}

.picture.pinching,
.picture.wheel-panning {
  transition: none;
}

.picture.svg-backdrop-light {
  background: var(--svg-backdrop-light);
}

.picture.svg-backdrop-dark {
  background: var(--svg-backdrop-dark);
}

.preview-error {
  color: white;
}

.preview-error button {
  color: inherit;
  cursor: pointer;
  text-decoration: underline;
}

.loading-placeholder {
  display: grid;
  place-items: center;
  width: 96px;
  height: 96px;
  border-radius: var(--radius);
  background: rgb(255 255 255 / 0.08);
  color: rgb(255 255 255 / 0.7);
}

.caption {
  position: absolute;
  bottom: 14px;
  left: 50%;
  z-index: 2;
  max-width: calc(100vw - 48px);
  padding: 4px 12px;
  border-radius: 999px;
  background: rgb(0 0 0 / 0.56);
  color: rgb(255 255 255 / 0.9);
  font-size: var(--small-font-size);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  transform: translateX(-50%);
  pointer-events: none;
}

.export-error {
  position: absolute;
  top: 56px;
  left: 50%;
  z-index: 3;
  max-width: calc(100vw - 48px);
  padding: 6px 12px;
  border-radius: var(--radius);
  background: var(--surface);
  box-shadow:
    inset 0 0 0 1px var(--danger-text),
    0 6px 20px #0000002e;
  color: var(--danger-text);
  font-size: var(--small-font-size);
  transform: translateX(-50%);
}

.close {
  position: absolute;
  top: 14px;
  right: 14px;
  z-index: 2;
  display: grid;
  place-items: center;
  width: 34px;
  height: 34px;
  border-radius: 50%;
  background: rgb(255 255 255 / 0.14);
  color: white;
}

.close:hover {
  background: rgb(255 255 255 / 0.24);
}

.lightbox-enter-active {
  transition: opacity var(--motion-standard) var(--motion-ease);
}

.lightbox-leave-active {
  transition: opacity var(--motion-quick) var(--motion-exit-ease);
}

.lightbox-enter-active .figure {
  transition: scale var(--motion-standard) var(--motion-ease);
}

.lightbox-leave-active .figure {
  transition: scale var(--motion-quick) var(--motion-exit-ease);
}

.lightbox-enter-from,
.lightbox-leave-to {
  opacity: 0;
}

.lightbox-enter-from .figure,
.lightbox-leave-to .figure {
  scale: 0.96;
}
</style>
