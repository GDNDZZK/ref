<script setup lang="ts">
// Self-update dialog: status header, paginated release catalog on the left,
// and Markdown release notes rendered through RichContent on the right.
import { computed, onMounted, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useNow } from '../../composables/useNow.ts'
import { relativeTimeText } from '../../shell/relativeTimeText.ts'
import { relativeTime } from '../../shell/sessionRow.ts'
import type { ReleaseSummary, UpdatePhase } from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useUpdateStore } from '../../stores/update.ts'
import DialogButton from '../DialogButton.vue'
import Icon from '../Icon.vue'
import ModalDialog from '../ModalDialog.vue'
import RichContent from '../RichContent.vue'
import ScrollTrack from '../ScrollTrack.vue'
import ToggleSwitch from '../ToggleSwitch.vue'

const DEFAULT_RELEASES_URL = 'https://github.com/GDNDZZK/ref/releases'
const CATALOG_LOAD_MORE_THRESHOLD_PX = 120

const PROGRESS_PHASES: ReadonlySet<UpdatePhase> = new Set([
  'downloading',
  'verifying',
  'extracting',
  'applying',
])

defineProps<{ highlightCurrent?: boolean; fromVersion?: string }>()

const { t, locale } = useI18n()
const now = useNow()
const connection = useConnectionStore()
const dialogs = useDialogsStore()
const update = useUpdateStore()

const catalogEl = useTemplateRef<HTMLElement>('catalogEl')
const notesEl = useTemplateRef<HTMLElement>('notesEl')
const selectedTag = ref<string | null>(null)
let resetSelectionPending = true
let resetRequestId = 0
let lastCatalogScrollTop = 0

function pickDefaultTag(list: readonly ReleaseSummary[]): string | null {
  if (list.length === 0) return null
  const current = list.find((item) => item.is_current)
  if (current) return current.tag
  return list[0]?.tag ?? null
}

watch(
  () => update.releases,
  (list) => {
    if (!resetSelectionPending && selectedTag.value && list.some((item) => item.tag === selectedTag.value)) {
      return
    }
    selectedTag.value = pickDefaultTag(list)
    resetSelectionPending = false
    if (notesEl.value) notesEl.value.scrollTop = 0
  },
  { immediate: true },
)

const selectedRelease = computed<ReleaseSummary | null>(
  () => update.releases.find((item) => item.tag === selectedTag.value) ?? null,
)

const currentVersion = computed(
  () =>
    update.status?.current_version ??
    connection.hello?.server_version ??
    connection.serverInfo?.version ??
    '',
)

const statusSummary = computed(() => {
  const info = update.status
  if (!info) return t('update.statusUnknown')
  if (info.has_update && info.latest_version) {
    return t('update.statusAvailable', { latest: info.latest_version })
  }
  if (!info.is_release_build) return t('update.statusDevBuild')
  if (info.checked_at !== null) return t('update.statusUpToDate')
  return t('update.statusUnknown')
})

const cannotApplyNote = computed(() => {
  const info = update.status
  if (!info || info.can_apply_update) return null
  if (info.cannot_apply_reason) return info.cannot_apply_reason
  return null
})

const githubUrl = computed(
  () => selectedRelease.value?.html_url || update.status?.latest_url || DEFAULT_RELEASES_URL,
)

const showProgress = computed(() => update.status !== null && PROGRESS_PHASES.has(update.status.phase))

const progressPercent = computed<number | null>(() => {
  const info = update.status
  if (!info || info.phase !== 'downloading' || !info.total_bytes || info.total_bytes <= 0) return null
  const pct = Math.round((info.downloaded_bytes / info.total_bytes) * 100)
  return Math.max(0, Math.min(100, pct))
})

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  const kb = bytes / 1024
  if (kb < 1024) return `${kb.toFixed(1)} KB`
  return `${(kb / 1024).toFixed(1)} MB`
}

