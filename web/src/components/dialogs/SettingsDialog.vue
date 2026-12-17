<script setup lang="ts">
// Theme, language and notifications.
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { setTheme } from '../../composables/useTheme.ts'
import {
  DEFAULT_MESSAGE_WINDOW_SIZE,
  MESSAGE_WINDOW_STEP,
  type LanguageChoice,
  type ThemeChoice,
} from '../../settings/model.ts'
import { useConnectionStore } from '../../stores/connection.ts'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useNoticesStore } from '../../stores/notices.ts'
import { useSettingsStore } from '../../stores/settings.ts'
import { useWorkspaceStore } from '../../stores/workspace.ts'
import { useUpdateStore } from '../../stores/update.ts'
import DialogButton from '../DialogButton.vue'
import ModalDialog from '../ModalDialog.vue'
import NotificationSettings from '../NotificationSettings.vue'
import Segmented from '../Segmented.vue'
const { t } = useI18n()
const dialogs = useDialogsStore()
const connection = useConnectionStore()
const store = useSettingsStore()

const notices = useNoticesStore()
const workspace = useWorkspaceStore()
const update = useUpdateStore()
const theme = computed<ThemeChoice>({
  get: () => store.settings.theme,
  set: setTheme,
})
const language = computed<LanguageChoice>({
  get: () => store.settings.language,
  set: (value) => store.update((draft) => (draft.language = value)),
})
const messageWindow = computed(() => store.settings.messageWindowSize)
const windowDraft = ref(String(store.settings.messageWindowSize))
watch(
  () => store.settings.messageWindowSize,
  (next) => {
    windowDraft.value = String(next)
  },
)

function parseWindowInput(raw: string): number | undefined {
  const trimmed = String(raw).trim()
  if (trimmed === '') return undefined
  const parsed = Number(trimmed)
  if (!Number.isFinite(parsed) || parsed < 0) return undefined
  return Math.round(parsed)
}

function setMessageWindow(next: number): void {
  const normalized = Math.max(0, Math.round(next))
  windowDraft.value = String(normalized)
  if (normalized !== store.settings.messageWindowSize) {
    store.update((draft) => {
      draft.messageWindowSize = normalized
    })
  }
}

function stepMessageWindow(delta: number): void {
  const base = parseWindowInput(String(windowDraft.value)) ?? store.settings.messageWindowSize
  setMessageWindow(Math.max(0, base + delta))
}

function commitWindowInput(): void {
  const parsed = parseWindowInput(String(windowDraft.value))
  if (parsed === undefined) {
    windowDraft.value = String(store.settings.messageWindowSize)
    return
  }
  setMessageWindow(parsed)
}

function onWindowEsc(event: KeyboardEvent): void {
  const saved = String(store.settings.messageWindowSize)
  if (String(windowDraft.value) !== saved) {
    event.preventDefault()
    event.stopPropagation()
    windowDraft.value = saved
  }
}

function resetMessageWindow(): void {
  setMessageWindow(DEFAULT_MESSAGE_WINDOW_SIZE)
}

const themes = computed(() => [
  { value: 'system' as const, label: t('dialog.settings.system') },
  { value: 'light' as const, label: t('dialog.settings.light') },
  { value: 'dark' as const, label: t('dialog.settings.dark') },
])
// The language names are not translated.
const languages = computed(() => [
  { value: 'system' as const, label: t('dialog.settings.system') },
  { value: 'en' as const, label: t('dialog.settings.english') },
  { value: 'zh-CN' as const, label: t('dialog.settings.chinese') },
])

const about = computed(() => {
  const client = connection.serverInfo?.version ?? ''
  const backend = connection.hello?.server_version ?? ''
  if (client && backend && client !== backend) {
    return t('dialog.settings.aboutMismatch', { client, backend })
  }
  const version = backend || client
  return version ? t('dialog.settings.about', { version }) : 'ref'
})

const currentVersion = computed(
  () =>
    update.status?.current_version ||
    connection.hello?.server_version ||
    connection.serverInfo?.version ||
    '',
)

const isCheckingUpdates = computed(() => update.checking || update.status?.phase === 'checking')

const updateSummary = computed(() => {
  const latest = update.status?.latest_version ?? ''
  if (update.hasUpdate && latest) {
    return t('update.statusAvailable', { latest })
  }
  if (update.isBusy) {
    return t('update.checking')
  }
  if ((latest || update.status?.checked_at != null) && currentVersion.value) {
    return t('dialog.settings.upToDate', { version: currentVersion.value })
  }
  return t('dialog.settings.updatesHint')
})

