<script setup lang="ts">
// Reuse cached global image URLs and silently retry once if an image load fails.
import { computed, inject, onBeforeUnmount, onMounted, ref, shallowReactive, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { paneVisibleKey, useChatSession } from '../composables/chatSessionContext.ts'
import { ImageExportError, type ExportImage } from '../composables/imageExport.ts'
import { imageCaption, previewErrorKey, useImageLightbox } from '../composables/imageLightboxContext.ts'
import { useImageMenu } from '../composables/useImageMenu.ts'
import type { ImageRef } from '../model/blocks.ts'
import ContextMenu from './ContextMenu.vue'
import ImageLightbox, { type LightboxItem } from './ImageLightbox.vue'
import Icon from './Icon.vue'
import { THUMBNAIL_MAX_HEIGHT, THUMBNAIL_MAX_WIDTH } from './toolLimits.ts'

const props = withDefaults(defineProps<{ images: ImageRef[]; height?: number; active?: boolean }>(), {
  height: undefined,
  active: true,
})
const session = useChatSession()
const sessionLightbox = useImageLightbox()
const paneVisible = inject(paneVisibleKey, ref(true))
const pageVisible = ref(!document.hidden)
const enabled = computed(() => props.active && paneVisible.value && session.storedImagesEnabled)
const exposed = computed(() => enabled.value && pageVisible.value)
const { t } = useI18n()
const {
  menu: imageMenu,
  open: openImageMenu,
  close: closeImageMenu,
  cancel: cancelImageMenu,
} = useImageMenu()
const open = ref<number>()
const everOpened = ref(false)

// A standalone selection and its opener can retain the same image independently.
type Viewer = number | 'selection'
interface ViewerRequest {
  index: number
  id: string
  generation: number
  revision: number
  controller: AbortController
}
interface SettledViewer {
  status: 'ready' | 'failed'
  id: string
  generation: number
  revision: number
}
const requests = new Map<Viewer, ViewerRequest>()
const settled = shallowReactive(new Map<Viewer, SettledViewer>())
const elements = new Map<number, Element>()
const indices = new WeakMap<Element, number>()
const visible = new Set<number>()
let observer: IntersectionObserver | undefined

function isViewerCurrent(
  viewer: Viewer,
  index: number,
  id: string,
  url: string,
  generation: number,
  revision: number,
): boolean {
  if (!viewerExposed(viewer, index)) return false
  if (props.images[index]?.id !== id) return false
  if (session.imageGeneration !== generation || session.imageRevision(id) !== revision) return false
  if (!bound(id)) return false
  const entry = settled.get(viewer)
  if (!entry || entry.status !== 'ready' || entry.id !== id) return false
  if (entry.generation !== generation || entry.revision !== revision) return false
  return session.storedUrl(id) === url
}

function viewerItem(image: ImageRef, index: number, viewer: Viewer): LightboxItem {
  const { id } = image
  const generation = session.imageGeneration
  const entry = settled.get(viewer)
  const revision = id ? session.imageRevision(id) : 0
  const matches =
    entry !== undefined &&
    id !== undefined &&
    entry.id === id &&
    entry.generation === generation &&
    entry.revision === revision &&
    bound(id)
  const status = matches ? entry?.status : undefined
  const url = id && status ? session.storedUrl(id) : undefined
  const code = id ? status && session.storedError(id) : 'preview_unavailable'
  const unavailable = !url && status === 'failed'
  const error = code || unavailable ? t(previewErrorKey(code ?? 'preview_unavailable')) : undefined
  const decodeFailed =
    id && url
      ? () => {
          if (!viewerExposed(viewer, index)) return
          if (session.storedFailed(id, url, generation, true)) void load(index, true, viewer)
        }
      : undefined
  const exportImage: ExportImage | undefined =
    id && url && status === 'ready'
      ? {
          kind: 'bitmap',
          name: image.name ?? undefined,
          read: async (signal: AbortSignal) => {
            if (!isViewerCurrent(viewer, index, id, url, generation, revision)) {
              throw new ImageExportError('expired')
            }
            const blob = await session.readImageForExport(id, url, signal)
            if (!signal.aborted && !isViewerCurrent(viewer, index, id, url, generation, revision)) {
              throw new ImageExportError('expired')
            }
            return blob
          },
        }
      : undefined
  return { url: url ?? '', caption: imageCaption(image), error, decodeFailed, exportImage }
}

const items = computed(() => props.images.map((image, index) => viewerItem(image, index, index)))
const standaloneItems = computed(() =>
  props.images.map((image, index) =>
    index === open.value ? viewerItem(image, index, 'selection') : { caption: imageCaption(image), url: '' },
  ),
)

function release(viewer: Viewer): void {
  requests.get(viewer)?.controller.abort()
  requests.delete(viewer)
  settled.delete(viewer)
}

function detach(viewer: Viewer): void {
  requests.get(viewer)?.controller.abort()
  requests.delete(viewer)
  const entry = settled.get(viewer)
  if (entry && (entry.status !== 'ready' || !session.storedUrl(entry.id))) {
    settled.delete(viewer)
  }
}

function bound(id: ImageRef['id'] | undefined): boolean {
  return !!id && session.storedImageBound(id, true)
}

function viewing(viewer: Viewer, index: number): boolean {
  return (
    exposed.value &&
    (viewer === 'selection' ? open.value === index : visible.has(index)) &&
    bound(props.images[index]?.id)
  )
}

function viewerExposed(viewer: Viewer, index: number): boolean {
  if (!viewing(viewer, index)) return false
  if (viewer !== 'selection' && (sessionLightbox?.isOpen || open.value !== undefined)) return false
  return true
}

async function load(index: number, retry = false, viewer: Viewer = index): Promise<void> {
  release(viewer)
  const id = props.images[index]?.id
  if (!id || !viewing(viewer, index)) return
  const generation = session.imageGeneration
  const revision = session.imageRevision(id)
  const controller = new AbortController()
  requests.set(viewer, { index, id, generation, revision, controller })
  let failed = false
  try {
    await session.imageUrl(id, retry, controller.signal)
  } catch {
    // The session shares failures and successful retries with the lightbox.
    failed = true
  }
  if (controller.signal.aborted || !viewing(viewer, index) || props.images[index]?.id !== id) return
  if (generation !== session.imageGeneration || revision !== session.imageRevision(id)) return
  settled.set(viewer, { status: failed ? 'failed' : 'ready', id, generation, revision })
}

function syncViewer(index: number, viewer: Viewer = index): void {
  const id = props.images[index]?.id
  if (!id || !viewing(viewer, index)) return release(viewer)
  const generation = session.imageGeneration
  const revision = session.imageRevision(id)
  const current = requests.get(viewer)
  if (current?.index === index && current.id === id && current.generation === generation) {
    if (current.revision === revision) return
    // Removal forgets a positive revision before the transcript drops the old block.
    if (revision === 0) return release(viewer)
  }
  const previous = settled.get(viewer)
  if (previous?.id === id && previous.generation === generation && previous.revision > 0 && revision === 0) {
    return release(viewer)
  }
  if (
    viewer !== 'selection' &&
    previous?.status === 'ready' &&
    previous.id === id &&
    previous.generation === generation &&
    previous.revision === revision
  ) {
    const controller = new AbortController()
    if (session.retainStoredImage(id, controller.signal)) {
      requests.set(viewer, { index, id, generation, revision, controller })
      return
    }
  }
  void load(index, false, viewer)
}

function observeThumb(index: number, el: Element | null): void {
  const previous = elements.get(index)
  if (previous === el) return
  if (previous) {
    observer?.unobserve(previous)
    indices.delete(previous)
    elements.delete(index)
    visible.delete(index)
    release(index)
  }
  if (el) {
    elements.set(index, el)
    indices.set(el, index)
    observer?.observe(el)
  }
}

watch(
  exposed,
  (shown, _, onCleanup) => {
    if (!shown) return
    const batch = new IntersectionObserver((entries) => {
      if (observer !== batch || !exposed.value) return
      // Drop leavers before entrants compete for the same memory budget.
      const entering = new Set<number>()
      for (const entry of entries) {
        const index = indices.get(entry.target)
        if (index === undefined) continue
        if (entry.isIntersecting) entering.add(index)
        else {
          entering.delete(index)
          visible.delete(index)
          detach(index)
        }
      }
      for (const index of entering) {
        visible.add(index)
        syncViewer(index)
      }
    })
    observer = batch
    for (const el of elements.values()) batch.observe(el)
    onCleanup(() => {
      cancelImageMenu()
      batch.disconnect()
      observer = undefined
      for (const viewer of new Set([...visible, ...requests.keys(), ...settled.keys()])) {
        release(viewer)
      }
      visible.clear()
      release('selection')
    })
  },
  { immediate: true, flush: 'sync' },
)

watch([enabled, () => session.imageGeneration], () => {
  cancelImageMenu()
  open.value = undefined
  everOpened.value = false
})
watch(
  [
    // A first binding and an absent one can both have revision zero.
    () => props.images.map(({ id }) => [id, id && session.imageRevision(id), bound(id)]),
    () => session.imageGeneration,
    open,
    exposed,
  ],
  () => {
    for (const viewer of [...settled.keys()]) {
      if (viewer === 'selection' || visible.has(viewer)) continue
      const entry = settled.get(viewer)
      const id = props.images[viewer]?.id
      if (
        !entry ||
        !id ||
        entry.id !== id ||
        entry.generation !== session.imageGeneration ||
        entry.revision !== session.imageRevision(id) ||
        !bound(id)
      ) {
        release(viewer)
      }
    }
    for (const index of visible) syncViewer(index)
    const index = open.value
    if (index !== undefined && bound(props.images[index]?.id)) syncViewer(index, 'selection')
    else {
      open.value = undefined
      release('selection')
    }
  },
)

function visibilityChanged(): void {
  pageVisible.value = !document.hidden
}

onMounted(() => document.addEventListener('visibilitychange', visibilityChanged))
onBeforeUnmount(() => document.removeEventListener('visibilitychange', visibilityChanged))

function decodeFailed(event: Event, index: number): void {
  const image = event.target as HTMLImageElement
  const item = items.value[index]
  if (image.isConnected && image.src === item?.url) item.decodeFailed?.()
}

function openThumb(index: number): void {
  const image = props.images[index]
  if (!image?.id || !viewing(index, index)) return
  if (items.value[index]?.error) return void load(index, true)
  if (!items.value[index]?.url) return
  cancelImageMenu()
  if (sessionLightbox) {
    // ChatView reauthorizes the selection before assigning its src.
    sessionLightbox.open(image)
    return
  }
  everOpened.value = true
  selectStandalone(index)
}

function onImageMenu(event: MouseEvent, index: number): void {
  const image = props.images[index]
  const item = items.value[index]
  if (!image?.id || !item?.url || !item.exportImage) return
  const id = image.id
  const url = item.url
  const generation = session.imageGeneration
  const revision = session.imageRevision(id)
  if (!isViewerCurrent(index, index, id, url, generation, revision)) return
  openImageMenu(event, item.exportImage, () => isViewerCurrent(index, index, id, url, generation, revision))
}

function selectStandalone(index: number): void {
  open.value = index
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
    <!-- Keep the opener focusable when its picture leaves the viewport under the lightbox. -->
    <button
      v-for="(item, index) in items"
      :key="index"
      :ref="(el) => observeThumb(index, el as Element | null)"
      type="button"
      class="thumb"
      :aria-disabled="!images[index]?.id || (!item.url && !item.error)"
      :tabindex="images[index]?.id && (item.url || item.error) ? 0 : -1"
      @click="openThumb(index)"
      @contextmenu="onImageMenu($event, index)"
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
      :images="standaloneItems"
      @update:index="selectStandalone"
      @retry="load($event, true, 'selection')"
      @close="open = undefined"
    />
    <ContextMenu
      v-if="imageMenu"
      :x="imageMenu.x"
      :y="imageMenu.y"
      :items="imageMenu.items"
      @close="closeImageMenu"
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
