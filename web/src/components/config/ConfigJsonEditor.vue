<script setup lang="ts">
// Editable JSONC field with a decorative Shiki token underlay kept in sync with one native textarea.
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, useTemplateRef, watch } from 'vue'
import { highlight, MAX_CHARS, type HighlightToken } from '../../highlight/highlighter.ts'
import ScrollTrack from '../ScrollTrack.vue'

const HIGHLIGHT_DEBOUNCE_MS = 120

withDefaults(
  defineProps<{
    disabled?: boolean
    label: string
  }>(),
  {
    disabled: false,
  },
)

const model = defineModel<string>({ required: true })

const textareaEl = useTemplateRef<HTMLTextAreaElement>('textareaEl')
const highlightEl = useTemplateRef<HTMLElement>('highlightEl')
const tokens = shallowRef<HighlightToken[]>()
const highlightedText = ref<string>()
const composing = ref(false)

let highlightSerial = 0
let highlightTimer: ReturnType<typeof setTimeout> | undefined
let hasScheduledOnce = false
let disposed = false

function toLf(text: string): string {
  return text.includes('\r') ? text.replace(/\r\n?/g, '\n') : text
}

const displayText = computed(() => toLf(model.value))
const endsWithNewline = computed(() => displayText.value.endsWith('\n'))
const highlightActive = computed(
  () => !composing.value && tokens.value !== undefined && highlightedText.value === displayText.value,
)

function clearHighlightTimer(): void {
  if (highlightTimer === undefined) return
  clearTimeout(highlightTimer)
  highlightTimer = undefined
}

function syncScroll(): void {
  const input = textareaEl.value
  const layer = highlightEl.value
  if (!input || !layer) return
  layer.scrollTop = input.scrollTop
  layer.scrollLeft = input.scrollLeft
}

async function runHighlight(text: string, serial: number): Promise<void> {
  try {
    const result = await highlight(text, 'jsonc')
    if (disposed || serial !== highlightSerial || displayText.value !== text) return
    if (!result || result.text !== text) {
      tokens.value = undefined
      highlightedText.value = undefined
      return
    }
    if (result.tokens.map((token) => token.content).join('') !== text) {
      tokens.value = undefined
      highlightedText.value = undefined
      return
    }
    tokens.value = result.tokens
    highlightedText.value = text
    void nextTick(syncScroll)
  } catch {
    if (!disposed && serial === highlightSerial) {
      tokens.value = undefined
      highlightedText.value = undefined
    }
  }
}

function scheduleHighlight(text: string): void {
  clearHighlightTimer()
  const serial = ++highlightSerial
  if (disposed || text.length === 0 || text.length > MAX_CHARS) {
    tokens.value = undefined
    highlightedText.value = undefined
    return
  }
  const delay = hasScheduledOnce ? HIGHLIGHT_DEBOUNCE_MS : 0
  hasScheduledOnce = true
  highlightTimer = setTimeout(() => {
    highlightTimer = undefined
    void runHighlight(text, serial)
  }, delay)
}

function onCompositionStart(): void {
  composing.value = true
}

function onCompositionEnd(): void {
  composing.value = false
  if (highlightedText.value !== displayText.value) scheduleHighlight(displayText.value)
}

watch(
  displayText,
  (text) => {
    if (highlightedText.value !== text) {
      tokens.value = undefined
      highlightedText.value = undefined
    }
    scheduleHighlight(text)
  },
  { immediate: true },
)

onBeforeUnmount(() => {
  disposed = true
  highlightSerial++
  clearHighlightTimer()
  tokens.value = undefined
  highlightedText.value = undefined
})

defineExpose({
  focus: () => textareaEl.value?.focus(),
})
</script>

<template>
  <div class="json-editor" :class="{ disabled, highlighted: highlightActive }">
    <pre
      ref="highlightEl"
      class="highlight-layer"
      aria-hidden="true"
    ><span v-for="(token, index) in tokens" :key="index" class="token" :style="token.style">{{ token.content }}</span><span v-if="highlightActive && endsWithNewline" class="trailing-newline">{{ '\n' }}</span></pre>
    <textarea
      ref="textareaEl"
      v-model="model"
      class="editor-input"
      spellcheck="false"
      wrap="off"
      autocomplete="off"
      autocapitalize="off"
      :aria-label="label"
      :disabled="disabled"
      @scroll="syncScroll"
      @compositionstart="onCompositionStart"
      @compositionend="onCompositionEnd"
    />
    <ScrollTrack :target="textareaEl" />
  </div>
</template>

<style scoped>
.json-editor {
  position: relative;
  display: flex;
  flex: 1;
  width: 100%;
  min-width: 0;
  min-height: 120px;
  border-radius: var(--radius);
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  overflow: hidden;
  transition: box-shadow var(--motion-standard) var(--motion-ease);
}

.json-editor:focus-within {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.json-editor.disabled {
  opacity: var(--disabled-opacity);
}

.highlight-layer,
.editor-input {
  margin: 0;
  padding: 9px 28px 9px 12px;
  border: 0;
  outline: 0;
  font-family: var(--font-mono);
  font-size: var(--code-font-size);
  line-height: 1.45;
  letter-spacing: 0;
  tab-size: 2;
  white-space: pre;
  overflow-wrap: normal;
  word-break: normal;
}

.highlight-layer {
  position: absolute;
  inset: 0;
  z-index: 1;
  overflow: hidden;
  background: transparent;
  color: var(--text);
  pointer-events: none;
  user-select: none;
  visibility: hidden;
}

.json-editor.highlighted .highlight-layer {
  visibility: visible;
}

.json-editor .highlight-layer span.token {
  font-weight: normal;
  font-style: normal;
}

.editor-input {
  position: relative;
  z-index: 2;
  flex: 1;
  width: 100%;
  height: 100%;
  min-width: 0;
  min-height: 0;
  resize: none;
  overflow: auto;
  background: transparent;
  color: var(--text);
  caret-color: var(--text);
}

.editor-input:focus,
.editor-input:focus-visible {
  outline: 0;
}

.json-editor.highlighted .editor-input {
  color: transparent;
  -webkit-text-fill-color: transparent;
  caret-color: var(--text);
}

.json-editor.highlighted .editor-input::selection {
  background: var(--selection);
  color: var(--text);
  -webkit-text-fill-color: var(--text);
}

@media (forced-colors: active) {
  .json-editor.highlighted .editor-input {
    color: FieldText;
    -webkit-text-fill-color: FieldText;
    caret-color: auto;
  }

  .json-editor .highlight-layer,
  .json-editor.highlighted .highlight-layer {
    visibility: hidden;
  }
}
</style>
