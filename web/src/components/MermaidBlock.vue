<script setup lang="ts">
// A fenced mermaid block: renders a themed SVG diagram via pele with source toggle and lightbox zoom.
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import { useTheme } from '../composables/useTheme.ts'
import { renderMermaidSvg } from '../mermaid/render.ts'
import type { MermaidRenderResult, MermaidThemeColors } from '../mermaid/render.ts'
import type { CodeBlock } from '../model/blocks.ts'
import { colors } from '../theme/generated/theme.ts'
import Icon from './Icon.vue'
import ImageLightbox from './ImageLightbox.vue'
import TextButton from './TextButton.vue'

const props = defineProps<{ block: CodeBlock }>()

const COPIED_SHOWN_MS = 1500
const FONT_SANS = "system-ui, -apple-system, 'Segoe UI', Roboto, 'Noto Sans', sans-serif"
const FONT_MONO = "ui-monospace, 'SF Mono', Menlo, Consolas, 'DejaVu Sans Mono', monospace"

const { t } = useI18n()
const { isDark } = useTheme()
const { copied, copy } = useCopyFeedback(
  () => navigator.clipboard.writeText(props.block.text),
  COPIED_SHOWN_MS,
)

const manualSource = ref<boolean | null>(null)
const lightboxOpen = ref(false)
const lightboxEverOpened = ref(false)

watch(
  () => props.block.key,
  () => {
    manualSource.value = null
    lightboxOpen.value = false
  },
)

watch(
  () => props.block.streaming,
  (streaming, wasStreaming) => {
    if (wasStreaming && !streaming) {
      manualSource.value = null
    }
  },
)

const showingSource = computed(() => manualSource.value ?? props.block.streaming)

const theme = computed<MermaidThemeColors>(() => {
  const palette = colors[isDark.value ? 'dark' : 'light']
  return {
    bg: palette.background,
    fg: palette.text,
    line: palette.text,
    accent: isDark.value ? palette.accent : palette.accentText,
    muted: palette.textMuted,
    surface: palette.surface,
    surfaceAlt: palette.surfaceHover,
    border: palette.border,
    error: palette.danger,
    fontFamily: FONT_SANS,
    fontFamilyMono: FONT_MONO,
  }
})

const rendered = computed<MermaidRenderResult | undefined>(() => {
  if (showingSource.value) return undefined
  return renderMermaidSvg(props.block.text, theme.value)
})

const diagramResult = computed(() => (rendered.value?.ok ? rendered.value : undefined))
const renderError = computed(() => (rendered.value && !rendered.value.ok ? rendered.value.error : undefined))

function toggleView(): void {
  manualSource.value = !showingSource.value
}

function openLightbox(): void {
  if (!diagramResult.value) return
  lightboxEverOpened.value = true
  lightboxOpen.value = true
}
</script>

<template>
  <div class="mermaid-block">
    <div class="header">
      <span class="language">{{ block.language || 'mermaid' }}</span>
      <div class="actions">
        <TextButton
          v-if="!renderError"
          class="view-toggle"
          :label="showingSource ? t('code.showDiagram') : t('code.showSource')"
          @click="toggleView"
        />
        <TextButton :label="copied ? t('code.copied') : t('code.copy')" @click="copy" />
      </div>
    </div>

    <div v-if="diagramResult" class="diagram-container">
      <button
        type="button"
        class="diagram-button"
        :aria-label="block.language || 'mermaid'"
        @click="openLightbox"
      >
        <img
          class="diagram"
          :src="diagramResult.dataUrl"
          :width="diagramResult.width"
          :height="diagramResult.height"
          :alt="block.language || 'mermaid'"
        />
        <span class="hover"><Icon icon="maximize-20" /></span>
      </button>
    </div>
    <template v-else>
      <pre class="source">{{ block.text }}</pre>
      <div v-if="renderError" class="error-banner" role="status">
        {{ t('code.mermaidError') }}: {{ renderError }}
      </div>
    </template>

    <ImageLightbox
      v-if="lightboxEverOpened"
      :open="lightboxOpen && diagramResult !== undefined"
      :url="diagramResult?.dataUrl ?? ''"
      :caption="block.language || 'mermaid'"
      @close="lightboxOpen = false"
    />
  </div>
</template>

<style scoped>
.mermaid-block {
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

.diagram-button {
  position: relative;
  display: flex;
  justify-content: center;
  width: 100%;
  padding: 14px;
  cursor: pointer;
  line-height: 0;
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

.diagram-button:hover::after,
.diagram-button:hover .hover,
.diagram-button:focus-visible .hover {
  opacity: 1;
}

.diagram {
  display: block;
  max-width: 100%;
  height: auto;
}

.source {
  margin: 0;
  padding: 0 14px 12px;
  font: var(--code-font-size) / 1.45 var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.error-banner {
  padding: 8px 14px;
  border-top: 1px solid var(--border);
  color: var(--danger-text);
  font-size: var(--small-font-size);
}
</style>