const phaseLabel = computed(() => {
  const info = update.status
  if (!info) return ''
  if (info.phase === 'downloading') {
    if (info.total_bytes && info.total_bytes > 0 && progressPercent.value !== null) {
      return t('update.phaseDownloadingBytes', {
        downloaded: formatBytes(info.downloaded_bytes),
        total: formatBytes(info.total_bytes),
        percent: progressPercent.value,
      })
    }
    return t('update.phaseDownloading')
  }
  if (info.phase === 'verifying') return t('update.phaseVerifying')
  if (info.phase === 'extracting') return t('update.phaseExtracting')
  if (info.phase === 'applying') return t('update.phaseApplying')
  return ''
})

const checkButtonLabel = computed(() =>
  update.checking || update.status?.phase === 'checking' ? t('update.checking') : t('update.checkNow'),
)

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

function formatRelativeDate(raw: string): string {
  const trimmed = raw.trim()
  if (trimmed === '') return ''
  const publishedMs = Date.parse(trimmed)
  if (!Number.isFinite(publishedMs)) return trimmed
  return relativeTimeText(relativeTime(publishedMs, now.value), t, locale.value)
}

function formatLocaleDate(date: Date): string {
  return new Intl.DateTimeFormat(locale.value, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
  }).format(date)
}

function formatExactTimestamp(raw: string): string {
  const trimmed = raw.trim()
  if (trimmed === '') return ''
  const dateOnly = /^(\d{4})-(\d{2})-(\d{2})$/.exec(trimmed)
  if (dateOnly) {
    const year = Number(dateOnly[1])
    const month = Number(dateOnly[2])
    const day = Number(dateOnly[3])
    const localDate = new Date(year, month - 1, day)
    if (Number.isNaN(localDate.getTime())) return trimmed
    return formatLocaleDate(localDate)
  }
  const parsed = new Date(trimmed)
  if (Number.isNaN(parsed.getTime())) return trimmed
  const hh = pad2(parsed.getHours())
  const min = pad2(parsed.getMinutes())
  const ss = pad2(parsed.getSeconds())
  return `${formatLocaleDate(parsed)} ${hh}:${min}:${ss}`
}

function isLatestRelease(index: number): boolean {
  return index === 0
}

function selectRelease(tag: string): void {
  resetSelectionPending = false
  selectedTag.value = tag
  if (notesEl.value) notesEl.value.scrollTop = 0
}

async function runResetReleases(task: () => Promise<void>): Promise<void> {
  const requestId = ++resetRequestId
  const previousReleases = update.releases
  resetSelectionPending = true
  lastCatalogScrollTop = 0
  await task()
  if (
    requestId === resetRequestId &&
    (update.releasesError !== null || update.releases === previousReleases)
  ) {
    resetSelectionPending = false
  }
}

async function onCheck(): Promise<void> {
  await update.checkForUpdates(true, update.includePrerelease)
  await runResetReleases(() => update.loadReleases(true))
}

function onApply(): void {
  void update.applyUpdate(update.status?.latest_tag ?? undefined)
}

function onTogglePrerelease(enabled: boolean): void {
  void runResetReleases(() => update.setIncludePrerelease(enabled))
}

function onLoadMore(): void {
  void update.loadMoreReleases()
}

function onCatalogScroll(): void {
  const el = catalogEl.value
  if (!el) return
  const currentTop = el.scrollTop
  const scrollingDown = currentTop > lastCatalogScrollTop
  lastCatalogScrollTop = currentTop
  if (!scrollingDown) return
  if (el.scrollHeight <= el.clientHeight) return
  const distanceToBottom = el.scrollHeight - currentTop - el.clientHeight
  if (distanceToBottom > CATALOG_LOAD_MORE_THRESHOLD_PX) return
  if (!update.hasMore || update.loadingReleases || update.releasesError !== null) return
  void update.loadMoreReleases()
}

