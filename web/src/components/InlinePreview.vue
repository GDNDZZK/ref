<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useChatSession } from '../composables/chatSessionContext.ts'
import { previewErrorKey, useImageLightbox } from '../composables/imageLightboxContext.ts'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import { safeLink, type PreviewAnchor } from '../markdown/markdown.ts'
import type { ImageRef } from '../model/blocks.ts'
import { motion } from '../theme/generated/motion.ts'
import { THUMBNAIL_MAX_HEIGHT, THUMBNAIL_MAX_WIDTH } from './toolLimits.ts'

const props = defineProps<{ image: ImageRef; anchor: PreviewAnchor }>()
const session = useChatSession()
const lightbox = useImageLightbox()
const { t } = useI18n()
const { copied, copy } = useCopyFeedback(() => navigator.clipboard.writeText(props.anchor.src), motion.slow)
const root = useTemplateRef<HTMLElement>('root')
const alt = computed(() => props.anchor.alt || t('chat.preview.image'))
const source = computed(() => {
  if (/^https?:\/\//i.test(props.anchor.src)) return safeLink(props.anchor.src)
  return undefined
})
const url = computed(() => session.previewUrl(props.image.id!))
const failure = ref('')
const error = computed(() => session.previewError(props.image.id!) ?? failure.value)
const visible = ref(false)
let request: AbortController | undefined

async function loadPreview(retry = false): Promise<void> {
  if (!visible.value || document.hidden || url.value) return
  const { messageId, partIndex, src } = props.image.preview!
  request?.abort()
  request = new AbortController()
  const { signal } = request
  failure.value = ''
  try {
    await session.markdownImageUrl(messageId, partIndex, src, retry, signal)
  } catch {
    if (!signal.aborted && !session.previewError(props.image.id!)) failure.value = 'preview_unavailable'
  }
}

const observer = new IntersectionObserver((entries) => {
  for (const entry of entries) visible.value = entry.isIntersecting
})

function observe(): void {
  visible.value = false
  observer.disconnect()
  if (!document.hidden) observer.observe(root.value!)
}

watch([visible, () => props.image.id], () => {
  request?.abort()
  if (visible.value) void loadPreview()
})

onMounted(() => {
  observe()
  document.addEventListener('visibilitychange', observe)
})

onBeforeUnmount(() => {
  document.removeEventListener('visibilitychange', observe)
  request?.abort()
  observer.disconnect()
})
</script>

<template>
  <span ref="root" class="inline-preview" :title="anchor.title || undefined">
    <button v-if="url" type="button" class="preview-thumb" @click="lightbox?.open(image)">
      <img :src="url" :alt="alt" />
      <span class="selection" aria-hidden="true">{{ alt }}</span>
    </button>
    <span v-else role="status">
      {{ alt }} · {{ error ? t(previewErrorKey(error)) : t('chat.preview.loading') }}
      <button v-if="error" type="button" class="retry" @click="loadPreview(true)">
        {{ t('chat.preview.retry') }}
      </button>
    </span>
    <span class="actions">
      <a v-if="source" :href="source" :title="source" target="_blank" rel="noopener noreferrer">
        {{ t('chat.preview.source') }}
      </a>
      <button type="button" @click="copy">
        {{ copied ? t('chat.preview.copied') : t('chat.preview.copy') }}
      </button>
      <a
        v-if="anchor.outerHref"
        :href="anchor.outerHref"
        :title="anchor.outerHref"
        target="_blank"
        rel="noopener noreferrer"
      >
        {{ t('chat.preview.link') }}
      </a>
    </span>
  </span>
</template>

<style scoped>
.inline-preview {
  display: inline-grid;
  max-width: 100%;
  vertical-align: middle;
  gap: 4px;
  overflow-wrap: anywhere;
  color: var(--text-muted);
}

.preview-thumb {
  position: relative;
  justify-self: start;
  max-width: 100%;
  cursor: zoom-in;
}

.preview-thumb img {
  display: block;
  max-width: min(100%, v-bind('`${THUMBNAIL_MAX_WIDTH}px`'));
  max-height: v-bind('`${THUMBNAIL_MAX_HEIGHT}px`');
  border-radius: 6px;
}

.selection {
  position: absolute;
  inset: 0;
  overflow: hidden;
  opacity: 0;
  user-select: text;
}

.actions {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  font-size: var(--small-font-size);
  user-select: none;
}

.actions button,
.retry {
  color: var(--accent);
  text-decoration: underline;
  cursor: pointer;
}
</style>
