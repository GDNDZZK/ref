<script setup lang="ts">
// The conversation, centered in a reading column (ChatView.qml).
//
// Renders a continuous real window of messages with top/bottom pagination, anchor preservation,
// and a right-side message scrubber.
import {
  computed,
  inject,
  nextTick,
  onBeforeUnmount,
  onMounted,
  provide,
  ref,
  shallowRef,
  useTemplateRef,
  watch,
} from 'vue'
import { useI18n } from 'vue-i18n'
import { clamp } from '../clamp.ts'
import { chatScrollKey } from '../composables/chatScroll.ts'
import { paneVisibleKey } from '../composables/chatSessionContext.ts'
import type { ExportImage } from '../composables/imageExport.ts'
import { imageCaption, imageLightboxKey, previewErrorKey } from '../composables/imageLightboxContext.ts'
import { Key } from '../keys.ts'
import type { Block, ImageRef } from '../model/blocks.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { findLeaving, prependedCount, withLeaving } from '../model/rowDiff.ts'
import type { LeavingRow } from '../model/rowDiff.ts'
import { scrollArrived, scrollStep } from '../motion/chase.ts'
import { cssEasing } from '../motion/cssEasing.ts'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'
import { useFrame } from '../motion/useFrame.ts'
import { RefError } from '../net/connection.ts'
import { motion } from '../theme/generated/motion.ts'
import AnimatedIcon from './AnimatedIcon.vue'
import BlockView from './BlockView.vue'
import CompactionStreamBlock from './CompactionStreamBlock.vue'
import ImageLightbox from './ImageLightbox.vue'
import type { LightboxItem } from './ImageLightbox.vue'
import OlderMessages from './OlderMessages.vue'
import StatusDot from './StatusDot.vue'
import { OLDER_TRIGGER_DISTANCE } from './toolLimits.ts'

const props = defineProps<{ session: ChatSession }>()
const blocks = computed(() => props.session.blocks)
const generation = computed(() => props.session.generation) // changes when the history is loaded or jumped
const following = defineModel<boolean>('following', { default: true })
const emit = defineEmits<{ errorOutOfSight: []; bottomSeq: [seq: number] }>()

const { t } = useI18n()

const GESTURE_IDLE_MS = 150 // without scrolling, a user gesture has ended
const AT_END_TOLERANCE = 1 // px
const THUMB_MIN_HEIGHT = 24
const TOOLTIP_HEIGHT = 26
const NOMINAL_MESSAGE_HEIGHT = 120
const UNDO_SCROLL_EPSILON = 1 // px
const UNDO_REVEAL_OFFSET_PX = 8
const UNDO_REVEAL_START_OPACITY = 0.25
const hoveredMessageId = ref('')
const scroller = useTemplateRef<HTMLElement>('scroller')
const rows = useTemplateRef<HTMLElement>('rows')
const scrubberTrack = useTemplateRef<HTMLElement>('scrubberTrack')
const pageVisible = ref(!document.hidden)
const paneVisible = inject(paneVisibleKey, ref(true))

// --- Position & scrubber metrics.
const windowedProgress = ref(1)
const scrollTopRef = ref(0)
const scrollHeightRef = ref(0)
const clientHeightRef = ref(0)
const trackHeightRef = ref(0)
const renderedLoadedStart = ref(props.session.loadedStart ?? 0)
const renderedLoadedEnd = ref(props.session.loadedEnd ?? 0)
const renderedTotalMessages = ref(props.session.totalMessages ?? 0)
const renderedHasOlder = ref(Boolean(props.session.hasOlder))
const renderedHasNewer = ref(Boolean(props.session.hasNewer))
let lastEmittedBottomSeq = -1
let lastScrollTop = 0

const frozenScrubber = ref<{ progress: number; thumbHeight: number } | undefined>(undefined)
let anchorPending = false
let transitionSerial = 0
let activeJumpFreezeId = 0
let jumpFreezeSerial = 0

const totalMessages = computed(() => renderedTotalMessages.value)
const isFullyLoaded = computed(
  () => renderedLoadedStart.value === 0 && renderedLoadedEnd.value === totalMessages.value,
)
const maxScrollTop = computed(() => Math.max(0, scrollHeightRef.value - clientHeightRef.value))
const canLiveScrollScrubber = computed(
  () => isFullyLoaded.value && !renderedHasOlder.value && !renderedHasNewer.value,
)
const showScrubber = computed(
  () =>
    totalMessages.value > 0 && (maxScrollTop.value > 0 || renderedHasOlder.value || renderedHasNewer.value),
)

const scrubberDragging = ref(false)
const dragProgress = ref(0)
const dragTargetSeq = ref(0)
let scrubberPointerId: number | undefined

const liveScrubberProgress = computed(() => {
  const total = totalMessages.value
  if (total <= 0) return 0
  if (isFullyLoaded.value) {
    return maxScrollTop.value > 0 ? clamp(scrollTopRef.value / maxScrollTop.value, 0, 1) : 1
  }
  if (following.value && !renderedHasNewer.value) return 1
  return windowedProgress.value
})

const scrubberProgress = computed(() => {
  if (scrubberDragging.value) return dragProgress.value
  if (frozenScrubber.value) return frozenScrubber.value.progress
  return liveScrubberProgress.value
})

const effectiveTrackHeight = computed(() => {
  if (trackHeightRef.value > 0) return trackHeightRef.value
  return Math.max(0, clientHeightRef.value - 8)
})

const liveThumbHeight = computed(() => {
  const track = effectiveTrackHeight.value
  if (track <= 0) return THUMB_MIN_HEIGHT
  let ratio = 1
  if (isFullyLoaded.value) {
    ratio = scrollHeightRef.value > 0 ? clientHeightRef.value / scrollHeightRef.value : 1
  } else if (totalMessages.value > 0) {
    const estimatedVisible = Math.max(1, clientHeightRef.value / NOMINAL_MESSAGE_HEIGHT)
    ratio = estimatedVisible / totalMessages.value
  }
  return clamp(Math.round(track * ratio), THUMB_MIN_HEIGHT, Math.max(THUMB_MIN_HEIGHT, track * 0.5))
})

const thumbHeight = computed(() => frozenScrubber.value?.thumbHeight ?? liveThumbHeight.value)
const thumbTop = computed(() => {
  const maxTop = Math.max(0, effectiveTrackHeight.value - thumbHeight.value)
  return scrubberProgress.value * maxTop
})

const tooltipTop = computed(() => {
  const maxTooltip = Math.max(0, effectiveTrackHeight.value - TOOLTIP_HEIGHT)
  const centered = thumbTop.value + (thumbHeight.value - TOOLTIP_HEIGHT) / 2
  return clamp(centered, 0, maxTooltip)
})

function emitBottomSeq(seq: number): void {
  if (seq === lastEmittedBottomSeq) return
  lastEmittedBottomSeq = seq
  emit('bottomSeq', seq)
}

function syncViewportMetrics(): void {
  const view = scroller.value
  if (view) {
    scrollTopRef.value = view.scrollTop
    clientHeightRef.value = view.clientHeight
    scrollHeightRef.value = view.scrollHeight
  }
  if (scrubberTrack.value) {
    trackHeightRef.value = scrubberTrack.value.clientHeight
  }
}

function isScrubberFrozen(): boolean {
  return anchorPending || activeJumpFreezeId !== 0
}

