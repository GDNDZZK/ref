<script setup lang="ts">
// A fenced mermaid block: renders a themed SVG diagram via pele with source toggle and lightbox zoom.
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useTheme } from '../composables/useTheme.ts'
import { completeMermaidPrefix, renderMermaidSvg } from '../mermaid/render.ts'
import type { MermaidRenderResult, MermaidThemeColors } from '../mermaid/render.ts'
import type { CodeBlock } from '../model/blocks.ts'
import { colors } from '../theme/generated/theme.ts'
import DiagramCard, { type DiagramImage } from './DiagramCard.vue'

type MermaidRenderOk = Extract<MermaidRenderResult, { ok: true }>

interface MermaidFrame {
  result: MermaidRenderOk
  background: string
}

const props = defineProps<{ block: CodeBlock }>()

const TRIAL_MIN_MS = 250
const TRIAL_MAX_MS = 2000
const ADAPTIVE_FACTOR = 4
const FONT_SANS = "system-ui, -apple-system, 'Segoe UI', Roboto, 'Noto Sans', sans-serif"
const FONT_MONO = "ui-monospace, 'SF Mono', Menlo, Consolas, 'DejaVu Sans Mono', monospace"

const { t } = useI18n()
const { isDark } = useTheme()

const manualSource = ref<boolean | null>(null)
const lastValid = shallowRef<MermaidFrame | undefined>(undefined)

let timer: ReturnType<typeof setTimeout> | undefined
let interval = TRIAL_MIN_MS
let lastTriedKey = ''

function clearTrialTimer(): void {
  if (timer === undefined) return
  clearTimeout(timer)
  timer = undefined
}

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

function scheduleTrial(): void {
  if (timer !== undefined || !props.block.streaming) return
  timer = setTimeout(runTrial, interval)
}

function runTrial(): void {
  timer = undefined
  if (!props.block.streaming) return
  const prefix = completeMermaidPrefix(props.block.text)
  if (prefix === '') return
  const tryKey = `${isDark.value ? '1' : '0'}:${prefix}`
  if (tryKey === lastTriedKey) return
  lastTriedKey = tryKey

  const currentTheme = theme.value
  const start = performance.now()
  const result = renderMermaidSvg(prefix, currentTheme, { cache: false })
  const elapsed = performance.now() - start
  interval = Math.min(TRIAL_MAX_MS, Math.max(TRIAL_MIN_MS, Math.round(ADAPTIVE_FACTOR * elapsed)))

  if (result.ok) {
    lastValid.value = { result, background: currentTheme.bg }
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
  () => [props.block.text, isDark.value, props.block.streaming] as const,
  ([, , streaming], prev) => {
    if (streaming) {
      scheduleTrial()
    } else {
      clearTrialTimer()
      lastValid.value = undefined
      lastTriedKey = ''
      interval = TRIAL_MIN_MS
      if (prev?.[2]) {
        manualSource.value = null
      }
    }
  },
  { immediate: true },
)

onScopeDispose(clearTrialTimer)

const showingSource = computed(
  () => manualSource.value ?? (props.block.streaming ? lastValid.value === undefined : false),
)

const rendered = computed<{ result: MermaidRenderResult; background: string } | undefined>(() => {
  if (props.block.streaming || showingSource.value) return undefined
  const currentTheme = theme.value
  return { result: renderMermaidSvg(props.block.text, currentTheme), background: currentTheme.bg }
})

const diagramFrame = computed<MermaidFrame | undefined>(() => {
  if (props.block.streaming) {
    return showingSource.value ? undefined : lastValid.value
  }
  return rendered.value?.result.ok
    ? { result: rendered.value.result, background: rendered.value.background }
    : undefined
})

const diagram = computed<DiagramImage | undefined>(() => {
  const frame = diagramFrame.value
  if (!frame) return undefined
  return {
    url: frame.result.dataUrl,
    svg: frame.result.svg,
    width: frame.result.width,
    height: frame.result.height,
    background: frame.background,
  }
})

const renderError = computed(() =>
  !props.block.streaming && rendered.value && !rendered.value.result.ok
    ? rendered.value.result.error
    : undefined,
)

const errorText = computed(() =>
  renderError.value ? `${t('code.mermaidError')}: ${renderError.value}` : undefined,
)

const canToggle = computed(
  () => !renderError.value && (!props.block.streaming || lastValid.value !== undefined),
)

function toggleView(): void {
  manualSource.value = !showingSource.value
}
</script>

<template>
  <DiagramCard
    :block="block"
    kind="mermaid"
    :diagram="diagram"
    :showing-source="showingSource"
    :can-toggle="canToggle"
    :error="errorText"
    @toggle="toggleView"
  />
</template>
