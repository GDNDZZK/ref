<script setup lang="ts">
// A display LaTeX math block: borderless centered SVG formula with hover Source/Copy toolbar,
// or a bordered LaTeX source card when streaming, toggled to Source, or on render error (MathCard.qml).
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import { useTheme } from '../composables/useTheme.ts'
import { renderMathBlock } from '../markdown/math.ts'
import type { MathBlock } from '../model/blocks.ts'
import TextButton from './TextButton.vue'

const props = defineProps<{ block: MathBlock }>()

const COPIED_SHOWN_MS = 1500

const { t } = useI18n()
const { isDark } = useTheme()
const { copied, copy } = useCopyFeedback(
  () => navigator.clipboard.writeText(props.block.text),
  COPIED_SHOWN_MS,
)

const manualSource = ref<boolean | null>(null)

watch(
  () => props.block.key,
  () => {
    manualSource.value = null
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

const renderResult = computed(() => {
  if (props.block.streaming) return { status: 'loading' as const }
  return renderMathBlock(props.block.text, isDark.value)
})

const formula = computed(() => (renderResult.value.status === 'ready' ? renderResult.value : undefined))
const canShowFormula = computed(() => !props.block.streaming && formula.value !== undefined)
const showFormula = computed(() => !showingSource.value && canShowFormula.value)
const renderError = computed(() => !props.block.streaming && renderResult.value.status === 'error')

function toggleView(): void {
  manualSource.value = !showingSource.value
}
</script>

<template>
  <div v-if="showFormula" class="math-block formula">
    <div class="formula-scroll">
      <img
        class="math-block-svg"
        :src="formula!.src"
        :width="formula!.width"
        :height="formula!.height"
        :alt="block.text"
      />
    </div>
    <div class="floating-actions">
      <TextButton class="view-toggle" :label="t('code.showSource')" @click="toggleView" />
      <TextButton class="copy-button" :label="copied ? t('code.copied') : t('code.copy')" @click="copy" />
    </div>
  </div>
  <div v-else class="math-block source-card">
    <div class="header">
      <span class="language">{{ t('code.latex') }}</span>
      <div class="actions">
        <TextButton
          v-if="canShowFormula"
          class="view-toggle"
          :label="t('code.showFormula')"
          @click="toggleView"
        />
        <TextButton class="copy-button" :label="copied ? t('code.copied') : t('code.copy')" @click="copy" />
      </div>
    </div>
    <pre class="source">{{ block.text }}</pre>
    <div v-if="renderError" class="error-banner" role="status">
      {{ t('code.mathError') }}
    </div>
  </div>
</template>

<style scoped>
.math-block {
  min-width: 0;
  max-width: 100%;
}

.formula {
  position: relative;
  background: transparent;
}

.formula-scroll {
  display: flex;
  align-items: center;
  min-height: 48px;
  padding: 14px 16px;
  overflow-x: auto;
  overflow-y: hidden;
  -webkit-overflow-scrolling: touch;
  overscroll-behavior-x: contain;
}

.math-block-svg {
  display: block;
  flex: none;
  width: auto;
  height: auto;
  max-width: none;
  margin: 0 auto;
}

.floating-actions {
  position: absolute;
  top: 6px;
  right: 6px;
  z-index: 1;
  display: flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border: 1px solid var(--border);
  border-radius: var(--radius-small);
  background: color-mix(in srgb, var(--surface) 92%, transparent);
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.formula:hover .floating-actions,
.formula:focus-within .floating-actions {
  opacity: 1;
  pointer-events: auto;
}

.source-card {
  overflow: hidden;
  border-radius: var(--radius);
  background: var(--code-background);
  box-shadow: inset 0 0 0 1px var(--border);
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