function freezeScrubber(progressOverride?: number): void {
  suspendPositionMeasure()
  if (progressOverride !== undefined) {
    frozenScrubber.value = { progress: progressOverride, thumbHeight: liveThumbHeight.value }
    return
  }
  if (!frozenScrubber.value) {
    frozenScrubber.value = {
      progress: liveScrubberProgress.value,
      thumbHeight: liveThumbHeight.value,
    }
  }
}

function tryUnfreezeScrubber(): void {
  if (isScrubberFrozen()) return
  frozenScrubber.value = undefined
  if (positionPending) updatePosition()
}

function finishTransition(serial: number): void {
  if (serial === transitionSerial) {
    anchorPending = false
    tryUnfreezeScrubber()
  }
  if (!isScrubberFrozen()) syncRenderedWindow()
  updatePosition()
}

let metadataSyncFrame = 0
function cancelMetadataSync(): void {
  if (metadataSyncFrame === 0) return
  cancelAnimationFrame(metadataSyncFrame)
  metadataSyncFrame = 0
}

function syncRenderedWindow(): void {
  renderedLoadedStart.value = props.session.loadedStart ?? 0
  renderedLoadedEnd.value = props.session.loadedEnd ?? 0
  renderedTotalMessages.value = props.session.totalMessages ?? 0
  renderedHasOlder.value = Boolean(props.session.hasOlder)
  renderedHasNewer.value = Boolean(props.session.hasNewer)
}

interface MessageSpan {
  seq: number
  top: number
  bottom: number
}

function messageCoordAt(orderedSpans: readonly MessageSpan[], y: number): number {
  if (orderedSpans.length === 0) return 0
  const first = orderedSpans[0]!
  if (y <= first.top) return first.seq
  const last = orderedSpans[orderedSpans.length - 1]!
  if (y >= last.bottom) return last.seq + 1
  for (const span of orderedSpans) {
    if (y >= span.top && y <= span.bottom) {
      return span.seq + clamp((y - span.top) / Math.max(1, span.bottom - span.top), 0, 1)
    }
    if (y < span.top) return span.seq
  }
  return last.seq + 1
}

let unmounted = false
let positionFrame = 0
let positionPending = false

function isPositionSuspended(): boolean {
  return (
    unmounted ||
    document.hidden ||
    !pageVisible.value ||
    !paneVisible.value ||
    isScrubberFrozen() ||
    undoTransitioning
  )
}

function cancelPositionMeasure(): void {
  if (positionFrame === 0) return
  cancelAnimationFrame(positionFrame)
  positionFrame = 0
}

function suspendPositionMeasure(): void {
  if (positionFrame === 0) return
  cancelPositionMeasure()
  if (!unmounted) positionPending = true
}

function measurePosition(): void {
  if (isPositionSuspended()) return
  const view = scroller.value
  const container = rows.value
  const track = scrubberTrack.value

  // Batch layout reads before writing reactive position metrics.
  const nextScrollTop = view?.scrollTop
  const nextClientHeight = view?.clientHeight
  const nextScrollHeight = view?.scrollHeight
  const nextTrackHeight = track?.clientHeight
  const total = totalMessages.value
  const fallback = total > 0 ? Math.min(total, renderedLoadedEnd.value || total) : 0
  const viewRect = total > 0 && view && container ? view.getBoundingClientRect() : undefined
  const spans = new Map<number, { top: number; bottom: number }>()
  if (viewRect && viewRect.bottom > viewRect.top && container) {
    for (const el of container.querySelectorAll<HTMLElement>('[data-seq]:not([data-leaving])')) {
      const seq = Number(el.dataset.seq)
      if (!Number.isInteger(seq) || seq < 0) continue
      const rect = el.getBoundingClientRect()
      const existing = spans.get(seq)
      if (!existing) spans.set(seq, { top: rect.top, bottom: rect.bottom })
      else {
        existing.top = Math.min(existing.top, rect.top)
        existing.bottom = Math.max(existing.bottom, rect.bottom)
      }
    }
  }

  if (nextScrollTop !== undefined && nextClientHeight !== undefined && nextScrollHeight !== undefined) {
    scrollTopRef.value = nextScrollTop
    clientHeightRef.value = nextClientHeight
    scrollHeightRef.value = nextScrollHeight
  }
  if (nextTrackHeight !== undefined) {
    trackHeightRef.value = nextTrackHeight
  }

  if (total <= 0) {
    windowedProgress.value = 0
    emitBottomSeq(0)
    return
  }
  if (!viewRect || viewRect.bottom <= viewRect.top || spans.size === 0) {
    windowedProgress.value = clamp(fallback / total, 0, 1)
    emitBottomSeq(fallback)
    return
  }

  const orderedSpans: MessageSpan[] = [...spans.entries()]
    .sort(([a], [b]) => a - b)
    .map(([seq, span]) => ({ seq, top: span.top, bottom: span.bottom }))

  const posTop = messageCoordAt(orderedSpans, viewRect.top)
  const posBot = messageCoordAt(orderedSpans, viewRect.bottom)
  const a = clamp(posTop, 0, total)
  const b = clamp(total - posBot, 0, total)
  windowedProgress.value = a + b <= 0 ? 1 : clamp(a / (a + b), 0, 1)

  let pickedSeq: number | undefined
  for (const { seq, top } of orderedSpans) {
    if (top < viewRect.bottom && (pickedSeq === undefined || seq > pickedSeq)) {
      pickedSeq = seq
    }
  }
  const seq1Based = Math.min(total, (pickedSeq ?? orderedSpans[0]!.seq) + 1)
  emitBottomSeq(seq1Based)
}

function updatePosition(): void {
  if (isPositionSuspended()) {
    cancelPositionMeasure()
    if (!unmounted) positionPending = true
    return
  }
  if (positionFrame !== 0) return
  positionFrame = requestAnimationFrame(() => {
    positionFrame = 0
    if (isPositionSuspended()) {
      if (!unmounted) positionPending = true
      return
    }
    positionPending = false
    measurePosition()
  })
}

// --- Rows that appeared after the history was loaded play their entrance; rows that went away
// play their exit and are kept until it is over.
const freshKeys = shallowRef<ReadonlySet<string>>(new Set())
const leaving = shallowRef<readonly LeavingRow[]>([])
const batchFadeOnly = ref(false)
let knownBlocks: readonly Block[] = props.session.blocks
let loadedGeneration = props.session.generation
let knownLoadedStart = props.session.loadedStart ?? 0
let knownLoadedEnd = props.session.loadedEnd ?? 0
let knownHasNewer = Boolean(props.session.hasNewer)
let anchor: { messageId: string; element: Element; top: number } | undefined
let pendingScrollTarget: { kind: 'seq'; seq: number } | { kind: 'end' } | undefined

type UndoCase = 'none' | 'fade' | 'glide' | 'snap' | 'reveal'
let undoCase: UndoCase = 'none'
let undoTransitioning = false
let glideActive = false
let undoSerial = 0
let undoScrollFrame = 0
let undoRevealAnimation: Animation | undefined
const pendingFadeKeys = new Set<string>()

const rowList = computed(() => withLeaving(blocks.value, leaving.value))

function collectRowElements(container: HTMLElement): Map<string, HTMLElement> {
  const elements = new Map<string, HTMLElement>()
  for (const el of container.querySelectorAll<HTMLElement>('[data-key]')) {
    const key = el.dataset.key
    if (key) elements.set(key, el)
  }
  return elements
}

