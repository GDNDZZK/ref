<script setup lang="ts">
// Shared card shell for rendered diagrams (Mermaid and static SVG): header actions, source toggle,
// image preview, error fallback, and lazy ImageLightbox integration.
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { ExportImage } from '../composables/imageExport.ts'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import { useImageMenu } from '../composables/useImageMenu.ts'
import type { CodeBlock } from '../model/blocks.ts'
import { colors } from '../theme/generated/theme.ts'
import ContextMenu from './ContextMenu.vue'
import Icon from './Icon.vue'
import ImageLightbox, { type LightboxItem } from './ImageLightbox.vue'
import TextButton from './TextButton.vue'

export interface DiagramImage {
  url: string
  svg: string
  width: number
  height: number
  background?: string
}

const props = withDefaults(
  defineProps<{
    block: CodeBlock
    kind: 'mermaid' | 'svg'
    diagram?: DiagramImage
    showingSource: boolean
    canToggle: boolean
    error?: string
    svgBackdrop?: 'light' | 'dark'
  }>(),
  {
    diagram: undefined,
    error: undefined,
    svgBackdrop: undefined,
  },
)

const emit = defineEmits<{
  toggle: []
  toggleBackdrop: []
  imageLoaded: [url: string]
  decodeFailed: [url: string]
}>()

const COPIED_SHOWN_MS = 1500

const { t } = useI18n()
const { copied, copy } = useCopyFeedback(
  () => navigator.clipboard.writeText(props.block.text),
  COPIED_SHOWN_MS,
)
const {
  menu: imageMenu,
  open: openImageMenu,
  close: closeImageMenu,
  cancel: cancelImageMenu,
} = useImageMenu()

const lightboxOpen = ref(false)
const lightboxEverOpened = ref(false)
const imageReady = ref(false)
const loadedUrl = ref<string | undefined>(undefined)

const label = computed(() => props.block.language || props.kind)
const showingDiagram = computed(() => props.diagram !== undefined && !props.showingSource)
const canOpenLightbox = computed(() => showingDiagram.value && (props.kind === 'mermaid' || imageReady.value))
const showBackdropToggle = computed(
  () => props.kind === 'svg' && showingDiagram.value && props.svgBackdrop !== undefined,
)
const backdropLabel = computed(() =>
  props.svgBackdrop === 'dark' ? t('code.lightBackground') : t('code.darkBackground'),
)
const containerClasses = computed(() => {
  if (props.kind !== 'svg' || !props.svgBackdrop) return undefined
  return props.svgBackdrop === 'light' ? 'svg-backdrop-light' : 'svg-backdrop-dark'
})
const containerStyle = computed(() => {
  if (props.kind !== 'svg') return undefined
  return {
    '--svg-backdrop-light': colors.light.background,
    '--svg-backdrop-dark': colors.dark.background,
  }
})

const diagramExport = computed<Exclude<ExportImage, { kind: 'bitmap' }> | undefined>(() => {
  const current = props.diagram
  if (!current || !current.svg) return undefined
  const background =
    props.kind === 'svg'
      ? colors[props.svgBackdrop ?? 'light'].background
      : (current.background ?? colors.light.background)
  return {
    kind: props.kind,
    svg: current.svg,
    width: current.width,
    height: current.height,
    background,
  }
})

const diagramLightboxItems = computed<readonly LightboxItem[]>(() => {
  const current = props.diagram
  if (!current) return []
  const url = current.url
  return [
    {
      url,
      caption: label.value,
      svgBackdrop: props.kind === 'svg' ? props.svgBackdrop : undefined,
      exportImage: diagramExport.value,
      decodeFailed:
        props.kind === 'svg'
          ? () => {
              lightboxOpen.value = false
              emit('decodeFailed', url)
            }
          : undefined,
    },
  ]
})

watch(
  () => props.block.key,
  () => {
    lightboxOpen.value = false
    imageReady.value = false
    loadedUrl.value = undefined
    cancelImageMenu()
  },
)

watch(
  () => props.diagram?.url,
  (url) => {
    imageReady.value = false
    loadedUrl.value = undefined
    cancelImageMenu()
    if (!url) lightboxOpen.value = false
  },
)

watch(
  [() => props.showingSource, () => props.svgBackdrop, () => props.diagram?.background],
  () => {
    cancelImageMenu()
  },
)

function matchesCurrentUrl(image: HTMLImageElement, url: string): boolean {
  return image.getAttribute('src') === url || image.src === url
}

function onImageLoad(event: Event): void {
  const image = event.target as HTMLImageElement
  const url = props.diagram?.url
  if (!url || !image.isConnected) return
  if (matchesCurrentUrl(image, url)) {
    imageReady.value = true
    loadedUrl.value = url
    emit('imageLoaded', url)
  }
}

function onImageError(event: Event): void {
  const image = event.target as HTMLImageElement
  const url = props.diagram?.url
  if (!url || !image.isConnected) return
  if (!matchesCurrentUrl(image, url)) return
  imageReady.value = false
  loadedUrl.value = undefined
  lightboxOpen.value = false
  cancelImageMenu()
  emit('decodeFailed', url)
}

