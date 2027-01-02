<script setup lang="ts">
// Base of every conversation row (Block.qml): centers its content in the reading column.
//
// A row that appears after the session was opened fades in and drops into place.
//
// While the block streams, its height chases the content height with a per-frame exponential
// ease, so new lines slide in instead of popping. A chase, not a CSS transition: a transition
// restarts whenever its target changes, and content that is itself animating (a reasoning body
// easing open) changes it every frame, which would keep restarting it and stall the height.
import { onBeforeUnmount, onMounted, ref, useTemplateRef, watch } from 'vue'
import { arrived, chase } from '../motion/chase.ts'
import { cssEasing } from '../motion/cssEasing.ts'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'
import { useFrame } from '../motion/useFrame.ts'
import { motion } from '../theme/generated/motion.ts'
const props = defineProps<{
  streaming: boolean
  fresh: boolean
  stale: boolean
  meta: boolean
  reasoning: boolean
  sessionMessage?: boolean
  compaction?: boolean
  instructions?: boolean
}>()

const frame = useTemplateRef<HTMLElement>('frame')
const column = useTemplateRef<HTMLElement>('column')

let sizeObserver: ResizeObserver | undefined
let naturalHeight = 0
let measured = false
let hasInitialHeight = false
let easedHeight = 0 // starts at the natural height; the observer reports it after the first layout
const easing = ref(false) // from the start of streaming until caught up after it ends

function stopMeasuring(): void {
  sizeObserver?.disconnect()
  sizeObserver = undefined
  easing.value = false
  measured = false
  hasInitialHeight = false
  naturalHeight = 0
  easedHeight = 0
  if (frame.value) frame.value.style.height = ''
}

function startMeasuring(): void {
  if (!frame.value || !column.value || prefersReducedMotion()) {
    stopMeasuring()
    return
  }
  if (!sizeObserver) {
    sizeObserver = new ResizeObserver((entries) => {
      const size = entries[0]?.borderBoxSize?.[0]
      if (!size) return
      if (!measured && !hasInitialHeight) easedHeight = size.blockSize
      measured = true
      naturalHeight = size.blockSize
    })
    sizeObserver.observe(column.value)
  }
  easing.value = true
}

useFrame(easing, (frameSeconds) => {
  if (!frame.value || prefersReducedMotion()) {
    stopMeasuring()
    return
  }
  if (!measured) {
    if (!props.streaming) stopMeasuring()
    return
  }
  easedHeight = chase(easedHeight, naturalHeight, frameSeconds)
  if (props.streaming || !arrived(easedHeight, naturalHeight)) {
    frame.value.style.height = `${easedHeight}px`
    return
  }
  stopMeasuring()
})

watch(
  () => props.streaming,
  (isStreaming) => {
    if (!isStreaming) {
      if (!measured || prefersReducedMotion() || arrived(easedHeight, naturalHeight)) {
        stopMeasuring()
      }
      return
    }
    if (prefersReducedMotion()) {
      stopMeasuring()
      return
    }
    if (easing.value || !frame.value) return
    easedHeight = frame.value.offsetHeight
    hasInitialHeight = true
    startMeasuring()
  },
)

onMounted(() => {
  if (!frame.value || !column.value) return
  if (props.streaming && !prefersReducedMotion()) startMeasuring()
  if (props.fresh) enter(frame.value)
})
onBeforeUnmount(stopMeasuring)

function enter(element: HTMLElement): void {
  if (prefersReducedMotion()) return
  element.animate(
    [
      { opacity: 0, transform: `translateY(${-motion.enterDrop}px)` },
      { opacity: 1, transform: 'translateY(0)' },
    ],
    { duration: motion.standard, easing: cssEasing('--motion-ease') },
  )
}
</script>

<template>
  <div
    ref="frame"
    class="frame"
    :class="{ stale, meta, reasoning, 'session-message': sessionMessage, compaction, instructions }"
  >
    <div ref="column" class="column"><slot /></div>
  </div>
</template>

<style scoped>
.frame {
  overflow: clip;
  transition: opacity var(--motion-standard) var(--motion-ease);
}

.frame:has(+ .frame) {
  margin-bottom: var(--block-spacing);
}

/* Reasoning sits close above the tool card or reply that follows it. */
.frame.reasoning:has(+ .frame) {
  margin-bottom: var(--reasoning-gap);
}

/* Peer/spawn session cards sit close above a following reasoning block; card-to-card keeps block spacing. */
.frame.session-message:has(+ .frame.reasoning) {
  margin-bottom: var(--session-message-after-gap);
}

/* Compaction dividers and instruction pills have no trailing meta row, so keep a tight gap below. */
.frame.compaction:has(+ .frame),
.frame.instructions:has(+ .frame) {
  margin-bottom: var(--session-message-after-gap);
}

/* A message's last content block sits close above its meta row. */
.frame:has(+ .frame.meta) {
  margin-bottom: var(--meta-gap);
}

/* A meta row's line height already adds breathing room below its text. */
.frame.meta:has(+ .frame) {
  margin-bottom: var(--meta-after-gap);
}

/* Before the last compaction: no longer sent to the model. */
.frame.stale {
  opacity: var(--stale-opacity);
}

.column {
  width: 100%;
  max-width: var(--content-width);
  margin: 0 auto;
  display: flow-root;
}
</style>