function filterVisibleLeaving(
  rowsToCheck: readonly LeavingRow[],
  rowElements: ReadonlyMap<string, HTMLElement>,
  viewRect: DOMRect,
): LeavingRow[] {
  return rowsToCheck.filter((row) => {
    const el = rowElements.get(row.block.key)
    if (!el) return false
    const rect = el.getBoundingClientRect()
    return rect.bottom > viewRect.top && rect.top < viewRect.bottom
  })
}

function measureUndoScrollDist(
  view: HTMLElement,
  viewRect: DOMRect,
  rowElements: ReadonlyMap<string, HTMLElement>,
  current: readonly Block[],
  addedLeaving: readonly LeavingRow[],
): { newMaxScrollTop: number; scrollDist: number } {
  const lastKept = current[current.length - 1]
  const lastKeptEl = lastKept ? rowElements.get(lastKept.key) : undefined
  let remainingScrollHeight: number

  if (lastKeptEl) {
    const lastRect = lastKeptEl.getBoundingClientRect()
    const footerHeight = view.querySelector<HTMLElement>('.footer')?.offsetHeight ?? 0
    remainingScrollHeight = lastRect.bottom - viewRect.top + view.scrollTop + footerHeight
  } else if (current.length === 0) {
    remainingScrollHeight = 0
  } else {
    let totalRemovedHeight = 0
    for (const row of addedLeaving) {
      const el = rowElements.get(row.block.key)
      if (!el) continue
      const rect = el.getBoundingClientRect()
      totalRemovedHeight += Math.max(0, rect.bottom - rect.top)
    }
    remainingScrollHeight = Math.max(0, view.scrollHeight - totalRemovedHeight)
  }

  const newMaxScrollTop = Math.max(0, remainingScrollHeight - view.clientHeight)
  const scrollDist = Math.max(0, view.scrollTop - newMaxScrollTop)
  return { newMaxScrollTop, scrollDist }
}

function cancelUndoTransition(): void {
  undoSerial += 1
  if (undoScrollFrame !== 0) {
    cancelAnimationFrame(undoScrollFrame)
    undoScrollFrame = 0
  }
  if (undoRevealAnimation) {
    undoRevealAnimation.cancel()
    undoRevealAnimation = undefined
  }
  const container = rows.value
  if (container) {
    container.style.opacity = ''
    container.style.transform = ''
  }
  if (undoCase === 'glide') {
    leaving.value = leaving.value.filter((row) => pendingFadeKeys.has(row.block.key))
  }
  undoCase = 'none'
  glideActive = false
  undoTransitioning = false
  if (leaving.value.length === 0) batchFadeOnly.value = false
  if (positionPending) updatePosition()
}

// Leaving rows are already cleared here but still in the DOM until Vue flushes, so read `atEnd()` after nextTick.
function settleUndoCompletion(serial: number): void {
  undoCase = 'none'
  undoTransitioning = false
  batchFadeOnly.value = false
  void nextTick(() => {
    if (serial !== undoSerial || undoTransitioning) return
    following.value = !props.session.hasNewer && atEnd()
    updatePosition()
  })
}

function finishUndoGlide(serial: number): void {
  if (serial !== undoSerial) return
  undoScrollFrame = 0
  glideActive = false
  leaving.value = leaving.value.filter((row) => pendingFadeKeys.has(row.block.key))
  if (leaving.value.length === 0) settleUndoCompletion(serial)
}

function startUndoGlide(serial: number, targetTop: number): void {
  if (serial !== undoSerial || undoCase !== 'glide') return
  const view = scroller.value
  if (!view) {
    finishUndoGlide(serial)
    return
  }
  const startTop = view.scrollTop
  const clampedTarget = clamp(targetTop, 0, Math.max(0, view.scrollHeight - view.clientHeight))
  const skipGlide =
    prefersReducedMotion() || document.hidden || Math.abs(startTop - clampedTarget) <= UNDO_SCROLL_EPSILON
  if (skipGlide) {
    view.scrollTop = clampedTarget
    lastScrollTop = view.scrollTop
    finishUndoGlide(serial)
    return
  }

  let startTime: number | undefined
  const step = (now: number) => {
    if (serial !== undoSerial) return
    if (startTime === undefined) startTime = now
    const t = clamp((now - startTime) / motion.standard, 0, 1)
    const inv = 1 - t
    const eased = 1 - inv * inv * inv
    view.scrollTop = startTop + (clampedTarget - startTop) * eased
    lastScrollTop = view.scrollTop
    if (t < 1) {
      undoScrollFrame = requestAnimationFrame(step)
      return
    }
    finishUndoGlide(serial)
  }
  undoScrollFrame = requestAnimationFrame(step)
}

async function runUndoSnapAndReveal(serial: number): Promise<void> {
  if (serial !== undoSerial || undoCase !== 'snap') return
  undoCase = 'reveal'
  await nextTick()
  if (serial !== undoSerial) return

  const view = scroller.value
  if (view) {
    view.scrollTop = Math.max(0, view.scrollHeight - view.clientHeight)
    lastScrollTop = view.scrollTop
    following.value = !props.session.hasNewer && atEnd()
  }

  const container = rows.value
  if (container && !prefersReducedMotion() && !document.hidden) {
    undoRevealAnimation = container.animate(
      [
        { opacity: UNDO_REVEAL_START_OPACITY, transform: `translateY(-${UNDO_REVEAL_OFFSET_PX}px)` },
        { opacity: 1, transform: 'translateY(0px)' },
      ],
      { duration: motion.standard, easing: cssEasing('--motion-ease') },
    )
    try {
      await undoRevealAnimation.finished
    } catch (error) {
      if (!(error instanceof DOMException && error.name === 'AbortError')) throw error
    } finally {
      if (serial === undoSerial) undoRevealAnimation = undefined
    }
  }

  if (serial !== undoSerial) return
  undoCase = 'none'
  undoTransitioning = false
  batchFadeOnly.value = false
  updatePosition()
}

function onGone(key: string): void {
  pendingFadeKeys.delete(key)
  if (undoCase === 'glide' && glideActive) return

  leaving.value = leaving.value.filter((row) => row.block.key !== key)
  if (leaving.value.length > 0) return

  if (undoCase === 'snap') {
    void runUndoSnapAndReveal(undoSerial)
    return
  }

  batchFadeOnly.value = false
  if (undoCase === 'fade' || undoCase === 'glide') settleUndoCompletion(undoSerial)
}