function reloadConfig(): void {
  connection
    .reloadConfig(workspace.effectiveCwd)
    .then(() => {
      update.clearReleasesCatalog()
      notices.push('info', t('command.reload.done'))
    })
    .catch(notices.pushError)
}
function signOut(): void {
  connection.signOut()
  dialogs.close()
}
</script>

<template>
  <ModalDialog :title="t('dialog.settings.title')" width="settings" @close="dialogs.close()">
    <div class="row">
      <span>{{ t('dialog.settings.theme') }}</span>
      <Segmented v-model="theme" :options="themes" :label="t('dialog.settings.theme')" />
    </div>
    <div class="row">
      <span>{{ t('dialog.settings.language') }}</span>
      <Segmented v-model="language" :options="languages" :label="t('dialog.settings.language')" />
    </div>
    <div class="row window-row">
      <div class="window-info">
        <span>{{ t('dialog.settings.messageWindow') }}</span>
        <span class="window-hint">{{ t('dialog.settings.messageWindowHint') }}</span>
      </div>
      <div class="window-controls">
        <DialogButton
          v-if="messageWindow !== DEFAULT_MESSAGE_WINDOW_SIZE"
          small
          :label="t('dialog.settings.reset')"
          @click="resetMessageWindow"
        />
        <div class="stepper">
          <button
            type="button"
            class="stepper-btn"
            :disabled="messageWindow <= 0"
            :aria-label="`-${MESSAGE_WINDOW_STEP}`"
            @click="stepMessageWindow(-MESSAGE_WINDOW_STEP)"
          >
            −
          </button>
          <input
            v-model="windowDraft"
            type="text"
            inputmode="numeric"
            class="stepper-input"
            :aria-label="t('dialog.settings.messageWindow')"
            @keydown.enter.prevent="commitWindowInput"
            @keydown.esc="onWindowEsc"
            @keydown.arrow-up.prevent="stepMessageWindow(MESSAGE_WINDOW_STEP)"
            @keydown.arrow-down.prevent="stepMessageWindow(-MESSAGE_WINDOW_STEP)"
            @blur="commitWindowInput"
          />
          <button
            type="button"
            class="stepper-btn"
            :aria-label="`+${MESSAGE_WINDOW_STEP}`"
            @click="stepMessageWindow(MESSAGE_WINDOW_STEP)"
          >
            +
          </button>
        </div>
      </div>
    </div>
    <NotificationSettings class="notifications" />
    <div class="row config-row">
      <span>{{ t('dialog.settings.config') }}</span>
      <div class="config-actions">
        <DialogButton small :label="t('dialog.settings.reloadConfig')" @click="reloadConfig" />
        <DialogButton
          small
          :label="t('dialog.settings.editConfig')"
          @click="dialogs.open({ kind: 'config' })"
        />
      </div>
    </div>
    <div class="row config-row backend-row">
      <div class="backend-info">
        <span>{{ t('dialog.settings.backend') }}</span>
        <span class="backend-detail">
          {{ connection.activeBackendUrl || t('dialog.backend.localAuto') }}
          <template v-if="connection.maskedBackendToken"> · {{ connection.maskedBackendToken }}</template>
        </span>
      </div>
      <DialogButton
        small
        :label="t('dialog.settings.switchBackend')"
        @click="dialogs.open({ kind: 'backend' })"
      />
    </div>
    <div v-if="connection.backendSource !== 'direct'" class="row config-row signout-row">
      <div class="backend-info">
        <span>{{ t('dialog.settings.signOutLabel') }}</span>
        <span class="window-hint">{{ t('dialog.settings.signOutHint') }}</span>
      </div>
      <DialogButton small class="signout-btn" :label="t('dialog.settings.signOut')" @click="signOut" />
    </div>
    <div class="row config-row update-row">
      <div class="update-info">
        <span>{{ t('dialog.settings.updatesTitle') }}</span>
        <span class="update-summary" :class="{ available: update.hasUpdate }">
          {{ updateSummary }}
        </span>
      </div>
      <div class="update-actions">
        <DialogButton
          small
          class="check-updates-btn"
          :label="isCheckingUpdates ? t('update.checking') : t('dialog.settings.checkUpdates')"
          :disabled="update.isBusy"
          @click="update.checkForUpdates(true)"
        />
        <DialogButton
          small
          class="open-update-btn"
          :kind="update.hasUpdate ? 'primary' : 'secondary'"
          :label="update.hasUpdate ? t('dialog.settings.openUpdate') : t('dialog.settings.releaseNotes')"
          @click="dialogs.open({ kind: 'update' })"
        />
      </div>
    </div>
    <div class="about-row">
      <p class="about">{{ about }}</p>
      <a
        class="github-link"
        href="https://github.com/GDNDZZK/ref"
        target="_blank"
        rel="noopener noreferrer"
        :aria-label="t('dialog.settings.github')"
        :title="t('dialog.settings.github')"
      >
        <svg
          xmlns="http://www.w3.org/2000/svg"
          width="16"
          height="16"
          viewBox="0 0 16 16"
          fill="currentColor"
          aria-hidden="true"
        >
          <path
            d="M6.766 11.328c-2.063-.25-3.516-1.734-3.516-3.656 0-.781.281-1.625.75-2.188-.203-.515-.172-1.609.063-2.062.625-.078 1.468.25 1.968.703.594-.187 1.219-.281 1.985-.281.765 0 1.39.094 1.953.265.484-.437 1.344-.765 1.969-.687.218.422.25 1.515.046 2.047.5.593.766 1.39.766 2.203 0 1.922-1.453 3.375-3.547 3.64.531.344.89 1.094.89 1.954v1.625c0 .468.391.734.86.547C13.781 14.359 16 11.53 16 8.03 16 3.61 12.406 0 7.984 0 3.563 0 0 3.61 0 8.031a7.88 7.88 0 0 0 5.172 7.422c.422.156.828-.125.828-.547v-1.25c-.219.094-.5.156-.75.156-1.031 0-1.64-.562-2.078-1.609-.172-.422-.36-.672-.719-.719-.187-.015-.25-.093-.25-.187 0-.188.313-.328.625-.328.453 0 .844.281 1.25.86.313.452.64.655 1.031.655s.641-.14 1-.5c.266-.265.47-.5.657-.656"
          />
        </svg>
      </a>
    </div>
  </ModalDialog>
