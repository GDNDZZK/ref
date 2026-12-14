<script setup lang="ts">
// A shell command as `$ cmd` on a code background, wrapped.
import { useHighlight } from '../highlight/useHighlight.ts'
import CopyArea from './CopyArea.vue'

const props = defineProps<{ command: string }>()

const tokens = useHighlight(() => ({ text: props.command, language: 'bash', streaming: false }))
</script>

<template>
  <CopyArea :text="command">
    <pre
      class="command"
    ><span class="prompt">$ </span><span v-for="(token, tokenIndex) in tokens" :key="tokenIndex" class="token" :style="token.style">{{ token.content }}</span></pre>
  </CopyArea>
</template>

<style scoped>
.command {
  margin: 0;
  padding: 8px 10px;
  border-radius: 6px;
  background: var(--code-background);
  font: bold var(--code-font-size) / 1.45 var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.prompt {
  color: var(--text-muted);
}
</style>
