<script setup lang="ts">
// One conversation row: the frame, and the component for the block's kind.
import { onBeforeUnmount, onMounted, useTemplateRef, watch } from 'vue'
import type { Block } from '../model/blocks.ts'
import { isMermaidLanguage, isSvgLanguage } from '../model/richSegments.ts'
import { cssEasing } from '../motion/cssEasing.ts'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'
import { motion } from '../theme/generated/motion.ts'
import BlockFrame from './BlockFrame.vue'
import CodeBlock from './CodeBlock.vue'
import CompactionBlock from './CompactionBlock.vue'
import ErrorBlock from './ErrorBlock.vue'
import InstructionsBlock from './InstructionsBlock.vue'
import MarkdownBlock from './MarkdownBlock.vue'
import MathBlock from './MathBlock.vue'
import MermaidBlock from './MermaidBlock.vue'
import MetaRow from './MetaRow.vue'
import ReasoningBlock from './ReasoningBlock.vue'
import SvgBlock from './SvgBlock.vue'
import ToolBlock from './ToolBlock.vue'
import UserBlock from './UserBlock.vue'

const props = withDefaults(
  defineProps<{ block: Block; fresh: boolean; leaving: boolean; fadeOnly?: boolean }>(),
  { fadeOnly: false },
)
const emit = defineEmits<{ gone: [] }>()

const frame = useTemplateRef<InstanceType<typeof BlockFrame>>('frame')

let mounted = false
let exitStarted = false
let exitRun = 0
let activeAnimation: Animation | undefined

function cancelExit(): void {
  exitRun += 1
  activeAnimation?.cancel()
  activeAnimation = undefined
}

// A removed block fades out, then its height closes so the rows below move up with it.
async function runExit(): Promise<void> {
  if (exitStarted || !props.leaving) return
  exitStarted = true
  const run = ++exitRun
  if (document.hidden || prefersReducedMotion()) {
    emit('gone')
    return
  }
  const element = frame.value?.$el as HTMLElement | undefined
  if (!element) {
    emit('gone')
    return
  }
  try {
    if (props.fadeOnly) {
      activeAnimation = element.animate(
        [
          { opacity: 1, transform: 'translateY(0px)' },
          { opacity: 0, transform: 'translateY(8px)' },
        ],
        { duration: motion.quick, easing: cssEasing('--motion-ease'), fill: 'forwards' },
      )
      await activeAnimation.finished
    } else {
      const marginBottom = getComputedStyle(element).marginBottom
      activeAnimation = element.animate([{ opacity: 1 }, { opacity: 0 }], {
        duration: motion.quick,
        fill: 'forwards',
      })
      await activeAnimation.finished
      if (!mounted || run !== exitRun) return
      activeAnimation = element.animate(
        [
          { height: `${element.offsetHeight}px`, marginBottom },
          { height: '0px', marginBottom: '0px' },
        ],
        { duration: motion.standard, easing: cssEasing('--motion-ease'), fill: 'forwards' },
      )
      await activeAnimation.finished
    }
  } catch (error) {
    if (!(error instanceof DOMException && error.name === 'AbortError')) throw error
  } finally {
    if (run === exitRun) activeAnimation = undefined
  }
  if (mounted && run === exitRun) emit('gone')
}

onMounted(() => {
  mounted = true
  if (props.leaving) void runExit()
})

onBeforeUnmount(() => {
  mounted = false
  cancelExit()
})

watch(
  () => props.leaving,
  (isLeaving) => {
    if (!isLeaving) {
      exitStarted = false
      cancelExit()
      return
    }
    if (mounted) void runExit()
  },
  { flush: 'post' },
)
</script>

<template>
  <BlockFrame
    ref="frame"
    :streaming="block.streaming && !leaving"
    :fresh="fresh"
    :stale="block.stale"
    :meta="block.kind === 'meta'"
    :reasoning="block.kind === 'reasoning'"
    :session-message="block.kind === 'user' && (block.source === 'peer' || block.source === 'spawn')"
    :compaction="block.kind === 'compaction'"
    :instructions="block.kind === 'instructions'"
  >
    <UserBlock v-if="block.kind === 'user'" :block="block" :fresh="fresh" />
    <ReasoningBlock v-else-if="block.kind === 'reasoning'" :block="block" />
    <MarkdownBlock v-else-if="block.kind === 'markdown'" :block="block" :leaving="leaving" />
    <MathBlock v-else-if="block.kind === 'math'" :block="block" />
    <MermaidBlock v-else-if="block.kind === 'code' && isMermaidLanguage(block.language)" :block="block" />
    <SvgBlock v-else-if="block.kind === 'code' && isSvgLanguage(block.language)" :block="block" />
    <CodeBlock v-else-if="block.kind === 'code'" :block="block" />
    <ToolBlock v-else-if="block.kind === 'tool'" :block="block" />
    <MetaRow v-else-if="block.kind === 'meta'" :block="block" />
    <CompactionBlock v-else-if="block.kind === 'compaction'" :block="block" />
    <InstructionsBlock v-else-if="block.kind === 'instructions'" :block="block" />
    <ErrorBlock v-else :block="block" :fresh="fresh" />
  </BlockFrame>
</template>
