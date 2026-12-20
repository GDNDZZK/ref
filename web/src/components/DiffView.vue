<script setup lang="ts">
// A unified diff: colored rows across the full width, a sign column, no wrapping.
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { highlightDiffRows } from '../highlight/rowTokens.ts'
import type { RowTokens } from '../highlight/rowTokens.ts'
import { parseDiff } from '../model/toolContent.ts'
import { useNoticesStore } from '../stores/notices.ts'
import CopyArea from './CopyArea.vue'
import { PREVIEW_LINES } from './toolLimits.ts'

const props = defineProps<{ diff: string; maxRows?: number; path?: string }>()

const { t } = useI18n()
const notices = useNoticesStore()
const showAll = ref(false)
const rows = computed(() => parseDiff(props.diff))
const limit = computed(() => props.maxRows ?? PREVIEW_LINES)
const shown = computed(() =>
  showAll.value && props.maxRows === undefined ? rows.value : rows.value.slice(0, limit.value),
)
const hidden = computed(() => rows.value.length - shown.value.length)

const tokens = shallowRef<RowTokens | undefined>()
let generation = 0
let disposed = false
onScopeDispose(() => {
  disposed = true
})

watch(
  () => [rows.value, props.path] as const,
  async ([diffRows, path]) => {
    const gen = ++generation
    tokens.value = undefined
    if (!path) return
    try {
      const result = await highlightDiffRows(diffRows, path)
      if (gen === generation && !disposed) {
        tokens.value = result
      }
    } catch (error) {
      if (gen === generation && !disposed) notices.pushError(error)
    }
  },
  { immediate: true },
)
</script>

<template>
  <div v-if="maxRows !== undefined" class="diff-view">
    <div class="scroll">
      <div class="rows">
        <div v-for="(row, index) in shown" :key="index" class="row" :class="row.kind">
          <span class="sign">{{ row.sign }}</span>
          <!-- prettier-ignore -->
          <span class="text"><template v-if="tokens?.[index]"><span
            v-for="(token, tokenIndex) in tokens?.[index]"
            :key="tokenIndex"
            class="token"
            :style="token.style"
          >{{ token.content }}</span></template><template v-else>{{ row.text }}</template></span>
        </div>
      </div>
    </div>
    <div v-if="hidden > 0" class="more-note">{{ t('tool.moreDiffRows', { count: hidden }) }}</div>
  </div>
  <CopyArea v-else :text="diff">
    <div class="scroll">
      <div class="rows">
        <div v-for="(row, index) in shown" :key="index" class="row" :class="row.kind">
          <span class="sign">{{ row.sign }}</span>
          <!-- prettier-ignore -->
          <span class="text"><template v-if="tokens?.[index]"><span
            v-for="(token, tokenIndex) in tokens?.[index]"
            :key="tokenIndex"
            class="token"
            :style="token.style"
          >{{ token.content }}</span></template><template v-else>{{ row.text }}</template></span>
        </div>
      </div>
    </div>
    <button v-if="hidden > 0" type="button" class="more" @click="showAll = true">
      {{ t('tool.showMore', { count: hidden }) }}
    </button>
  </CopyArea>
</template>

<style scoped>
.diff-view {
  min-width: 0;
  max-width: 100%;
}

.scroll {
  min-width: 0;
  max-width: 100%;
  overflow-x: auto;
  overflow-y: hidden;
}

.rows {
  min-width: max-content;
  font: var(--small-font-size) / 18px var(--font-mono);
}

.row {
  display: flex;
  color: var(--text-muted);
  white-space: pre;
}

.sign {
  flex: none;
  width: 16px;
  text-align: center;
}

.added {
  background: var(--diff-added-background);
  color: var(--diff-added);
}

.removed {
  background: var(--diff-removed-background);
  color: var(--diff-removed);
}

.hunk {
  background: var(--surface);
  color: var(--info-text);
}

.file {
  font-weight: bold;
}

.more {
  margin-top: 4px;
  color: var(--accent-text);
  font-size: var(--small-font-size);
}

.more-note {
  margin-top: 4px;
  color: var(--text-muted);
  font: var(--small-font-size) var(--font-mono);
}
</style>
