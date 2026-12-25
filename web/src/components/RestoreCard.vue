<script setup lang="ts">
// Asks whether to bring back the sessions that were open when the backend last stopped. It sits
// above the Running list and stays while that section is folded. Restore brings them all back and
// starts the interrupted ones; Ignore leaves them in the history.
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { RestoreOffer } from '../proto/generated'
import { sessionLabel } from '../shell/sessionRow.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import DialogButton from './DialogButton.vue'

const MAX_LISTED_SESSIONS = 5

const props = defineProps<{ offer: RestoreOffer | undefined }>()
const { t } = useI18n()
const workspace = useWorkspaceStore()

const count = computed(() => props.offer?.sessions.length ?? 0)
const listed = computed(() => props.offer?.sessions.slice(0, MAX_LISTED_SESSIONS) ?? [])
const hiddenCount = computed(() => count.value - listed.value.length)

const stateLabel = (interrupted: boolean): string => t(interrupted ? 'restore.interrupted' : 'restore.idle')
</script>

<template>
  <Transition name="restore">
    <div v-if="offer" class="slot">
      <section class="restore-card">
        <h3 class="title">{{ t('restore.title', { count }, count) }}</h3>
        <ul class="sessions">
          <li v-for="{ info, interrupted } in listed" :key="info.id" class="session">
            <span class="name">{{ sessionLabel(info) }}</span>
            <span class="state" :class="{ interrupted }">{{ stateLabel(interrupted) }}</span>
          </li>
        </ul>
        <p v-if="hiddenCount > 0" class="more">{{ t('restore.more', { count: hiddenCount }) }}</p>
        <div class="actions">
          <DialogButton
            small
            kind="primary"
            :label="t('restore.restore')"
            :disabled="workspace.answeringRestore"
            @click="workspace.answerRestore(true)"
          />
          <DialogButton
            small
            :label="t('restore.ignore')"
            :disabled="workspace.answeringRestore"
            @click="workspace.answerRestore(false)"
          />
        </div>
      </section>
    </div>
  </Transition>
</template>

<style scoped>
.slot {
  display: grid;
  flex: none;
  grid-template-rows: 1fr;
  transition:
    grid-template-rows var(--motion-standard) var(--motion-ease),
    opacity var(--motion-standard) var(--motion-ease);
}

.restore-card {
  min-height: 0;
  margin: 0 0 4px;
  padding: 8px 10px 10px;
  overflow: hidden;
  border-radius: var(--radius);
  background: var(--surface);
  box-shadow: inset 0 0 0 1px var(--border);
}

.restore-enter-from,
.restore-leave-to {
  grid-template-rows: 0fr;
  opacity: 0;
}

.title {
  margin: 0;
  font-size: var(--small-font-size);
  font-weight: 600;
}

.sessions {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 6px 0 0;
  padding: 0;
  list-style: none;
}

.session {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
  font-size: var(--small-font-size);
}

.name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.state {
  flex: none;
  color: var(--text-muted);
}

.state.interrupted {
  color: var(--warning-text);
}

.more {
  margin: 4px 0 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.actions {
  display: flex;
  gap: 8px;
  margin-top: 10px;
}
</style>