function onImageMenu(event: MouseEvent): void {
  if (!(event.target instanceof HTMLImageElement)) return
  const current = props.diagram
  const descriptor = diagramExport.value
  if (!showingDiagram.value || !imageReady.value || !current || !descriptor) return
  if (loadedUrl.value !== current.url) return
  const capturedUrl = current.url
  const capturedKey = props.block.key
  const capturedBackdrop = props.svgBackdrop
  const capturedBg = descriptor.background
  openImageMenu(
    event,
    descriptor,
    () =>
      showingDiagram.value &&
      imageReady.value &&
      loadedUrl.value === capturedUrl &&
      props.block.key === capturedKey &&
      props.diagram?.url === capturedUrl &&
      props.svgBackdrop === capturedBackdrop &&
      diagramExport.value?.background === capturedBg,
  )
}

function openLightbox(): void {
  if (!canOpenLightbox.value) return
  cancelImageMenu()
  lightboxEverOpened.value = true
  lightboxOpen.value = true
}
</script>

<template>
  <div class="diagram-card" :class="kind === 'mermaid' ? 'mermaid-block' : 'svg-block'">
    <div class="header">
      <span class="language">{{ label }}</span>
      <div class="actions">
        <TextButton
          v-if="showBackdropToggle"
          class="backdrop-toggle"
          :label="backdropLabel"
          :aria-label="backdropLabel"
          @click="emit('toggleBackdrop')"
        />
        <TextButton
          v-if="canToggle"
          class="view-toggle"
          :label="showingSource ? t('code.showDiagram') : t('code.showSource')"
          @click="emit('toggle')"
        />
        <TextButton :label="copied ? t('code.copied') : t('code.copy')" @click="copy" />
      </div>
    </div>

    <div
      v-if="showingDiagram && diagram"
      class="diagram-container"
      :class="containerClasses"
      :style="containerStyle"
    >
      <button
        type="button"
        class="diagram-button"
        :class="{ 'not-ready': !canOpenLightbox }"
        :aria-label="label"
        @click="openLightbox"
        @contextmenu="onImageMenu"
      >
        <img
          class="diagram"
          :src="diagram.url"
          :width="diagram.width"
          :height="diagram.height"
          :alt="label"
          draggable="false"
          @load="onImageLoad"
          @error="onImageError"
        />
        <span class="hover"><Icon icon="maximize-20" /></span>
      </button>
    </div>
    <template v-else>
      <pre class="source">{{ block.text }}</pre>
      <div v-if="error" class="error-banner" role="status">{{ error }}</div>
    </template>

    <ImageLightbox
      v-if="lightboxEverOpened"
      :open="lightboxOpen && diagram !== undefined"
      :images="diagramLightboxItems"
      @close="lightboxOpen = false"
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
.diagram-card {
  overflow: hidden;
  border: 1px solid var(--border);
  border-radius: var(--radius);
  background: var(--code-background);
}

.header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: 34px;
  padding: 0 8px 0 14px;
}

.language {
  color: var(--text-muted);
  font: var(--small-font-size) var(--font-mono);
}

.actions {
  display: flex;
  align-items: center;
  gap: 2px;
}

.diagram-container {
  display: flex;
  justify-content: center;
  border-top: 1px solid var(--border);
  background: var(--background);
}

.diagram-container.svg-backdrop-light {
  background: var(--svg-backdrop-light);
}

.diagram-container.svg-backdrop-dark {
  background: var(--svg-backdrop-dark);
}

.diagram-button {
  position: relative;
  display: flex;
  justify-content: center;
  width: 100%;
  padding: 14px;
  cursor: pointer;
  line-height: 0;
}

.diagram-button.not-ready {
  cursor: default;
}

.diagram-button::after {
  position: absolute;
  inset: 0;
  background: rgb(0 0 0 / 0.12);
  content: '';
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.diagram-button .hover {
  position: absolute;
  top: 8px;
  right: 8px;
  z-index: 1;
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border-radius: var(--radius-small);
  background: rgb(0 0 0 / 0.52);
  color: white;
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.diagram-button:not(.not-ready):hover::after,
.diagram-button:not(.not-ready):hover .hover,
.diagram-button:not(.not-ready):focus-visible .hover {
  opacity: 1;
}

.diagram {
  display: block;
  max-width: 100%;
  height: auto;
}

.svg-block .diagram {
  max-height: 640px;
  width: auto;
  object-fit: contain;
}

.source {
  margin: 0;
  padding: 0 14px 12px;
  font: var(--code-font-size) / 1.45 var(--font-mono);
  white-space: pre;
  overflow-wrap: normal;
  overflow-x: auto;
  max-width: 100%;
}

.error-banner {
  padding: 8px 14px;
  border-top: 1px solid var(--border);
  color: var(--danger-text);
  font-size: var(--small-font-size);
}
</style>