watch(
  [blocks, generation],
  ([current]) => {
    const isLoad = generation.value !== loadedGeneration
    loadedGeneration = generation.value
    const currentLoadedStart = props.session.loadedStart ?? 0
    const currentLoadedEnd = props.session.loadedEnd ?? 0
    const currentHasNewer = Boolean(props.session.hasNewer)
    const currentKeys = new Set(current.map((block) => block.key))
    const previousKeys = new Set(knownBlocks.map((block) => block.key))
    const prepended = isLoad ? -1 : prependedCount(knownBlocks, current)
    const headTrimmed = !isLoad && currentLoadedStart > knownLoadedStart
    const tailTrimmed = !isLoad && currentLoadedEnd < knownLoadedEnd && currentLoadedStart < knownLoadedStart
    const appendedNewerPage =
      !isLoad &&
      currentLoadedEnd > knownLoadedEnd &&
      currentLoadedStart >= knownLoadedStart &&
      (currentLoadedEnd - knownLoadedEnd > 1 || knownHasNewer || currentHasNewer)
    knownLoadedStart = currentLoadedStart
    knownLoadedEnd = currentLoadedEnd
    knownHasNewer = currentHasNewer

    const shouldFreeze = isLoad || prepended > 0 || headTrimmed || tailTrimmed || appendedNewerPage
    if (shouldFreeze) {
      anchorPending = true
      freezeScrubber()
    }
    const serial = ++transitionSerial
    cancelMetadataSync()
    syncRenderedWindow()

    if (prepended > 0 || headTrimmed) anchor = readAnchor()

    const appeared = isLoad
      ? []
      : current.filter((block, i) => !previousKeys.has(block.key) && i >= Math.max(0, prepended))

    let addedLeaving: LeavingRow[] = []
    if (!isLoad) {
      if (headTrimmed) {
        const firstKeptIdx = knownBlocks.findIndex((block) => currentKeys.has(block.key))
        addedLeaving = firstKeptIdx >= 0 ? findLeaving(knownBlocks.slice(firstKeptIdx), currentKeys) : []
      } else if (tailTrimmed) {
        const lastKeptIdx = knownBlocks.findLastIndex((block) => currentKeys.has(block.key))
        addedLeaving = lastKeptIdx >= 0 ? findLeaving(knownBlocks.slice(0, lastKeptIdx + 1), currentKeys) : []
      } else {
        addedLeaving = findLeaving(knownBlocks, currentKeys)
      }
    }

    const lastKnown = knownBlocks[knownBlocks.length - 1]
    const removedTail =
      !headTrimmed && !tailTrimmed && lastKnown !== undefined && !currentKeys.has(lastKnown.key)
    const isBatchOrTailRemoval =
      !isLoad && appeared.length === 0 && addedLeaving.length > 0 && (addedLeaving.length > 1 || removedTail)

    if (isLoad || isBatchOrTailRemoval || appeared.length > 0 || addedLeaving.length > 0) {
      cancelUndoTransition()
    }

    if (isLoad) {
      pendingFadeKeys.clear()
      batchFadeOnly.value = false
      leaving.value = []
      const scrollSeq = props.session.consumePendingScrollSeq()
      if (scrollSeq !== undefined) {
        following.value = false
        chasing.value = false
        pendingScrollTarget = { kind: 'seq', seq: scrollSeq }
      }
    } else {
      const staying = leaving.value.filter((row) => !currentKeys.has(row.block.key))
      const view = scroller.value
      const container = rows.value
      const viewRect = view?.getBoundingClientRect()
      const hasRealLayout = Boolean(view && container && viewRect && viewRect.bottom > viewRect.top)

      if (isBatchOrTailRemoval && hasRealLayout && view && container && viewRect) {
        const rowElements = collectRowElements(container)
        const visibleLeaving = filterVisibleLeaving(addedLeaving, rowElements, viewRect)
        const { newMaxScrollTop, scrollDist } = measureUndoScrollDist(
          view,
          viewRect,
          rowElements,
          current,
          addedLeaving,
        )
        leaving.value = [...staying, ...visibleLeaving]
        pendingFadeKeys.clear()
        for (const row of leaving.value) pendingFadeKeys.add(row.block.key)
        batchFadeOnly.value = leaving.value.length > 0

        const undoRun = ++undoSerial
        if (scrollDist <= UNDO_SCROLL_EPSILON) {
          if (leaving.value.length > 0) {
            undoCase = 'fade'
            undoTransitioning = true
          } else {
            batchFadeOnly.value = false
          }
        } else if (scrollDist <= view.clientHeight) {
          undoCase = 'glide'
          glideActive = true
          undoTransitioning = true
          void nextTick(() => startUndoGlide(undoRun, newMaxScrollTop))
        } else {
          undoCase = 'snap'
          undoTransitioning = true
          if (leaving.value.length === 0) {
            void nextTick(() => void runUndoSnapAndReveal(undoRun))
          }
        }
        if (undoTransitioning) suspendPositionMeasure()
      } else {
        leaving.value = [...staying, ...addedLeaving]
        if (isBatchOrTailRemoval) {
          batchFadeOnly.value = true
        } else if (addedLeaving.length > 0 || leaving.value.length === 0) {
          batchFadeOnly.value = false
        }
      }
    }
    freshKeys.value = new Set(appeared.map((block) => block.key))

    if (isLoad) {
      void nextTick(() => {
        syncViewportMetrics()
        const target = pendingScrollTarget
        pendingScrollTarget = undefined
        if (target?.kind === 'seq') {
          scrollToSeq(target.seq)
        } else {
          jumpToEnd()
        }
        finishTransition(serial)
      })
    } else if (prepended > 0 || headTrimmed) {
      void nextTick(() => {
        keepAnchor()
        finishTransition(serial)
      })
    } else {
      void nextTick(() => finishTransition(serial))
    }

    if (!following.value && !appendedNewerPage && appeared.some((block) => block.kind === 'error')) {
      emit('errorOutOfSight')
    }
    knownBlocks = current
  },
  { flush: 'pre' },
)

// Keep rendered* current when metadata changes without replacing `blocks` (e.g. empty page flips hasOlder),
// while waiting one frame so 1-frame-ahead metadata from `publish()` does not outrun `useFrame`'s `blocks` flush.
watch(
  [
    () => props.session.totalMessages,
    () => props.session.loadedStart,
    () => props.session.loadedEnd,
    () => props.session.hasOlder,
    () => props.session.hasNewer,
  ],
  () => {
    cancelMetadataSync()
    metadataSyncFrame = requestAnimationFrame(() => {
      metadataSyncFrame = 0
      if (!isScrubberFrozen()) syncRenderedWindow()
    })
  },
)

// The first row in view before rows are added/trimmed above it, and where it was.
function readAnchor(): { messageId: string; element: Element; top: number } | undefined {
  const view = scroller.value
  const container = rows.value
  if (!view || !container) return undefined
  const scrollerTop = view.getBoundingClientRect().top
  const candidates = container.querySelectorAll<HTMLElement>('[data-message]')
  for (const el of candidates) {
    const rect = el.getBoundingClientRect()
    if (rect.bottom <= scrollerTop) continue
    const messageId = el.dataset.message ?? ''
    return { messageId, element: el, top: rect.top }
  }
  return undefined
}

function keepAnchor(): void {
  const view = scroller.value
  const container = rows.value
  if (!view || !anchor) return
  let target: Element | null = anchor.element.isConnected ? anchor.element : null
  if (!target && container && anchor.messageId) {
    target = container.querySelector(`[data-message="${CSS.escape(anchor.messageId)}"]`)
  }
  if (target) {
    view.scrollTop += target.getBoundingClientRect().top - anchor.top
  }
  lastScrollTop = view.scrollTop
  anchor = undefined
}

function scrollToSeq(seq: number): void {
  const view = scroller.value
  const container = rows.value
  if (!view || !container) return
  const el = container.querySelector<HTMLElement>(`[data-seq="${seq}"]:not([data-leaving])`)
  if (!el) return
  const viewRect = view.getBoundingClientRect()
  const elRect = el.getBoundingClientRect()
  const elTopInScroller = elRect.top - viewRect.top + view.scrollTop
  const targetScrollTop = Math.max(0, elTopInScroller - view.clientHeight / 3)
  const limit = Math.max(0, view.scrollHeight - view.clientHeight)
  view.scrollTop = Math.min(limit, targetScrollTop)
  lastScrollTop = view.scrollTop
  following.value = view.clientHeight > 0 ? !props.session.hasNewer && atEnd() : false
  updatePosition()
}

