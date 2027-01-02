<script setup lang="ts">
// A fenced svg block: progressively previews safe static SVG while streaming and strictly validates
// the original source once the fence closes, rendering via an isolated Blob URL in <img>.
import { computed, nextTick, onScopeDispose, onUnmounted, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useTheme } from '../composables/useTheme.ts'
import { MermaidLruCache } from '../mermaid/render.ts'
import type { CodeBlock } from '../model/blocks.ts'
import { completeSvgStreamingPrefix, prepareSvgPreview, type SvgPreview } from '../svg/prepare.ts'
import DiagramCard, { type DiagramImage } from './DiagramCard.vue'

type SvgPreviewOk = Extract<SvgPreview, { ok: true }>

interface SvgResource {
  id: number
  url: string
  svg: string
  width: number
  height: number
  trial: boolean
}

const SVG_CACHE_CAPACITY = 8
const TRIAL_MIN_MS = 250
const TRIAL_MAX_MS = 2000
const ADAPTIVE_FACTOR = 4

const svgPreviewCache = new MermaidLruCache<SvgPreviewOk>(SVG_CACHE_CAPACITY)

const props = defineProps<{ block: CodeBlock }>()

const { t } = useI18n()
const { isDark } = useTheme()

const manualSource = ref(false)
const backdrop = ref<'light' | 'dark' | null>(null)
const resource = shallowRef<SvgResource | undefined>(undefined)
const failed = ref(false)

let nextResourceId = 1
let timer: ReturnType<typeof setTimeout> | undefined
let interval = TRIAL_MIN_MS
let lastTriedCandidate = ''
let lastValidTrial: SvgResource | undefined
const pendingRevokes = new Set<string>()

function clearTrialTimer(): void {
  if (timer === undefined) return
  clearTimeout(timer)
  timer = undefined
}

function revokeImmediately(url: string): void {
  pendingRevokes.delete(url)
  try {
    URL.revokeObjectURL(url)
  } catch {
    // Ignore revoke failures during teardown.
  }
}

function scheduleRevoke(url: string): void {
  if (pendingRevokes.has(url)) return
  pendingRevokes.add(url)
  void nextTick(() => {
    if (!pendingRevokes.has(url)) return
    revokeImmediately(url)
  })
}

function isRetainedUrl(url: string): boolean {
  return resource.value?.url === url || lastValidTrial?.url === url
}

function revokeIfUnretained(url: string | undefined, immediate = false): void {
  if (!url || isRetainedUrl(url)) return
  if (immediate) {
    revokeImmediately(url)
  } else {
    scheduleRevoke(url)
  }
}

function replaceResource(
  next: SvgResource | undefined,
  options: { immediate?: boolean; keepLastValid?: boolean } = {},
): void {
  const { immediate = false, keepLastValid = false } = options
  const previous = resource.value
  const prevValid = lastValidTrial
  resource.value = next
  if (!keepLastValid) {
    lastValidTrial = undefined
  }
  revokeIfUnretained(previous?.url, immediate)
  if (prevValid && prevValid.url !== previous?.url) {
    revokeIfUnretained(prevValid.url, immediate)
  }
}

function releasePreview(): void {
  clearTrialTimer()
  replaceResource(undefined, { immediate: true })
  for (const url of [...pendingRevokes]) {
    revokeImmediately(url)
  }
}

function createBlobResource(preview: SvgPreviewOk, trial: boolean): SvgResource | undefined {
  try {
    const blob = new Blob([preview.svg], { type: 'image/svg+xml;charset=utf-8' })
    const url = URL.createObjectURL(blob)
    return {
      id: nextResourceId++,
      url,
      svg: preview.svg,
      width: preview.width,
      height: preview.height,
      trial,
    }
  } catch {
    return undefined
  }
}

function getFinalPreview(source: string): SvgPreview {
  const cached = svgPreviewCache.get(source)
  if (cached) return cached
  const result = prepareSvgPreview(source)
  if (result.ok) svgPreviewCache.set(source, result)
  return result
}

function scheduleTrial(): void {
  if (timer !== undefined || !props.block.streaming) return
  timer = setTimeout(runTrial, interval)
}

