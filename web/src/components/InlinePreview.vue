<script setup lang="ts">
import { computed, inject, onBeforeUnmount, onMounted, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { paneVisibleKey, useChatSession } from '../composables/chatSessionContext.ts'
import { previewErrorKey, useImageLightbox } from '../composables/imageLightboxContext.ts'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import { useImageMenu } from '../composables/useImageMenu.ts'
import { safeLink, type PreviewAnchor } from '../markdown/markdown.ts'
import type { ImageRef } from '../model/blocks.ts'
import { motion } from '../theme/generated/motion.ts'
import ContextMenu from './ContextMenu.vue'
import { THUMBNAIL_MAX_HEIGHT, THUMBNAIL_MAX_WIDTH } from './toolLimits.ts'

const props = defineProps<{ image: ImageRef; anchor: PreviewAnchor }>()
const session = useChatSession()
const paneVisible = inject(paneVisibleKey, ref(true))
const generation = session.previewGeneration
const lightbox = useImageLightbox()
const { t } = useI18n()
const { copied, copy } = useCopyFeedback(() => navigator.clipboard.writeText(props.anchor.src), motion.slow)
const {
  menu: imageMenu,
  open: openImageMenu,
  close: closeImageMenu,
  cancel: cancelImageMenu,
} = useImageMenu()
const root = useTemplateRef<HTMLElement>('root')
const alt = computed(() => props.anchor.alt || t('chat.preview.image'))
const source = computed(() => {
  if (/^https?:\/\//i.test(props.anchor.src)) return safeLink(props.anchor.src)
  return undefined
})
const ready = ref(false)
const url = computed(() => (ready.value ? session.previewUrl(props.image.id!) : undefined))
const failure = ref('')
const error = computed(() => session.previewError(props.image.id!) ?? failure.value)
const visible = ref(false)
// IntersectionObserver still reports thumbnails behind the lightbox as visible.
const exposed = computed(() => visible.value && !lightbox?.isOpen)
let request: AbortController | undefined

async function loadPreview(retry = false): Promise<void> {
  if (!exposed.value || !paneVisible.value || document.hidden) return
  const id = props.image.id!
  const revision = session.imageRevision(id)
  const { messageId, partIndex, src } = props.image.preview!
  request?.abort()
  request = new AbortController()
  const { signal } = request
  ready.value = false
  failure.value = ''
  let failed = false
  try {
    await session.markdownImageUrl(messageId, partIndex, src, retry, signal)
  } catch {
    failed = true
  }
  if (signal.aborted || !exposed.value || !paneVisible.value || document.hidden) return
  if (session.previewGeneration !== generation || props.image.id !== id) return
  if (session.imageRevision(id) !== revision) return
  if (failed && !session.previewError(id)) failure.value = 'preview_unavailable'
  else ready.value = true
}

function activate(): void {
  // The lightbox opens on a placeholder and checks the lease again before rendering.
  if (!exposed.value || !paneVisible.value || document.hidden) return
  if (url.value) lightbox?.open(props.image)
  else if (error.value) void loadPreview(true)
}

function onImageMenu(event: MouseEvent): void {
  const id = props.image.id
  const currentUrl = url.value
  if (!id || !currentUrl || !exposed.value || !paneVisible.value || document.hidden) return
  if (session.previewGeneration !== generation) return
  const revision = session.imageRevision(id)
  const isCurrent = (): boolean =>
    exposed.value &&
    paneVisible.value &&
    !document.hidden &&
    session.previewGeneration === generation &&
    props.image.id === id &&
    session.imageRevision(id) === revision &&
    ready.value &&
    session.previewUrl(id) === currentUrl
  openImageMenu(
    event,
    {
      kind: 'bitmap',
      name: props.image.name ?? undefined,
      read: (signal) => session.readImageForExport(id, currentUrl, signal),
    },
    isCurrent,
  )
}

function decodeFailed(event: Event): void {
  if (!exposed.value || !paneVisible.value || document.hidden) return
  const image = event.target as HTMLImageElement
  if (image.isConnected && image.src === url.value) {
    cancelImageMenu()
    if (session.previewDecodeFailed(props.image.id!, image.src, generation, true)) {
      void loadPreview(true)
    }
  }
}

let observer: IntersectionObserver | undefined

function observe(): void {
  visible.value = false
  observer?.disconnect()
  observer = undefined
  if (!paneVisible.value || document.hidden || !root.value) {
    cancelImageMenu()
    request?.abort()
    request = undefined
    ready.value = false
    failure.value = ''
    return
  }
  const batch = new IntersectionObserver((entries) => {
    if (batch !== observer || !paneVisible.value || document.hidden) return
    for (const entry of entries) visible.value = entry.isIntersecting
  })
  observer = batch
  batch.observe(root.value)
}

watch(paneVisible, observe)
watch(
  [exposed, () => props.image, () => session.imageRevision(props.image.id!)],
  ([shown, image, revision], [wasShown, previous, oldRevision]) => {
    // Ignore cosmetic rerenders, including while a request is still pending.
    if (shown && wasShown && image.id === previous.id && revision === oldRevision) return
    request?.abort()
    request = undefined
    const unchanged = image.id === previous.id && revision === oldRevision
    if (!unchanged) {
      cancelImageMenu()
      ready.value = false
      failure.value = ''
      if (image.id === previous.id && oldRevision > 0 && revision === 0) return
    }
    if (!shown) {
      cancelImageMenu()
      if (!paneVisible.value || document.hidden || !ready.value || !session.previewUrl(image.id!)) {
        ready.value = false
        failure.value = ''
      }
      return
    }
    if (unchanged && ready.value && session.previewGeneration === generation) {
      const controller = new AbortController()
      if (session.retainPreviewImage(image.id!, controller.signal)) {
        request = controller
        return
      }
    }
    void loadPreview()
  },
)

watch(
  () => session.previewGeneration,
  () => cancelImageMenu(),
)

onMounted(() => {
  observe()
  document.addEventListener('visibilitychange', observe)
})

onBeforeUnmount(() => {
  cancelImageMenu()
  document.removeEventListener('visibilitychange', observe)
  request?.abort()
  observer?.disconnect()
  observer = undefined
})
</script>

<template>
  <span ref="root" class="inline-preview" :title="anchor.title || undefined">
    <!-- Keep the focus target when the lightbox evicts this thumbnail. -->
    <button
      type="button"
      :class="{ 'preview-thumb': url, retry: error }"
      :aria-disabled="!url && !error"
      :tabindex="url || error ? 0 : -1"
      @click="activate"
      @contextmenu="onImageMenu"
    >
      <template v-if="url">
        <img :key="url" :src="url" :alt="alt" @error="decodeFailed" />
        <span class="selection" aria-hidden="true">{{ alt }}</span>
      </template>
      <span v-else role="status">
        {{ alt }} · {{ error ? t(previewErrorKey(error)) : t('chat.preview.loading') }}
        <span v-if="error" class="retry-label">{{ t('chat.preview.retry') }}</span>
      </span>
    </button>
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
    <ContextMenu
      v-if="imageMenu"
      :x="imageMenu.x"
      :y="imageMenu.y"
      :items="imageMenu.items"
      @close="closeImageMenu"
    />
  </span>
</template>

<style scoped>
.inline-preview {
  display: inline-grid;
  grid-template-columns: minmax(0, 1fr);
  grid-template-rows: v-bind('`${THUMBNAIL_MAX_HEIGHT}px`') auto;
  align-items: center;
  width: v-bind('`${THUMBNAIL_MAX_WIDTH}px`');
  max-width: 100%;
  vertical-align: middle;
  gap: 4px;
  overflow-wrap: anywhere;
  color: var(--text-muted);
}

.inline-preview > button {
  max-height: 100%;
  overflow-y: auto;
}

.preview-thumb {
  position: relative;
  justify-self: start;
  max-width: 100%;
  cursor: zoom-in;
}

.preview-thumb img {
  display: block;
  max-width: 100%;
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
.retry-label {
  color: var(--accent);
  text-decoration: underline;
  cursor: pointer;
}
</style>
