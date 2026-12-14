<script setup lang="ts">
// Monospace text of a tool body: input, output, listings. Long text is cut behind a button.
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useHighlight } from '../highlight/useHighlight.ts'
import { limitLines } from '../model/toolContent.ts'
import CopyArea from './CopyArea.vue'
import { PREVIEW_LINES } from './toolLimits.ts'

const props = defineProps<{ text: string; tone?: 'info' | 'muted' | 'danger'; language?: string }>()

const { t } = useI18n()
const showAll = ref(false)
const limited = computed(() => limitLines(props.text, showAll.value ? undefined : PREVIEW_LINES))
const tokens = useHighlight(() => ({
  text: limited.value.text,
  language: props.language ?? '',
  streaming: false,
}))
</script>

<template>
  <CopyArea :text="text">
    <pre
      class="text"
      :class="tone"
    ><template v-if="language"><span v-for="(token, tokenIndex) in tokens" :key="tokenIndex" class="token" :style="token.style">{{ token.content }}</span></template><template v-else>{{ limited.text }}</template></pre>
    <button v-if="limited.hidden > 0" type="button" class="more" @click="showAll = true">
      {{ t('tool.showMore', { count: limited.hidden }) }}
    </button>
  </CopyArea>
</template>

<style scoped>
.text {
  margin: 0;
  color: var(--text);
  font: var(--small-font-size) / 18px var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.info {
  color: var(--info-text);
}

.muted {
  color: var(--text-muted);
}

.danger {
  color: var(--danger-text);
}

.more {
  margin-top: 4px;
  color: var(--accent-text);
  font-size: var(--small-font-size);
}
</style>