function onRetryReleases(): void {
  if (update.releases.length === 0) {
    void runResetReleases(() => update.loadReleases(true))
    return
  }
  void update.loadReleases(false)
}

onMounted(() => {
  update.initIncludePrereleaseForCurrentVersion()
  void update.refreshStatus()
  void runResetReleases(() => update.loadReleases(true, true))
})
</script>

<template>
  <ModalDialog class="update-modal" :title="t('update.title')" width="wide" @close="dialogs.close()">
    <template v-if="fromVersion && currentVersion" #title-extra>
      <span class="updated-pill">
        <Icon icon="check-16" class="updated-pill-icon" />
        <span class="updated-pill-text">{{
          t('update.justUpdated', { from: fromVersion, to: currentVersion })
        }}</span>
      </span>
    </template>
    <div class="update-shell">
      <div class="topbar">
        <div class="status-info">
          <div class="version-line">
            <span v-if="currentVersion" class="current-version">
              {{ t('update.currentVersion', { version: currentVersion }) }}
            </span>
            <span class="status-summary" :class="{ available: update.hasUpdate }">
              {{ statusSummary }}
            </span>
          </div>
          <p v-if="cannotApplyNote" class="cannot-apply-note">{{ cannotApplyNote }}</p>
        </div>

        <div class="topbar-actions">
          <DialogButton
            small
            class="check-btn"
            :label="checkButtonLabel"
            :disabled="update.isBusy"
            @click="onCheck"
          />
          <a class="github-btn" :href="githubUrl" target="_blank" rel="noopener noreferrer">
            <span>{{ t('update.viewOnGithub') }}</span>
            <Icon icon="external-link-16" class="github-icon" />
          </a>
          <DialogButton
            v-if="update.hasUpdate && update.canApplyUpdate"
            small
            kind="primary"
            class="apply-btn"
            :label="t('update.updateNow')"
            :disabled="update.isBusy"
            @click="onApply"
          />
        </div>
      </div>

      <div v-if="showProgress" class="progress-bar-wrap" role="status" aria-live="polite">
        <span class="progress-label">{{ phaseLabel }}</span>
        <div class="progress-track">
          <div
            class="progress-fill"
            :class="{ indeterminate: progressPercent === null }"
            :style="progressPercent !== null ? { width: `${progressPercent}%` } : undefined"
          />
        </div>
      </div>

      <div v-if="update.status?.error" class="alert error" role="alert">
        <Icon icon="error-16" class="alert-icon" />
        <span>{{ update.status.error }}</span>
      </div>

      <div class="body">
        <aside class="catalog-pane">
          <div class="catalog-toolbar">
            <label class="prerelease-toggle">
              <span>{{ t('update.includePrerelease') }}</span>
              <ToggleSwitch
                :model-value="update.includePrerelease"
                :label="t('update.includePrerelease')"
                :disabled="update.loadingReleases"
                @update:model-value="onTogglePrerelease"
              />
            </label>
          </div>

          <div class="catalog-list-wrap">
            <div
              ref="catalogEl"
              class="catalog-list"
              role="listbox"
              :aria-label="t('update.catalogLabel')"
              @scroll="onCatalogScroll"
            >
              <p v-if="update.loadingReleases && update.releases.length === 0" class="catalog-state">
                {{ t('update.loadingReleases') }}
              </p>

              <div v-else-if="update.releasesError && update.releases.length === 0" class="catalog-error">
                <p>{{ update.releasesError }}</p>
                <DialogButton small :label="t('update.retry')" @click="onRetryReleases" />
              </div>

              <p v-else-if="update.releases.length === 0" class="catalog-state">
                {{ t('update.emptyReleases') }}
              </p>

              <template v-else>
                <button
                  v-for="(release, index) in update.releases"
                  :key="release.tag"
                  type="button"
                  role="option"
                  class="release-item"
                  :class="{ active: release.tag === selectedTag }"
                  :aria-selected="release.tag === selectedTag"
                  @click="selectRelease(release.tag)"
                >
                  <div class="release-row-top">
                    <span class="release-tag">{{ release.tag }}</span>
                    <span class="release-date" :title="formatExactTimestamp(release.published_at)">
                      {{ formatRelativeDate(release.published_at) }}
                    </span>
                  </div>
                  <div class="release-pills">
                    <span v-if="release.is_current" class="pill current">{{ t('update.pillCurrent') }}</span>
                    <span v-if="isLatestRelease(index)" class="pill latest">
                      {{ t('update.pillLatest') }}
                    </span>
                    <span v-if="release.prerelease" class="pill prerelease">
                      {{ t('update.pillPrerelease') }}
                    </span>
                    <span v-else class="pill stable">
                      {{ t('update.pillStable') }}
                    </span>
                  </div>
                </button>

                <div v-if="update.releasesError" class="catalog-inline-error" role="alert">
                  <span>{{ update.releasesError }}</span>
                  <DialogButton small :label="t('update.retry')" @click="onRetryReleases" />
                </div>

                <p
                  v-else-if="update.loadingReleases && update.releases.length > 0"
                  class="catalog-more-state"
                >
                  {{ t('update.loadingMore') }}
                </p>

                <div v-else-if="update.hasMore" class="load-more-wrap">
                  <DialogButton
                    small
                    class="load-more-btn"
                    :label="t('update.loadMore')"
                    :disabled="update.loadingReleases"
                    @click="onLoadMore"
                  />
                </div>
              </template>
            </div>
            <ScrollTrack :target="catalogEl" />
          </div>
        </aside>

        <div class="notes-wrap">
          <div ref="notesEl" class="notes-pane">
            <template v-if="selectedRelease">
              <header class="notes-header">
                <div class="notes-heading">
                  <h3 class="notes-title">{{ selectedRelease.name || selectedRelease.tag }}</h3>
                  <div class="notes-meta">
                    <span
                      v-if="selectedRelease.name && selectedRelease.name !== selectedRelease.tag"
                      class="meta-tag"
                    >
                      {{ selectedRelease.tag }}
                    </span>
                    <span class="meta-date">{{ formatExactTimestamp(selectedRelease.published_at) }}</span>
                    <span v-if="selectedRelease.is_current" class="pill current">
                      {{ t('update.pillCurrent') }}
                    </span>
                    <span v-if="selectedRelease.prerelease" class="pill prerelease">
                      {{ t('update.pillPrerelease') }}
                    </span>
                    <span v-else class="pill stable">
                      {{ t('update.pillStable') }}
                    </span>
                  </div>
                </div>
                <a
                  class="notes-github-link"
                  :href="selectedRelease.html_url"
                  target="_blank"
                  rel="noopener noreferrer"
                >
                  <span>{{ t('update.viewOnGithub') }}</span>
                  <Icon icon="external-link-16" class="github-icon" />
                </a>
              </header>

              <div class="notes-body">
                <RichContent
                  v-if="selectedRelease.body.trim() !== ''"
                  :text="selectedRelease.body"
                  :key-prefix="`release:${selectedRelease.tag}`"
                />
                <p v-else class="notes-empty">{{ t('update.noNotes') }}</p>
              </div>
            </template>

            <div v-else class="notes-placeholder">
              {{ update.loadingReleases ? t('update.loadingReleases') : t('update.selectRelease') }}
            </div>
          </div>
          <ScrollTrack :target="notesEl" />
        </div>
      </div>
    </div>
  </ModalDialog>
