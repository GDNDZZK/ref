<script setup lang="ts">
// A unified diff: colored rows across the full width, a sign column, no wrapping.
import { computed, inject, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { paneVisibleKey } from '../composables/chatSessionContext.ts'
import { highlightDiffRows } from '../highlight/rowTokens.ts'
import type { RowTokens } from '../highlight/rowTokens.ts'
import { parseDiff, parseDiffPreview } from '../model/toolContent.ts'
import { useNoticesStore } from '../stores/notices.ts'
import CopyArea from './CopyArea.vue'
import { PREVIEW_LINES } from './toolLimits.ts'

const props = withDefaults(
  defineProps<{ diff: string; maxRows?: number; path?: string; active?: boolean }>(),
  {
    maxRows: undefined,
    path: undefined,
    active: true,
  },
)

const { t } = useI18n()
const notices = useNoticesStore()
const paneVisible = inject(paneVisibleKey, ref(true))
const isVisible = computed(() => props.active && paneVisible.value)
const showAll = ref(false)
const limit = computed(() => props.maxRows ?? PREVIEW_LINES)
const preview = computed(() => parseDiffPreview(props.diff, limit.value))
const fullRows = computed(() => parseDiff(props.diff))
const showFull = computed(() => props.maxRows === undefined && isVisible.value && showAll.value)
const shown = computed(() => (showFull.value ? fullRows.value : preview.value.rows))
const hidden = computed(() => (showFull.value ? 0 : preview.value.hidden))

const tokens = shallowRef<RowTokens | undefined>()

watch(
  () => [props.diff, props.path] as const,
  () => {
    showAll.value = false
  },
  { flush: 'sync' },
)

watch(
  isVisible,
  (visible) => {
    if (!visible) showAll.value = false
  },
  { flush: 'sync' },
)

watch(
  () => {
    if (!isVisible.value || props.maxRows !== undefined || !props.path) {
      return undefined
    }
    return [shown.value, props.path] as const
  },
  (target, _prev, onCleanup) => {
    tokens.value = undefined
    if (!target) return

    const [diffRows, path] = target
    const controller = new AbortController()
    onCleanup(() => {
      controller.abort()
      tokens.value = undefined
    })

    void highlightDiffRows(diffRows, path, controller.signal).then(
      (result) => {
        if (!controller.signal.aborted) {
          tokens.value = result
        }
      },
      (error: unknown) => {
        if (!controller.signal.aborted) {
          notices.pushError(error)
        }
      },
    )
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
          <span class="text">{{ row.text }}</span>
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
