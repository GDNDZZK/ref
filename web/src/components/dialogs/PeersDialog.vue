<script setup lang="ts">
// The /peers commands in one dialog: other sessions, this session's name, inbox and outbox.
import { computed, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { PeersTab } from '../../stores/dialogs.ts'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useWorkspaceStore } from '../../stores/workspace.ts'
import DialogButton from '../DialogButton.vue'
import ModalDialog from '../ModalDialog.vue'
import Segmented from '../Segmented.vue'
import ScrollTrack from '../ScrollTrack.vue'
import TextField from '../TextField.vue'
import { describeError } from '../../errorMessage.ts'

// The backend command each tab runs.
const COMMAND_BY_TAB: Record<PeersTab, string> = {
  peers: 'peers',
  name: 'peers-name',
  inbox: 'peers-inbox',
  outbox: 'peers-outbox',
}

const props = defineProps<{ sessionId: string; tab: PeersTab; name?: string }>()
const { t } = useI18n()
const dialogs = useDialogsStore()
const workspace = useWorkspaceStore()

const tab = ref<PeersTab>(props.tab)
const outputEl = useTemplateRef<HTMLElement>('outputEl')
const text = ref<string>()
const failed = ref(false)
const newName = ref(workspace.infoOf(props.sessionId)?.name ?? '')
const nameError = ref('')

const tabs = computed(() => [
  { value: 'peers' as const, label: t('dialog.peers.peers') },
  { value: 'name' as const, label: t('dialog.peers.name') },
  { value: 'inbox' as const, label: t('dialog.peers.inbox') },
  { value: 'outbox' as const, label: t('dialog.peers.outbox') },
])

let latest = 0

// Runs the backend command of a tab; `args` is only used by the name tab.
async function load(args = ''): Promise<void> {
  const mine = ++latest
  text.value = undefined
  failed.value = false
  try {
    const result = await workspace.peerCommand(props.sessionId, COMMAND_BY_TAB[tab.value], args)
    if (mine === latest) text.value = result
  } catch (error) {
    if (mine !== latest) return
    text.value = describeError(error)
    failed.value = true
  }
}

watch(tab, () => void load())
void load(tab.value === 'name' ? (props.name ?? '') : '')

async function setName(): Promise<void> {
  const next = newName.value.trim()
  if (next === '') return
  nameError.value = ''
  try {
    await workspace.peerCommand(props.sessionId, COMMAND_BY_TAB.name, next)
    await load()
  } catch (error) {
    nameError.value = describeError(error)
  }
}
</script>

<template>
  <ModalDialog :title="t('dialog.peers.title')" width="wide" @close="dialogs.close()">
    <Segmented v-model="tab" :options="tabs" :label="t('dialog.peers.title')" class="tabs" />
    <div class="output-wrap">
      <Transition name="swap" mode="out-in">
        <pre ref="outputEl" :key="`${tab}:${text}`" class="output" :class="{ failed }">{{
          text ?? t('dialog.peers.loading')
        }}</pre>
      </Transition>
      <ScrollTrack :target="outputEl" />
    </div>
    <div v-if="tab === 'name'" class="name">
      <TextField v-model="newName" :label="t('dialog.peers.nameLabel')" :error="nameError" @enter="setName" />
      <DialogButton
        kind="primary"
        :label="t('dialog.peers.setName')"
        :disabled="newName.trim() === ''"
        @click="setName"
      />
    </div>
  </ModalDialog>
</template>

<style scoped>
.tabs {
  margin-bottom: 12px;
}

.output-wrap {
  position: relative;
  display: flex;
  flex: 0 1 auto;
  flex-direction: column;
  min-height: 0;
}

.output {
  box-sizing: border-box;
  min-height: 200px;
  margin: 0;
  padding: 14px;
  overflow: auto;
  border-radius: var(--radius);
  background: var(--code-background);
  box-shadow: inset 0 0 0 1px var(--border);
  font: var(--code-font-size) / 1.45 var(--font-mono);
  white-space: pre-wrap;
  user-select: text;
}

.output.overlay-scroll-active {
  padding-right: 28px;
}

.output.failed {
  color: var(--danger-text);
}

.name {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 4px;
  margin-top: 14px;
}

.name > :first-child {
  align-self: stretch;
}

.swap-enter-active,
.swap-leave-active {
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.swap-enter-from,
.swap-leave-to {
  opacity: 0;
}
</style>