</template>

<style scoped>
.update-modal.dialog.wide {
  width: min(var(--config-dialog-width), calc(100vw - 24px));
  height: min(720px, 84vh);
  max-height: 84vh;
}

.update-modal :deep(.content) {
  padding: 0;
  overflow: hidden;
}

.updated-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-width: 0;
  height: 22px;
  padding: 0 8px;
  border: 1px solid var(--success);
  border-radius: 11px;
  background: var(--diff-added-background);
  color: var(--success-text);
  font-size: var(--micro-font-size);
  font-weight: 600;
  line-height: 1;
  white-space: nowrap;
}

.updated-pill-icon {
  width: 12px;
  height: 12px;
}

.updated-pill-icon :deep(svg) {
  width: 12px;
  height: 12px;
}

.updated-pill-text {
  overflow: hidden;
  text-overflow: ellipsis;
}

.update-shell {
  display: flex;
  flex: 1;
  flex-direction: column;
  min-height: 0;
}

.topbar {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px 16px;
  padding: 10px 22px 12px;
  border-top: 1px solid var(--border);
  border-bottom: 1px solid var(--border);
}

.status-info {
  display: flex;
  flex: 1 1 240px;
  flex-direction: column;
  min-width: 0;
  gap: 3px;
}

.version-line {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 8px;
}