watch(
  () => props.session.pendingScrollSeq,
  (seq) => {
    if (seq === undefined) return
    if (props.session.jumping) return
    const start = props.session.loadedStart ?? 0
    const end = props.session.loadedEnd ?? 0
    if (end > start && (seq < start || seq >= end)) return
    const consumed = props.session.consumePendingScrollSeq()
    if (consumed === undefined) return
    following.value = false
    chasing.value = false
    syncViewportMetrics()
    scrollToSeq(consumed)
  },
  { flush: 'post' },
)

// --- Older & newer pagination.
function loadOlderIfNear(): void {
  const view = scroller.value
  const { session } = props
  const cannotLoadOlder =
    !view ||
    isScrubberFrozen() ||
    !session.hasOlder ||
    session.loadingOlder ||
    session.jumping ||
    session.olderError !== ''
  if (cannotLoadOlder) return
  if (view.scrollTop < OLDER_TRIGGER_DISTANCE) void session.loadOlder()
}

function loadNewerIfNear(): void {
  const view = scroller.value
  const { session } = props
  const cannotLoadNewer =
    !view ||
    isScrubberFrozen() ||
    !session.hasNewer ||
    session.loadingNewer ||
    session.jumping ||
    session.newerError !== ''
  if (cannotLoadNewer) return
  const distanceToBottom = view.scrollHeight - view.clientHeight - view.scrollTop
  if (distanceToBottom < OLDER_TRIGGER_DISTANCE) void session.loadNewer()
}

watch(
  () => [
    props.session.compactionStream?.active,
    props.session.compactionStream?.text,
    props.session.compactionStream?.reasoning,
    props.session.compactionStream?.note,
  ],
  () => {
    if (following.value) chaseEnd()
  },
  { flush: 'post' },
)

function jumpToEnd(): void {
  if (!scroller.value) return
  if (!props.session.hasNewer) following.value = true
  scroller.value.scrollTop = scroller.value.scrollHeight
  lastScrollTop = scroller.value.scrollTop
  updatePosition()
}

function atEnd(): boolean {
  const view = scroller.value
  return (
    !props.session.hasNewer &&
    view !== null &&
    view.scrollHeight - view.clientHeight - view.scrollTop < AT_END_TOLERANCE
  )
}

async function finishJumpFreeze(jumpId: number, expectedKind: 'seq' | 'end'): Promise<void> {
  if (activeJumpFreezeId !== jumpId) return
  if (pendingScrollTarget?.kind === expectedKind) pendingScrollTarget = undefined
  await nextTick()
  if (activeJumpFreezeId !== jumpId) return
  activeJumpFreezeId = 0
  tryUnfreezeScrubber()
  if (!isScrubberFrozen()) syncRenderedWindow()
  updatePosition()
}

async function jumpToMessage(target1Based: number): Promise<void> {
  const total = props.session.totalMessages ?? totalMessages.value
  if (total <= 0) return
  const clamped = clamp(Math.round(target1Based), 1, total)
  const targetSeq = clamped - 1
  const loadedStart = props.session.loadedStart ?? 0
  const loadedEnd = props.session.loadedEnd ?? 0

  following.value = false
  chasing.value = false
  if (loadedEnd > loadedStart && targetSeq >= loadedStart && targetSeq < loadedEnd) {
    pendingScrollTarget = undefined
    activeJumpFreezeId = 0
    tryUnfreezeScrubber()
    scrollToSeq(targetSeq)
    return
  }

  const jumpId = ++jumpFreezeSerial
  activeJumpFreezeId = jumpId
  freezeScrubber()
  pendingScrollTarget = { kind: 'seq', seq: targetSeq }
  try {
    await props.session.jumpToMessage(clamped)
    if (pendingScrollTarget?.kind === 'seq' && pendingScrollTarget.seq === targetSeq) {
      pendingScrollTarget = undefined
      await nextTick()
      scrollToSeq(targetSeq)
    }
  } finally {
    await finishJumpFreeze(jumpId, 'seq')
  }
}

async function jumpToLatest(): Promise<void> {
  following.value = true
  if (!props.session.hasNewer) {
    pendingScrollTarget = undefined
    activeJumpFreezeId = 0
    tryUnfreezeScrubber()
    jumpToEnd()
    return
  }
  const jumpId = ++jumpFreezeSerial
  activeJumpFreezeId = jumpId
  freezeScrubber()
  pendingScrollTarget = { kind: 'end' }
  try {
    await props.session.jumpToLatest()
    if (pendingScrollTarget?.kind === 'end') {
      pendingScrollTarget = undefined
      await nextTick()
      jumpToEnd()
    }
  } finally {
    await finishJumpFreeze(jumpId, 'end')
  }
}

defineExpose({ jumpToMessage, jumpToLatest })

// --- Scrubber pointer events.
function progressFromPointer(clientY: number): number {
  const track = scrubberTrack.value
  if (!track) return 0
  const rect = track.getBoundingClientRect()
  const usable = Math.max(1, rect.height - thumbHeight.value)
  return clamp((clientY - rect.top - thumbHeight.value / 2) / usable, 0, 1)
}

function targetSeqFromProgress(progress: number): number {
  const total = totalMessages.value
  if (total <= 0) return 0
  return clamp(Math.round(1 + progress * Math.max(0, total - 1)), 1, total)
}

function onScrubberPointerDown(event: PointerEvent): void {
  if (event.button !== 0 || totalMessages.value <= 0) return
  event.preventDefault()
  scrubberTrack.value?.setPointerCapture?.(event.pointerId)
  scrubberDragging.value = true
  scrubberPointerId = event.pointerId
  following.value = false
  chasing.value = false
  const progress = progressFromPointer(event.clientY)
  dragProgress.value = progress
  dragTargetSeq.value = targetSeqFromProgress(progress)
  if (canLiveScrollScrubber.value && scroller.value) {
    scroller.value.scrollTop = progress * maxScrollTop.value
    updatePosition()
  }
}

function onScrubberPointerMove(event: PointerEvent): void {
  if (!scrubberDragging.value || event.pointerId !== scrubberPointerId) return
  const progress = progressFromPointer(event.clientY)
  dragProgress.value = progress
  dragTargetSeq.value = targetSeqFromProgress(progress)
  if (canLiveScrollScrubber.value && scroller.value) {
    scroller.value.scrollTop = progress * maxScrollTop.value
    updatePosition()
  }
}

function onScrubberPointerUp(event: PointerEvent): void {
  if (!scrubberDragging.value || event.pointerId !== scrubberPointerId) return
  const progress = progressFromPointer(event.clientY)
  const target = targetSeqFromProgress(progress)
  if (!canLiveScrollScrubber.value) freezeScrubber(progress)
  scrubberDragging.value = false
  scrubberPointerId = undefined
  const track = scrubberTrack.value
  if (track?.hasPointerCapture?.(event.pointerId)) {
    track.releasePointerCapture?.(event.pointerId)
  }

  if (canLiveScrollScrubber.value && scroller.value) {
    scroller.value.scrollTop = progress * maxScrollTop.value
    following.value = atEnd()
    updatePosition()
    return
  }
  if (totalMessages.value > 0 && target === totalMessages.value) {
    void jumpToLatest()
    return
  }
  void jumpToMessage(target)
}

function onScrubberPointerCancel(event: PointerEvent): void {
  if (!scrubberDragging.value || event.pointerId !== scrubberPointerId) return
  scrubberDragging.value = false
  scrubberPointerId = undefined
  following.value = atEnd()
}

function onScrubberLostPointerCapture(event: PointerEvent): void {
  if (!scrubberDragging.value) return
  if (scrubberPointerId !== undefined && event.pointerId !== scrubberPointerId) return
  scrubberDragging.value = false
  scrubberPointerId = undefined
  following.value = atEnd()
}

