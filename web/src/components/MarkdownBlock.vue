<script setup lang="ts">
// Assistant prose, rendered as Markdown while it streams (MarkdownBlock.qml).
import { computed, inject, shallowRef, useTemplateRef, watchPostEffect } from 'vue'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { useTheme } from '../composables/useTheme.ts'
import { renderPreviewMarkdown } from '../markdown/markdown.ts'
import { useIncrementalMarkdown } from '../markdown/useIncrementalMarkdown.ts'
import type { ImageRef, MarkdownBlock } from '../model/blocks.ts'
import { markdownImageId } from '../model/imagePreviews.ts'
import InlinePreview from './InlinePreview.vue'
import StreamCaret from './StreamCaret.vue'
import type { CaretAnchor } from './StreamCaret.vue'

const props = defineProps<{ block: MarkdownBlock; leaving?: boolean }>()
const session = inject(chatSessionKey, undefined)

const { isDark } = useTheme()
const root = useTemplateRef<HTMLElement>('root')
const preview = computed(() => {
  const { block, leaving } = props
  if (!block.previewReady || block.streaming || leaving || !session?.previewsEnabled) return
  if (block.partIndex === undefined || !block.partText || !block.text.includes('![')) return
  const { key, messageId, partIndex, partText, text } = block
  const { html, images } = renderPreviewMarkdown(text, isDark.value, partText, block.previewContext)
  const entries = images.map<ImageRef>(({ src, alt }, index) => ({
    id: markdownImageId(messageId, partIndex, src),
    token: `${key}:${index}`,
    name: alt,
    mime: '',
    size: null,
    preview: { messageId, partIndex, src },
  }))
  return { html, images, entries, generation: session.previewGeneration }
})

const targets = shallowRef<HTMLElement[]>([])
watchPostEffect(() => {
  const current = preview.value
  if (!current || !root.value) {
    targets.value = []
    return
  }
  session!.setPreviewImages(props.block.key, current.entries)
  targets.value = [...root.value.querySelectorAll<HTMLElement>('span[data-preview]')]
})

const segments = useIncrementalMarkdown(() => ({
  text: preview.value ? '' : props.block.text,
  streaming: props.block.streaming,
  isDark: isDark.value,
}))
// Where the last character of the text ends, relative to the block.
function textEnd(): CaretAnchor | undefined {
  const host = root.value
  if (!host) return undefined
  const walker = document.createTreeWalker(host, NodeFilter.SHOW_TEXT)
  let last: Text | undefined
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (node.parentElement?.closest('annotation')) continue
    if (node.textContent?.trim()) last = node as Text
  }
  if (!last) return undefined
  const range = document.createRange()
  range.setStart(last, last.length - 1)
  range.setEnd(last, last.length)
  const rect = range.getBoundingClientRect()
  const origin = host.getBoundingClientRect()
  return { x: rect.right - origin.left, y: rect.top - origin.top, height: rect.height }
}
</script>

<template>
  <div ref="root" class="markdown">
    <div v-if="preview" :key="block.partText" class="prose">
      <!-- eslint-disable-next-line vue/no-v-html -->
      <div class="prose-segment" v-html="preview.html" />
      <Teleport v-for="(target, i) in targets" :key="`${preview.generation}:${i}`" :to="target">
        <InlinePreview v-if="preview.entries[i]" :image="preview.entries[i]!" :anchor="preview.images[i]!" />
      </Teleport>
    </div>
    <div v-else class="prose">
      <!-- eslint-disable-next-line vue/no-v-html -->
      <div v-for="seg in segments" :key="seg.key" class="prose-segment" v-html="seg.html" />
    </div>
    <StreamCaret v-if="block.streaming" :anchor="textEnd" />
  </div>
</template>

<style scoped>
.markdown {
  position: relative;
}
</style>
