<script setup lang="ts">
// The permission request inside a tool card: what will run and three answers (ToolBlock.qml).
// Keys act on the oldest request of the session (usePermissionKeys); the buttons are for the mouse.
import { computed, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { PermissionRequest } from '../proto/generated'
import { stringArg } from '../model/toolContent.ts'
import { useConnectionStore } from '../stores/connection.ts'
import CommandBox from './CommandBox.vue'
import DiffView from './DiffView.vue'
import Icon from './Icon.vue'
import ToolChip from './ToolChip.vue'
import ToolSection from './ToolSection.vue'
const props = defineProps<{ request: PermissionRequest | undefined; waiting: number }>()
const emit = defineEmits<{ answer: [allow: boolean, always: boolean] }>()

const { t } = useI18n()
const connection = useConnectionStore()
const readonly = computed(() => connection.readonly)

// Kept while the section folds away after the answer.
const shown = shallowRef(props.request)
watch(
  () => props.request,
  (request) => {
    if (request) shown.value = request
  },
)

const command = computed(() => stringArg(shown.value?.input, 'command'))
const path = computed(() => stringArg(shown.value?.input, 'path'))
const preview = computed(() => shown.value?.preview ?? undefined)
function isMacPlatform(): boolean {
  return (
    typeof navigator !== 'undefined' &&
    /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent || '')
  )
}

const choices = computed(() => {
  const mac = isMacPlatform()
  return [
    {
      tone: 'success',
      icon: 'check-16',
      label: 'tool.allow',
      key: mac ? '⌘↵' : 'Ctrl+↵',
      allow: true,
      always: false,
    },
    {
      tone: 'accent',
      icon: 'check-all-16',
      label: 'tool.allowSession',
      key: mac ? '⌘⇧↵' : 'Ctrl+⇧↵',
      allow: true,
      always: true,
    },
    {
      tone: 'danger',
      icon: 'close-16',
      label: 'tool.deny',
      key: 'Esc',
      allow: false,
      always: false,
    },
  ] as const
})
</script>

<template>
  <div class="permission" :class="{ open: request !== undefined }">
    <div class="fold">
      <div class="section">
        <CommandBox v-if="command !== undefined" :command="command" />
        <div v-if="path !== undefined" class="path">{{ path }}</div>
        <ToolSection v-if="preview" :label="t('tool.preview')">
          <template #chips>
            <span class="added">+{{ preview.added }}</span>
            <span class="removed">-{{ preview.removed }}</span>
            <ToolChip v-if="preview.truncated">{{ t('tool.truncated') }}</ToolChip>
          </template>
          <DiffView v-if="preview.diff" :diff="preview.diff" :path="path" :active="request !== undefined" />
        </ToolSection>
        <div class="choices">
          <span v-if="readonly" class="readonly-status">{{ t('observer.waitingApproval') }}</span>
          <template v-else>
            <button
              v-for="choice in choices"
              :key="choice.label"
              type="button"
              class="choice"
              :class="choice.tone"
              @click="emit('answer', choice.allow, choice.always)"
            >
              <Icon :icon="choice.icon" />
              <span class="label">{{ t(choice.label) }}</span>
              <kbd>{{ choice.key }}</kbd>
            </button>
          </template>
          <span v-if="waiting > 0" class="more">{{ t('tool.moreWaiting', { count: waiting }) }}</span>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.permission {
  display: grid;
  grid-template-rows: 0fr;
  grid-template-columns: minmax(0, 1fr);
  transition: grid-template-rows var(--motion-standard) var(--motion-ease);
}

.permission.open {
  grid-template-rows: 1fr;
}

.fold {
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}

.section {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 8px;
  padding: 10px 14px;
  border-top: 1px solid var(--border);
}

.path {
  color: var(--info-text);
  font: var(--code-font-size) / 1.45 var(--font-mono);
  overflow-wrap: anywhere;
}

.added {
  color: var(--diff-added);
  font: var(--small-font-size) / 18px var(--font-mono);
}

.removed {
  color: var(--diff-removed);
  font: var(--small-font-size) / 18px var(--font-mono);
}
.choices {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.choice {
  --tone: var(--accent); /* fills and the 50% border */
  --tone-text: var(--accent-text); /* label, icon and key: legible on the light surface */
  display: flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 10px;
  border-radius: var(--radius-small);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--tone) 50%, transparent);
  color: var(--tone-text);
  font-size: var(--small-font-size);
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.choice.success {
  --tone: var(--success);
  --tone-text: var(--success-text);
}

.choice.danger {
  --tone: var(--danger);
  --tone-text: var(--danger-text);
}

.choice:hover {
  background: color-mix(in srgb, var(--tone) 12%, transparent);
}

.choice:active {
  background: color-mix(in srgb, var(--tone) 22%, transparent);
}

kbd {
  display: grid;
  place-items: center;
  min-width: 18px;
  width: auto;
  height: 18px;
  padding: 0 5px;
  border-radius: 4px;
  box-shadow: inset 0 0 0 1px var(--tone-text);
  font: 11px var(--font-mono);
  white-space: nowrap;
}
.more {
  margin-left: auto;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}
.readonly-status {
  color: var(--warning-text);
  font-size: var(--small-font-size);
}
</style>