// --- Following.
const chasing = ref(false)
let gesturing = false

function chaseEnd(): void {
  if (undoTransitioning) return
  if (following.value && !gesturing && !props.session.hasNewer) chasing.value = true
}

useFrame(chasing, (frameSeconds) => {
  const view = scroller.value
  if (!view || !following.value || gesturing || undoTransitioning || props.session.hasNewer) {
    chasing.value = false
    return
  }
  const target = Math.max(0, view.scrollHeight - view.clientHeight)
  if (scrollArrived(view.scrollTop, target)) {
    chasing.value = false
    updatePosition()
    return
  }
  view.scrollTop = scrollStep(view.scrollTop, target, frameSeconds)
  updatePosition()
})

watch(following, (isFollowing) => {
  if (isFollowing) chaseEnd()
})

// A viewport that changes size (the window, or the input box unfolding below) keeps the end in
// view in the same frame; rows that change size (streaming text, folding bodies) are chased.
function pinToEnd(): void {
  if (undoTransitioning) return
  const view = scroller.value
  if (!view) return
  view.scrollTop = Math.max(0, view.scrollHeight - view.clientHeight)
  lastScrollTop = view.scrollTop
  updatePosition()
}

const sizeObserver = new ResizeObserver((entries) => {
  if (isScrubberFrozen() || undoTransitioning) return
  const viewportResized = entries.some((entry) => entry.target === scroller.value)
  if (following.value && !gesturing && !props.session.hasNewer && viewportResized) {
    pinToEnd()
    return
  }
  updatePosition()
  chaseEnd()
})

// --- User gestures decide `following`.
let gestureTimer: ReturnType<typeof setTimeout> | undefined

function beginGesture(): void {
  cancelUndoTransition()
  gesturing = true
  chasing.value = false
  scheduleGestureEnd()
}

function scheduleGestureEnd(): void {
  clearTimeout(gestureTimer)
  gestureTimer = setTimeout(endGesture, GESTURE_IDLE_MS)
}

function endGesture(): void {
  clearTimeout(gestureTimer)
  gesturing = false
  following.value = atEnd()
  chaseEnd()
}

function onWheel(event: WheelEvent): void {
  if (event.deltaY === 0 || event.ctrlKey) return // horizontal, or a zoom
  beginGesture()
  if (event.deltaY < 0) {
    following.value = false
    if (scroller.value && scroller.value.scrollTop <= 0) loadOlderIfNear()
    return
  }
  const view = scroller.value
  if (view && view.scrollHeight - view.clientHeight - view.scrollTop <= AT_END_TOLERANCE) {
    loadNewerIfNear()
  }
}

const KEYS_UP: readonly string[] = [Key.PageUp, Key.ArrowUp, Key.Home]
const KEYS_SCROLL: readonly string[] = [...KEYS_UP, Key.PageDown, Key.ArrowDown, Key.End, Key.Space]

// Keys scroll the view when nothing that takes keys has the focus.
function onKeydown(event: KeyboardEvent): void {
  if (!KEYS_SCROLL.includes(event.key) || event.ctrlKey || event.metaKey || event.altKey) return
  const { target } = event
  const isInsideScroller = target instanceof Node && scroller.value?.contains(target)
  if (target !== document.body && !isInsideScroller) return
  beginGesture()
  const isScrollUpKey = KEYS_UP.includes(event.key) || (event.key === Key.Space && event.shiftKey)
  if (isScrollUpKey) following.value = false
}

function onScroll(): void {
  const view = scroller.value
  if (!view || isScrubberFrozen()) return
  const prevTop = lastScrollTop
  lastScrollTop = view.scrollTop
  updatePosition()
  if (!undoTransitioning) {
    if (view.scrollTop < prevTop) loadOlderIfNear()
    else if (view.scrollTop > prevTop) loadNewerIfNear()
  }
  if (!gesturing) return
  following.value = atEnd()
  scheduleGestureEnd()
}

// --- Holding a pinned header while its body folds (ChatScroll.holdHeader).
const holdObserver = new ResizeObserver(() => correctForHeldHeader())
let held: { block: HTMLElement; headerHeight: number } | undefined

function correctForHeldHeader(): void {
  const view = scroller.value
  if (!held || !view) return
  const blockTop = held.block.getBoundingClientRect().top - view.getBoundingClientRect().top + view.scrollTop
  const pinLimit = blockTop + held.block.offsetHeight - held.headerHeight // furthest scroll that keeps the header pinned
  if (view.scrollTop <= pinLimit) return
  view.scrollTop = pinLimit
  following.value = atEnd()
  updatePosition()
}

// The message under the pointer lights its footer.
function onRowsOver(event: MouseEvent): void {
  const row = event.target instanceof Element ? event.target.closest<HTMLElement>('[data-message]') : null
  hoveredMessageId.value = row?.dataset.message ?? ''
}

provide(chatScrollKey, {
  scroller,
  hoveredMessageId,
  holdHeader(block, headerHeight) {
    holdObserver.disconnect()
    held = { block, headerHeight }
    holdObserver.observe(block)
  },
  releaseHeader() {
    holdObserver.disconnect()
    held = undefined
  },
})

// --- Session-wide image lightbox navigation.
// Published blocks can lag the resident index by a frame. A queue grant is not history.
function residentStored(session: ChatSession, id: ImageRef['id'] | undefined): boolean {
  return !!id && session.storedImagesEnabled && session.storedImageBound(id, true)
}

const sessionImages = computed<ImageRef[]>(() => {
  const list: ImageRef[] = []
  for (const block of blocks.value) {
    if (block.kind === 'markdown' && block.previewReady) {
      list.push(...props.session.previewImages(block.key))
    }
    if (block.kind === 'user' || block.kind === 'compaction') {
      for (const image of block.goalContext?.images ?? []) {
        if (residentStored(props.session, image.id)) list.push(image)
      }
    }
    if (block.kind !== 'user' && block.kind !== 'tool') continue
    for (const image of block.images) {
      if (residentStored(props.session, image.id)) list.push(image)
    }
  }
  return list
})

type SelectionLease = {
  session: ChatSession
  key: string
  id: string
  preview: boolean
  generation: number
  revision: number
  signal: AbortSignal
  selectionId: number
  fallbackError?: string
}

const selection = shallowRef<SelectionLease>()
let selectedRequest: AbortController | undefined
let selectionSerial = 0
const lightboxOpen = ref(false)
const selectedKey = ref<string>()
const everOpenedLightbox = ref(false)
watch(paneVisible, (shown) => {
  if (!shown) {
    lightboxOpen.value = false
    suspendPositionMeasure()
    return
  }
  if (positionPending) updatePosition()
})

function visibilityChanged(): void {
  pageVisible.value = !document.hidden
  if (!pageVisible.value) suspendPositionMeasure()
  else if (positionPending) updatePosition()
}

function imageKey(image: ImageRef): string {
  return image.token ? `preview:${image.token}` : `attachment:${image.id}`
}

const lightboxIndex = computed({
  get: () => {
    if (!lightboxOpen.value) return -1
    return sessionImages.value.findIndex((image) => imageKey(image) === selectedKey.value)
  },
  set: (index: number) => {
    const image = sessionImages.value[index]
    if (!image) return
    selectedKey.value = imageKey(image)
  },
})

const selectedImage = computed(() =>
  lightboxOpen.value ? sessionImages.value[lightboxIndex.value] : undefined,
)
const selectedRevision = computed(() => {
  const id = selectedImage.value?.id
  return id ? props.session.imageRevision(id) : 0
})

