<script setup lang="ts">
// A new thumbnail or lightbox must check the lease, even if another viewer has a URL.
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useChatSession } from '../composables/chatSessionContext.ts'
import { imageCaption, previewErrorKey, useImageLightbox } from '../composables/imageLightboxContext.ts'
import type { ImageRef } from '../model/blocks.ts'
import ImageLightbox from './ImageLightbox.vue'
import Icon from './Icon.vue'
import { THUMBNAIL_MAX_HEIGHT, THUMBNAIL_MAX_WIDTH } from './toolLimits.ts'

const props = defineProps<{ images: ImageRef[]; height?: number }>()

const session = useChatSession()
const sessionLightbox = useImageLightbox()
const { t } = useI18n()
const requests = new Map<number, AbortController>()
const settled = ref<Array<'ready' | 'failed' | undefined>>([])
const open = ref<number>()
const everOpened = ref(false)

const items = computed(() =>
  props.images.map((image, index) => {
    const { id } = image
    const generation = session.imageGeneration
    const url = id && settled.value[index] ? session.storedUrl(id) : undefined
    const code = id ? session.storedError(id) : 'preview_unavailable'
    const unavailable = !url && settled.value[index] === 'failed'
    const error = code || unavailable ? t(previewErrorKey(code ?? 'preview_unavailable')) : undefined
    const decodeFailed = id && url ? () => session.storedFailed(id, url, generation) : undefined
    return { url: url ?? '', caption: imageCaption(image), error, decodeFailed }
  }),
)

async function load(index: number, retry = false): Promise<void> {
  requests.get(index)?.abort()
  settled.value[index] = undefined
  const id = props.images[index]?.id
  if (!id || !session.storedImagesEnabled) return
  const generation = session.imageGeneration
  const controller = new AbortController()
  requests.set(index, controller)
  let failed = false
  try {
    await session.imageUrl(id, retry, controller.signal)
  } catch {
    // The session shares failures and successful retries with the lightbox.
    failed = true
  }
  if (controller.signal.aborted || generation !== session.imageGeneration) return
  if (props.images[index]?.id === id) settled.value[index] = failed ? 'failed' : 'ready'
}

watch(
  [() => props.images, () => session.imageGeneration, () => session.storedImagesEnabled],
  (_, __, onCleanup) => {
    open.value = undefined
    everOpened.value = false
    settled.value = []
    props.images.forEach((_, index) => void load(index))
    onCleanup(() => {
      for (const request of requests.values()) request.abort()
      requests.clear()
    })
  },
  { immediate: true },
)

function decodeFailed(event: Event, index: number): void {
  const image = event.target as HTMLImageElement
  const item = items.value[index]
  if (image.isConnected && image.src === item?.url) item.decodeFailed?.()
}

function openThumb(index: number): void {
  const image = props.images[index]
  if (!image?.id) return
  if (items.value[index]?.error) return void load(index, true)
  if (!items.value[index]?.url) return
  if (sessionLightbox) {
    // ChatView reauthorizes the selection before assigning its src.
    sessionLightbox.open(image)
    return
  }
  everOpened.value = true
  selectStandalone(index)
}

function selectStandalone(index: number): void {
  open.value = index
  void load(index)
}
</script>

<template>
  <div
    class="thumbs"
    :style="{
      '--max-width': height === undefined ? `${THUMBNAIL_MAX_WIDTH}px` : 'none',
      '--max-height': `${height ?? THUMBNAIL_MAX_HEIGHT}px`,
    }"
  >
    <button
      v-for="(item, index) in items"
      :key="index"
      type="button"
      class="thumb"
      :disabled="!images[index]?.id || (!item.url && !item.error)"
      @click="openThumb(index)"
    >
      <img
        v-if="item.url"
        :key="item.url"
        class="picture"
        :src="item.url"
        :alt="item.caption"
        @error="decodeFailed($event, index)"
      />
      <span v-else-if="item.error" class="placeholder failed" role="status">
        {{ item.error }}
        <span v-if="images[index]?.id">{{ t('chat.preview.retry') }}</span>
      </span>
      <span v-else class="placeholder"><Icon icon="image-20" /></span>
      <span v-if="item.url" class="hover"><Icon icon="maximize-20" /></span>
    </button>
    <ImageLightbox
      v-if="everOpened && !sessionLightbox"
      :index="open ?? 0"
      :open="open !== undefined"
      :images="items"
      @update:index="selectStandalone"
      @retry="load($event, true)"
      @close="open = undefined"
    />
  </div>
</template>

<style scoped>
.thumbs {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.thumb {
  position: relative;
  overflow: hidden;
  border-radius: 6px;
  box-shadow: inset 0 0 0 1px var(--border);
  line-height: 0;
}

.picture {
  display: block;
  max-width: var(--max-width);
  max-height: var(--max-height);
}

.placeholder {
  display: grid;
  place-items: center;
  width: var(--max-height);
  height: var(--max-height);
  background: var(--surface);
  color: var(--text-muted);
}

.failed {
  line-height: 1.2;
  font-size: var(--small-font-size);
  overflow-wrap: anywhere;
  overflow-y: auto;
  color: var(--danger-text);
}

.thumb::after {
  position: absolute;
  inset: 0;
  background: rgb(0 0 0 / 0.12);
  content: '';
  opacity: 0;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.hover {
  position: absolute;
  top: 4px;
  right: 4px;
  z-index: 1;
  color: white;
  opacity: 0;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.thumb:hover::after,
.thumb:hover .hover {
  opacity: 1;
}
</style>
