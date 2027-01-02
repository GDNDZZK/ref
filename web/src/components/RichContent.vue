<script setup lang="ts">
// Renders arbitrary complete text with the same Markdown, math, code highlighting and Mermaid
// pipeline used for assistant messages.
import { computed } from 'vue'
import type {
  CodeBlock as CodeBlockModel,
  MarkdownBlock as MarkdownBlockModel,
  MathBlock as MathBlockModel,
} from '../model/blocks.ts'
import { isMermaidLanguage, isSvgLanguage, splitRichSegments } from '../model/richSegments.ts'
import CodeBlock from './CodeBlock.vue'
import MarkdownBlock from './MarkdownBlock.vue'
import MathBlock from './MathBlock.vue'
import MermaidBlock from './MermaidBlock.vue'
import SvgBlock from './SvgBlock.vue'
const props = withDefaults(
  defineProps<{
    text: string
    keyPrefix: string
    messageId?: string
    stale?: boolean
  }>(),
  {
    messageId: '',
    stale: false,
  },
)

type RichBlock = MarkdownBlockModel | CodeBlockModel | MathBlockModel

const blocks = computed<RichBlock[]>(() =>
  splitRichSegments(props.text).map((segment, index) => {
    const base = {
      key: `${props.keyPrefix}:rich:${index}`,
      messageId: props.messageId,
      streaming: false,
      stale: props.stale,
      text: segment.text,
    }
    if (segment.kind === 'code') {
      return { ...base, kind: 'code', language: segment.language, fenceClosed: segment.closed === true }
    }
    if (segment.kind === 'math') return { ...base, kind: 'math' }
    return { ...base, kind: 'markdown' }
  }),
)
</script>

<template>
  <div class="rich-content">
    <template v-for="block in blocks" :key="block.key">
      <MarkdownBlock v-if="block.kind === 'markdown'" :block="block" />
      <MathBlock v-else-if="block.kind === 'math'" :block="block" />
      <MermaidBlock v-else-if="isMermaidLanguage(block.language)" :block="block" />
      <SvgBlock v-else-if="isSvgLanguage(block.language)" :block="block" />
      <CodeBlock v-else :block="block" />
    </template>
  </div>
</template>

<style scoped>
.rich-content {
  display: flex;
  flex-direction: column;
  gap: var(--block-gap, 10px);
  min-width: 0;
  width: 100%;
}
</style>