.current-version {
  font-family: var(--font-mono);
  font-size: var(--code-font-size);
  font-weight: 600;
  color: var(--text);
}

.status-summary {
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.status-summary.available {
  color: var(--accent-text);
  font-weight: 500;
}

.cannot-apply-note {
  margin: 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  line-height: 1.35;
}

.topbar-actions {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.github-btn,
.notes-github-link {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 12px;
  border-radius: 14px;
  background: var(--surface);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text);
  font-size: calc(var(--font-size) - 1px);
  text-decoration: none;
  white-space: nowrap;
  transition: background-color var(--motion-quick) var(--motion-ease);
}

.github-btn:hover,
.notes-github-link:hover {
  background: var(--surface-hover);
}

.github-icon {
  flex: none;
  color: var(--text-muted);
}

.progress-bar-wrap {
  display: flex;
  flex: none;
  flex-direction: column;
  gap: 6px;
  padding: 10px 22px;
  border-bottom: 1px solid var(--border);
  background: var(--code-background);
}

.progress-label {
  color: var(--text-muted);
  font-size: var(--small-font-size);
  font-variant-numeric: tabular-nums;
}

.progress-track {
  position: relative;
  width: 100%;
  height: 5px;
  border-radius: 3px;
  background: var(--border);
  overflow: hidden;
}

.progress-fill {
  height: 100%;
  border-radius: 3px;
  background: var(--accent);
  transition: width var(--motion-standard) var(--motion-ease);
}

.progress-fill.indeterminate {
  width: 38%;
  animation: progress-slide 1.2s ease-in-out infinite;
}

@keyframes progress-slide {
  0% {
    translate: -100% 0;
  }
  100% {
    translate: 280% 0;
  }
}

.alert {
  display: flex;
  flex: none;
  align-items: flex-start;
  gap: 8px;
  margin: 10px 22px 0;
  padding: 8px 12px;
  border-radius: var(--radius-small);
  font-size: var(--small-font-size);
  line-height: 1.4;
}

.alert.error {
  background: var(--error-surface);
  box-shadow: inset 0 0 0 1px var(--error-border);
  color: var(--danger-text);
}

.alert-icon {
  flex: none;
  margin-top: 1px;
}

.body {
  display: flex;
  flex: 1;
  min-height: 0;
}

.catalog-pane {
  display: flex;
  flex: 0 0 248px;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  border-right: 1px solid var(--border);
}

.catalog-toolbar {
  display: flex;
  flex: none;
  align-items: center;
  padding: 10px 14px;
  border-bottom: 1px solid var(--border);
}

.prerelease-toggle {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  width: 100%;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  cursor: pointer;
  user-select: none;
}

.catalog-list-wrap {
  position: relative;
  display: flex;
  flex: 1;
  flex-direction: column;
  min-height: 0;
}

.catalog-list {
  display: flex;
  flex: 1;
  flex-direction: column;
  gap: 4px;
  min-height: 0;
  padding: 10px;
  overflow-y: auto;
}

.catalog-list.overlay-scroll-active {
  padding-right: 22px;
}

.release-item {
  display: flex;
  flex: none;
  flex-direction: column;
  gap: 5px;
  width: 100%;
  padding: 9px 10px;
  border-radius: var(--radius-small);
  color: var(--text);
  text-align: left;
  transition:
    background-color var(--motion-quick) var(--motion-ease),
    box-shadow var(--motion-quick) var(--motion-ease);
}

.release-item:hover {
  background: var(--surface-hover);
}

.release-item.active {
  background: var(--user-bubble);
  box-shadow: inset 0 0 0 1px var(--user-bubble-border);
}

.release-row-top {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
}

.release-tag {
  min-width: 0;
  overflow: hidden;
  font-family: var(--font-mono);
  font-size: var(--code-font-size);
  font-weight: 600;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.release-date {
  flex: none;
  color: var(--text-muted);
  font-size: var(--micro-font-size);
  white-space: nowrap;
}

.release-pills {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.pill {
  display: inline-flex;
  align-items: center;
  height: 18px;
  padding: 0 6px;
  border-radius: 9px;
  font-size: var(--micro-font-size);
  font-weight: 500;
  line-height: 1;
}

.pill.current {
  background: var(--diff-added-background);
  color: var(--success-text);
}

.pill.latest {
  background: var(--user-bubble);
  color: var(--accent-text);
}

.pill.prerelease {
  background: var(--warning-surface);
  color: var(--warning-text);
}

.pill.stable {
  background: var(--code-background);
  box-shadow: inset 0 0 0 1px var(--border);
  color: var(--text-muted);
}

.catalog-state {
  margin: 16px 8px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  text-align: center;
}

.catalog-error,
.catalog-inline-error {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  padding: 12px 8px;
  color: var(--danger-text);
  font-size: var(--small-font-size);
  text-align: center;
}

.catalog-error p {
  margin: 0;
}

.catalog-more-state {
  margin: 8px 0 4px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
  text-align: center;
}

.load-more-wrap {
  display: flex;
  justify-content: center;
  padding: 8px 0 4px;
}

.notes-wrap {
  position: relative;
  display: flex;
  flex: 1;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
}

.notes-pane {
  display: flex;
  flex: 1;
  flex-direction: column;
  gap: 14px;
  min-width: 0;
  min-height: 0;
  padding: 16px 22px 22px;
  overflow-y: auto;
  user-select: text;
}

.notes-pane.overlay-scroll-active {
  padding-right: 32px;
}

.notes-header {
  display: flex;
  flex: none;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px 14px;
  padding-bottom: 12px;
  border-bottom: 1px solid var(--border);
}

.notes-heading {
  display: flex;
  flex: 1 1 200px;
  flex-direction: column;
  min-width: 0;
  gap: 6px;
}

.notes-title {
  margin: 0;
  font-size: calc(var(--font-size) + 2px);
  font-weight: 700;
  word-break: break-word;
}

.notes-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.meta-tag {
  font-family: var(--font-mono);
  font-size: var(--code-font-size);
}

.meta-date {
  font-variant-numeric: tabular-nums;
}

.notes-body {
  min-width: 0;
}

.notes-empty,
.notes-placeholder {
  margin: 24px 0;
  color: var(--text-muted);
  font-size: var(--secondary-font-size);
  text-align: center;
}

@media (max-width: 720px) {
  .body {
    flex-direction: column;
  }

  .catalog-pane {
    flex: 0 0 auto;
    max-height: 220px;
    border-right: 0;
    border-bottom: 1px solid var(--border);
  }
}

@media (prefers-reduced-motion: reduce) {
  .progress-fill.indeterminate {
    animation: none;
    width: 100%;
    opacity: 0.55;
  }
}
</style>