</template>
<style scoped>
.row {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 16px;
  min-height: 48px;
  padding: 8px 0;
}

.row + .row {
  border-top: 1px solid var(--border);
}

.row :deep(.dialog-button) {
  flex: none;
}

.row :deep(.dialog-button .face) {
  white-space: nowrap;
}

.notifications {
  flex: none;
  border-top: 1px solid var(--border);
}

.notifications :deep(.row) {
  flex-wrap: wrap;
  padding: 6px 0;
}

.notifications :deep(.text-button) {
  flex: none;
}

.notifications :deep(.text-button .face) {
  white-space: nowrap;
}

.config-row {
  border-top: 1px solid var(--border);
}

.config-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.backend-info {
  display: flex;
  flex: 1 1 180px;
  flex-direction: column;
  min-width: 0;
  gap: 2px;
}

.backend-detail {
  overflow: hidden;
  color: var(--text-muted);
  font: var(--small-font-size) var(--font-mono);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.update-info {
  display: flex;
  flex: 1 1 180px;
  flex-direction: column;
  min-width: 0;
  gap: 2px;
}

.update-summary {
  overflow: hidden;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.update-summary.available {
  color: var(--accent-text);
}

.update-actions {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.window-info {
  display: flex;
  flex: 1 1 180px;
  flex-direction: column;
  min-width: 0;
  gap: 2px;
}

.window-hint {
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.window-controls {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.stepper {
  display: inline-flex;
  align-items: center;
  height: 28px;
  border-radius: 14px;
  background: var(--background);
  box-shadow: inset 0 0 0 1px var(--border);
  overflow: hidden;
}

.stepper:focus-within {
  box-shadow: inset 0 0 0 1px var(--accent-text);
}

.stepper-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 100%;
  color: var(--text-muted);
  font-size: var(--font-size);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.stepper-btn:not(:disabled):hover {
  background: var(--surface-hover);
  color: var(--text);
}

.stepper-btn:disabled {
  opacity: 0.4;
  cursor: default;
}

.stepper-input {
  width: 68px;
  height: 100%;
  padding: 0 4px;
  border: 0;
  outline: 0;
  background: transparent;
  color: var(--text);
  font: inherit;
  font-size: calc(var(--font-size) - 1px);
  font-variant-numeric: tabular-nums;
  text-align: center;
  appearance: textfield;
  -moz-appearance: textfield;
}

.stepper-input::-webkit-inner-spin-button,
.stepper-input::-webkit-outer-spin-button {
  -webkit-appearance: none;
  margin: 0;
}

.about-row {
  display: flex;
  flex: none;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin: 16px 0 0;
}

.about {
  flex: none;
  margin: 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  user-select: text;
}

.github-link {
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border-radius: var(--radius-small);
  color: var(--text-muted);
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.github-link:hover {
  background: var(--surface-hover);
  color: var(--text);
}

.github-link:focus-visible {
  outline: 2px solid var(--accent-text);
  outline-offset: 2px;
}

.github-link svg {
  display: block;
}
</style>