function currentSelection(lease: SelectionLease): boolean {
  const { session, signal, preview, generation } = lease
  if (signal.aborted || signal !== selectedRequest?.signal || session !== props.session) return false
  if (!lightboxOpen.value || !pageVisible.value || !paneVisible.value) return false
  const image = selectedImage.value
  if (!image || image.id !== lease.id || imageKey(image) !== lease.key) return false
  if ((image.preview !== undefined) !== preview || selectedRevision.value !== lease.revision) return false
  if (preview) return session.previewsEnabled && session.previewGeneration === generation
  return residentStored(session, lease.id) && session.imageGeneration === generation
}

function selectionUrl({ session, preview, id }: SelectionLease): string | undefined {
  return preview ? session.previewUrl(id) : session.storedUrl(id)
}

function selectionError({ session, preview, id }: SelectionLease): string | undefined {
  return preview ? session.previewError(id) : session.storedError(id)
}

function isSelectionCurrent(lease: SelectionLease, url: string): boolean {
  return (
    selection.value?.selectionId === lease.selectionId &&
    currentSelection(lease) &&
    selectionUrl(lease) === url
  )
}

async function readSelectedImage(lease: SelectionLease, url: string, signal: AbortSignal): Promise<Blob> {
  if (signal.aborted) throw signal.reason ?? new DOMException('Aborted', 'AbortError')
  if (!isSelectionCurrent(lease, url)) {
    throw new RefError('Image expired', 'preview_unbound')
  }
  const controller = new AbortController()
  const abortFromCaller = (): void => {
    controller.abort(signal.reason ?? new DOMException('Aborted', 'AbortError'))
  }
  const abortFromLease = (): void => {
    controller.abort(new RefError('Image expired', 'preview_unbound'))
  }
  signal.addEventListener('abort', abortFromCaller, { once: true })
  lease.signal.addEventListener('abort', abortFromLease, { once: true })
  try {
    const blob = await lease.session.readImageForExport(lease.id, url, controller.signal)
    if (signal.aborted) throw signal.reason ?? new DOMException('Aborted', 'AbortError')
    if (!isSelectionCurrent(lease, url)) {
      throw new RefError('Image expired', 'preview_unbound')
    }
    return blob
  } catch (error) {
    if (signal.aborted) throw signal.reason ?? new DOMException('Aborted', 'AbortError')
    if (!isSelectionCurrent(lease, url)) {
      throw new RefError('Image expired', 'preview_unbound')
    }
    throw error
  } finally {
    signal.removeEventListener('abort', abortFromCaller)
    lease.signal.removeEventListener('abort', abortFromLease)
  }
}

// The lease check belongs to the selection. A thumbnail can renew its shared link.
const lightboxItems = computed<LightboxItem[]>(() => {
  if (!lightboxOpen.value) return []
  return sessionImages.value.map((image, index) => {
    const caption = imageCaption(image) || t('chat.preview.image')
    const lease = selection.value
    if (index !== lightboxIndex.value || !lease || !currentSelection(lease)) return { caption, url: '' }

    const { session, preview, id, generation, selectionId, fallbackError } = lease
    const url = fallbackError ? '' : (selectionUrl(lease) ?? '')
    const code = fallbackError ?? selectionError(lease)
    const error = code ? t(previewErrorKey(code)) : undefined
    const decodeFailed = () => {
      if (!url || !currentSelection(lease) || selectionUrl(lease) !== url) return
      const shouldRetry = preview
        ? session.previewDecodeFailed(id, url, generation, true)
        : session.storedFailed(id, url, generation, true)
      if (shouldRetry) void loadSelected(index, true, true)
    }
    const item: LightboxItem = { url, caption, error, decodeFailed, selectionId }
    if (url && !code) {
      const read = (signal: AbortSignal): Promise<Blob> => readSelectedImage(lease, url, signal)
      const exportImage: ExportImage = image.name
        ? { kind: 'bitmap', name: image.name, read }
        : { kind: 'bitmap', read }
      item.exportImage = exportImage
    }
    return item
  })
})

function releaseSelection(): void {
  selectedRequest?.abort()
  selectedRequest = undefined
  selection.value = undefined
}

function clearLightbox(): void {
  releaseSelection()
  lightboxOpen.value = false
  everOpenedLightbox.value = false
  selectedKey.value = undefined
}

watch(
  () => (lightboxOpen.value ? sessionImages.value : undefined),
  (list) => {
    if (list && !selectedImage.value) clearLightbox()
  },
)
watch(
  () => props.session.previewGeneration,
  () => {
    if (selectedKey.value?.startsWith('preview:')) clearLightbox()
  },
)
watch([() => props.session, () => props.session.imageGeneration], clearLightbox)

// Only prefetch adjacent stored pictures. Never read a Markdown source speculatively.
async function ensureImageUrl(image: ImageRef | undefined, signal: AbortSignal): Promise<void> {
  if (!image?.id || image.preview || signal.aborted) return
  const session = props.session
  const id = image.id
  if (!residentStored(session, id)) return
  const revision = session.imageRevision(id)
  const viewer = new AbortController()
  // A neighbor can be revoked while the current selection remains valid.
  const stop = watch(
    () => session === props.session && residentStored(session, id) && session.imageRevision(id) === revision,
    (valid) => {
      if (!valid) release()
    },
  )
  function release(): void {
    if (viewer.signal.aborted) return
    signal.removeEventListener('abort', release)
    stop()
    viewer.abort()
  }
  signal.addEventListener('abort', release, { once: true })
  try {
    await session.imageUrl(id, false, viewer.signal)
  } catch {
    // The cache records errors for when the picture is selected.
  } finally {
    release()
  }
}

async function loadSelected(index: number, retry = false, autoRetry = false): Promise<void> {
  if (!lightboxOpen.value || !pageVisible.value || !paneVisible.value) return releaseSelection()
  const session = props.session
  const image = selectedImage.value
  if (!image?.id) return releaseSelection()
  const preview = image.preview
  if (preview ? !session.previewsEnabled : !residentStored(session, image.id)) return releaseSelection()

  // A stale retry must not release a newer selection or restart a pending load.
  if (index !== lightboxIndex.value) return
  if (retry && !autoRetry) {
    const active = selection.value
    if (!active || !currentSelection(active) || !(active.fallbackError ?? selectionError(active))) return
  }
  releaseSelection()
  selectedRequest = new AbortController()
  const { signal } = selectedRequest
  const lease: SelectionLease = {
    session,
    key: imageKey(image),
    id: image.id,
    preview: preview !== undefined,
    generation: preview ? session.previewGeneration : session.imageGeneration,
    revision: selectedRevision.value,
    signal,
    selectionId: ++selectionSerial,
  }
  let failed = false
  try {
    await (preview
      ? session.markdownImageUrl(preview.messageId, preview.partIndex, preview.src, retry, signal)
      : session.imageUrl(image.id, retry, signal))
  } catch {
    failed = true
  }
  if (!currentSelection(lease)) return
  if (failed && !selectionError(lease)) lease.fallbackError = 'preview_unavailable'
  selection.value = lease
  if (failed) return

  // Only compete for the cache once the selected image has secured its place.
  const current = lightboxIndex.value
  void ensureImageUrl(sessionImages.value[current - 1], signal)
  void ensureImageUrl(sessionImages.value[current + 1], signal)
}