function runTrial(): void {
  timer = undefined
  if (!props.block.streaming) return
  const candidate = completeSvgStreamingPrefix(props.block.text)
  if (!candidate || candidate === lastTriedCandidate) return
  lastTriedCandidate = candidate

  const start = performance.now()
  const preview = prepareSvgPreview(candidate)
  const elapsed = performance.now() - start
  interval = Math.min(TRIAL_MAX_MS, Math.max(TRIAL_MIN_MS, Math.round(ADAPTIVE_FACTOR * elapsed)))

  if (!preview.ok) return
  const next = createBlobResource(preview, true)
  if (!next) return
  replaceResource(next, { keepLastValid: true })
}

watch(
  () => {
    const { key, language, text, fenceClosed, streaming } = props.block
    return [key, language, text, fenceClosed === true, streaming] as const
  },
  ([key, language, text, fenceClosed, streaming], prev) => {
    const sameIdentity = prev !== undefined && prev[0] === key && prev[1] === language
    const wasStreaming = prev?.[4] === true

    if (streaming) {
      if (!sameIdentity || !wasStreaming) {
        clearTrialTimer()
        replaceResource(undefined)
        manualSource.value = false
        backdrop.value = null
        failed.value = false
        lastTriedCandidate = ''
        interval = TRIAL_MIN_MS
      }
      scheduleTrial()
      return
    }

    clearTrialTimer()
    lastTriedCandidate = ''
    interval = TRIAL_MIN_MS
    failed.value = false
    manualSource.value = false
    if (!sameIdentity || !wasStreaming) {
      backdrop.value = null
    }

    if (!fenceClosed) {
      replaceResource(undefined)
      return
    }

    const preview = getFinalPreview(text)
    if (!preview.ok) {
      replaceResource(undefined)
      failed.value = true
      return
    }

    const next = createBlobResource(preview, false)
    if (!next) {
      replaceResource(undefined)
      failed.value = true
      return
    }
    replaceResource(next)
  },
  { immediate: true },
)

onScopeDispose(clearTrialTimer)
onUnmounted(releasePreview)

const effectiveBackdrop = computed<'light' | 'dark'>(
  () => backdrop.value ?? (isDark.value ? 'dark' : 'light'),
)
const diagram = computed<DiagramImage | undefined>(() => {
  if (!resource.value) return undefined
  return {
    url: resource.value.url,
    svg: resource.value.svg,
    width: resource.value.width,
    height: resource.value.height,
  }
})
const cardKey = computed(() => `${props.block.key}:${resource.value?.id ?? 0}`)
const showingSource = computed(() => manualSource.value || resource.value === undefined)
const canToggle = computed(() => !failed.value && resource.value !== undefined)
const errorText = computed(() => (failed.value ? t('code.svgError') : undefined))

function toggleView(): void {
  manualSource.value = !showingSource.value
}

function toggleBackdrop(): void {
  backdrop.value = effectiveBackdrop.value === 'dark' ? 'light' : 'dark'
}

function onImageLoaded(url: string): void {
  const current = resource.value
  if (!current || current.url !== url || !current.trial || !props.block.streaming) return
  const prevValid = lastValidTrial
  lastValidTrial = current
  if (prevValid && prevValid.url !== current.url) {
    revokeIfUnretained(prevValid.url)
  }
}

function failDecode(url: string): void {
  const current = resource.value
  if (!current || current.url !== url) return
  if (current.trial && props.block.streaming) {
    const fallback = lastValidTrial && lastValidTrial.url !== current.url ? lastValidTrial : undefined
    replaceResource(fallback, { keepLastValid: fallback !== undefined })
    return
  }
  replaceResource(undefined)
  failed.value = true
}
</script>

<template>
  <DiagramCard
    :key="cardKey"
    :block="block"
    kind="svg"
    :diagram="diagram"
    :showing-source="showingSource"
    :can-toggle="canToggle"
    :error="errorText"
    :svg-backdrop="effectiveBackdrop"
    @toggle="toggleView"
    @toggle-backdrop="toggleBackdrop"
    @image-loaded="onImageLoaded"
    @decode-failed="failDecode"
  />
</template>
