<script setup lang="ts">
// A fenced code block: language label, copy action and source (CodeBlock.qml).
import { useI18n } from 'vue-i18n'
import { useCopyFeedback } from '../composables/useCopyFeedback.ts'
import type { CodeBlock } from '../model/blocks.ts'
import { useHighlight } from '../highlight/useHighlight.ts'
import TextButton from './TextButton.vue'

const props = defineProps<{ block: CodeBlock }>()

const COPIED_SHOWN_MS = 1500

const { t } = useI18n()
const tokens = useHighlight(() => props.block)
const { copied, copy } = useCopyFeedback(
  () => navigator.clipboard.writeText(props.block.text),
  COPIED_SHOWN_MS,
)
</script>

<template>
  <div class="code">
    <div class="header">
      <span class="language">{{ block.language || t('code.plainText') }}</span>
      <TextButton :label="copied ? t('code.copied') : t('code.copy')" @click="copy" />
    </div>
    <pre
      class="source"
    ><span v-for="(token, index) in tokens" :key="index" class="token" :style="token.style">{{ token.content }}</span></pre>
  </div>
</template>

<style scoped>
.code {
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

.source {
  margin: 0;
  padding: 0 14px 12px;
  font: var(--code-font-size) / 1.45 var(--font-mono);
  white-space: pre;
  overflow-wrap: normal;
  overflow-x: auto;
  max-width: 100%;
}
</style>