watch(
  [lightboxOpen, selectedKey, () => selectedImage.value?.id, selectedRevision, pageVisible],
  ([, key, id, revision], [, previousKey, previousId, previousRevision]) => {
    // The binding can disappear a frame before the actual list item does.
    if (key === previousKey && id === previousId && previousRevision > 0 && revision === 0) {
      releaseSelection()
      return
    }
    void loadSelected(lightboxIndex.value)
  },
)

const selectedState = computed(() => {
  const lease = selection.value
  if (!lease || !currentSelection(lease) || lease.fallbackError) return 'idle'
  if (selectionUrl(lease)) return 'ready'
  if (selectionError(lease)) return 'error'
  return 'missing'
})

watch(selectedState, (state) => {
  if (state === 'missing') void loadSelected(lightboxIndex.value)
})

provide(imageLightboxKey, {
  get isOpen() {
    return lightboxOpen.value
  },
  open(target: ImageRef) {
    const list = sessionImages.value
    const index = list.findIndex((candidate) => imageKey(candidate) === imageKey(target))
    if (index < 0) return
    selectedKey.value = imageKey(list[index]!)
    everOpenedLightbox.value = true
    lightboxOpen.value = true
  },
})

onMounted(() => {
  document.addEventListener('visibilitychange', visibilityChanged)
  window.addEventListener('keydown', onKeydown)
  if (rows.value) sizeObserver.observe(rows.value)
  if (scroller.value) sizeObserver.observe(scroller.value)
  const pendingSeq = props.session.consumePendingScrollSeq()
  if (pendingSeq !== undefined) {
    following.value = false
    chasing.value = false
    syncViewportMetrics()
    scrollToSeq(pendingSeq)
  } else if (blocks.value.length > 0 && following.value && !props.session.hasNewer) {
    jumpToEnd()
  } else {
    if (scroller.value) lastScrollTop = scroller.value.scrollTop
    updatePosition()
  }
})

onBeforeUnmount(() => {
  unmounted = true
  positionPending = false
  cancelPositionMeasure()
  document.removeEventListener('visibilitychange', visibilityChanged)
  releaseSelection()
  window.removeEventListener('keydown', onKeydown)
  sizeObserver.disconnect()
  holdObserver.disconnect()
  clearTimeout(gestureTimer)
  cancelMetadataSync()
  cancelUndoTransition()
})
</script>

<template>
  <div class="chat-view">
    <div
      ref="scroller"
      class="scroller"
      @wheel.passive="onWheel"
      @touchstart.passive="beginGesture"
      @touchend.passive="scheduleGestureEnd"
      @scroll.passive="onScroll"
    >
      <div ref="rows" class="rows" @mouseover="onRowsOver" @mouseleave="hoveredMessageId = ''">
        <OlderMessages
          v-if="session.hasOlder"
          :loading="session.loadingOlder"
          :error="session.olderError"
          @load="session.loadOlder()"
        />
        <BlockView
          v-for="row in rowList"
          :key="row.block.key"
          :block="row.block"
          :fresh="freshKeys.has(row.block.key)"
          :leaving="row.leaving"
          :fade-only="batchFadeOnly"
          :data-key="row.block.key"
          :data-message="row.block.messageId"
          :data-seq="row.leaving ? undefined : session.seqOf?.(row.block.messageId)"
          :data-leaving="row.leaving ? 'true' : undefined"
          @gone="onGone(row.block.key)"
        />
        <CompactionStreamBlock v-if="session.compactionStream?.active" :session="session" />
        <div v-if="session.hasNewer" class="newer-bar">
          <button
            type="button"
            class="newer-pill"
            :class="{ failed: session.newerError !== '' }"
            :disabled="session.loadingNewer"
            @click="session.loadNewer()"
          >
            <StatusDot v-if="session.loadingNewer" running :failed="false" color="var(--accent)" />
            <AnimatedIcon v-else name="arrow-down" :size="16" />
            <span>{{ session.newerError || t('chat.loadNewer') }}</span>
          </button>
          <button type="button" class="newer-pill" :disabled="session.jumping" @click="jumpToLatest">
            <span>{{ t('chat.jumpToLatest') }}</span>
          </button>
        </div>
      </div>
      <div class="footer" />
    </div>
    <div
      v-if="showScrubber"
      ref="scrubberTrack"
      class="scrubber-track"
      :class="{ dragging: scrubberDragging }"
      @pointerdown="onScrubberPointerDown"
      @pointermove="onScrubberPointerMove"
      @pointerup="onScrubberPointerUp"
      @pointercancel="onScrubberPointerCancel"
      @lostpointercapture="onScrubberLostPointerCapture"
    >
      <div
        class="scrubber-thumb"
        :style="{ height: `${thumbHeight}px`, transform: `translateY(${thumbTop}px)` }"
      />
      <div
        v-if="scrubberDragging && totalMessages > 0"
        class="scrubber-tooltip"
        :style="{ transform: `translateY(${tooltipTop}px)` }"
      >
        {{ dragTargetSeq }} / {{ totalMessages }}
      </div>
    </div>
    <ImageLightbox
      v-if="everOpenedLightbox"
      v-model:index="lightboxIndex"
      :open="lightboxOpen"
      :images="lightboxItems"
      @retry="loadSelected($event, true)"
      @close="lightboxOpen = false"
    />
  </div>
</template>

<style scoped>
.chat-view {
  position: relative;
  height: 100%;
  min-width: 0;
  min-height: 0;
}

.scroller {
  height: 100%;
  overflow-x: hidden;
  overflow-y: auto;
  overflow-anchor: none; /* the view decides where to stay */
  padding: 0 var(--page-padding); /* top padding is on the rows: sticky headers pin to the padding edge */
  scrollbar-width: none;
}

.scroller::-webkit-scrollbar {
  display: none;
}

.rows {
  padding-top: var(--page-padding);
}

.newer-bar {
  display: flex;
  justify-content: center;
  gap: 8px;
  margin-top: var(--block-spacing);
  user-select: none;
}

.newer-pill {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 28px;
  padding: 0 12px;
  border-radius: 14px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.newer-pill:hover:not(:disabled) {
  background: var(--surface-hover);
}

.newer-pill.failed {
  color: var(--danger-text);
}

.scrubber-track {
  position: absolute;
  top: 4px;
  right: 0;
  bottom: 4px;
  width: 32px;
  z-index: 5;
  cursor: pointer;
  touch-action: none;
  user-select: none;
}

.scrubber-thumb {
  position: absolute;
  top: 0;
  right: 2px;
  width: 4px;
  border-radius: 999px;
  background: var(--scroll-handle);
  opacity: 0.72;
  transition:
    width var(--motion-quick) var(--motion-ease),
    opacity var(--motion-quick) var(--motion-ease),
    background-color var(--motion-quick) var(--motion-ease);
}

.scrubber-track:hover .scrubber-thumb,
.scrubber-track.dragging .scrubber-thumb {
  right: 2px;
  width: 6px;
  opacity: 1;
}

.scrubber-track.dragging .scrubber-thumb {
  background: var(--scroll-handle-pressed);
}

.scrubber-tooltip {
  position: absolute;
  top: 0;
  right: 18px;
  display: flex;
  align-items: center;
  height: 26px;
  padding: 0 8px;
  border-radius: var(--radius-small);
  background: var(--surface);
  color: var(--text);
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  pointer-events: none;
  box-shadow:
    inset 0 0 0 1px var(--border),
    0 4px 12px rgb(0 0 0 / 0.16);
}

.footer {
  height: var(--page-padding);
}
</style>
