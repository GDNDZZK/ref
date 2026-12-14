<script setup lang="ts">
// A display LaTeX math block: borderless centered SVG formula with hover Source/Copy toolbar,
// progressively trial-rendered while streaming, or a bordered source card before/on error (MathCard.qml).
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import { useTheme } from '../composables/useTheme.ts'
import { hasBalancedMathBraces, mathEngineVersion, renderMathBlock } from '../markdown/math.ts'
import type { MathBlock } from '../model/blocks.ts'
import TextButton from './TextButton.vue'

interface FormulaImage {
  src: string
  width: number
  height: number
}

const props = defineProps<{ block: MathBlock }>()

const COPIED_SHOWN_MS = 1500
const TRIAL_MIN_MS = 180
const TRIAL_MAX_MS = 2000
const ADAPTIVE_FACTOR = 4

const { t } = useI18n()
const { isDark } = useTheme()
const { copied, copy } = useCopyFeedback(
  () => navigator.clipboard.writeText(props.block.text),
  COPIED_SHOWN_MS,
)

const manualSource = ref<boolean | null>(null)
const lastValid = shallowRef<FormulaImage | undefined>(undefined)

let timer: ReturnType<typeof setTimeout> | undefined
let interval = TRIAL_MIN_MS
let lastTriedKey = ''

function clearTrialTimer(): void {
  if (timer === undefined) return
  clearTimeout(timer)
  timer = undefined
}

function scheduleTrial(): void {
  if (timer !== undefined || !props.block.streaming) return
  timer = setTimeout(runTrial, interval)
}

function runTrial(): void {
  timer = undefined
  if (!props.block.streaming) return
  const text = props.block.text
  const dark = isDark.value
  const tryKey = `${dark ? '1' : '0'}:${mathEngineVersion.value}:${text}`
  if (tryKey === lastTriedKey) return
  if (!hasBalancedMathBraces(text)) return
  lastTriedKey = tryKey

  const start = performance.now()
  const result = renderMathBlock(text, dark, { cache: false })
  const elapsed = performance.now() - start
  interval = Math.min(TRIAL_MAX_MS, Math.max(TRIAL_MIN_MS, Math.round(ADAPTIVE_FACTOR * elapsed)))

  if (result.status === 'ready') {
    lastValid.value = { src: result.src, width: result.width, height: result.height }
  }
}

watch(
  () => props.block.key,
  () => {
    manualSource.value = null
    clearTrialTimer()
    lastValid.value = undefined
    lastTriedKey = ''
    interval = TRIAL_MIN_MS
    if (props.block.streaming) {
      scheduleTrial()
    }
  },
)

watch(
  () => [props.block.text, isDark.value, mathEngineVersion.value, props.block.streaming] as const,
  ([, , , streaming], prev) => {
    if (streaming) {
      scheduleTrial()
    } else {
      clearTrialTimer()
      lastValid.value = undefined
      lastTriedKey = ''
      interval = TRIAL_MIN_MS
      if (prev?.[3]) {
        manualSource.value = null
      }
    }
  },
  { immediate: true },
)

onScopeDispose(clearTrialTimer)

const renderResult = computed(() => {
  if (props.block.streaming) return { status: 'loading' as const }
  return renderMathBlock(props.block.text, isDark.value)
})

const formula = computed<FormulaImage | undefined>(() => {
  if (props.block.streaming) return lastValid.value
  return renderResult.value.status === 'ready' ? renderResult.value : undefined
})

const canShowFormula = computed(() => formula.value !== undefined)
const showingSource = computed(
  () => manualSource.value ?? (props.block.streaming ? lastValid.value === undefined : false),
)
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
  min-height: 36px;
  padding: 6px 16px;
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
