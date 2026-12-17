// Self-update state: status, cached release catalog, on-demand release notes, actions, and restart/reload overlay.

import { defineStore } from 'pinia'
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { describeError } from '../errorMessage.ts'
import type { RefApi } from '../net/api.ts'
import type { ReleaseListPage, ReleaseSummary, UpdatePhase, UpdateStatusInfo } from '../proto/generated'
import { useConnectionStore } from './connection.ts'
import { useDialogsStore } from './dialogs.ts'
import { useNoticesStore } from './notices.ts'

export interface ApplyingOverlay {
  fromVersion: string
  toVersion: string
}

export interface LoadReleasesOptions {
  includePrerelease?: boolean
  force?: boolean
  useDefaultFilter?: boolean
}

const APPLY_INITIAL_DELAY_MS = 1500
const APPLY_POLL_INTERVAL_MS = 1500
const APPLY_FALLBACK_RELOAD_MS = 8000
const BUSY_PHASES: ReadonlySet<UpdatePhase> = new Set([
  'checking',
  'downloading',
  'verifying',
  'extracting',
  'applying',
])

export function isPrereleaseVersion(version: string): boolean {
  const trimmed = version.trim()
  const dash = trimmed.indexOf('-')
  if (dash < 0) return false
  const pre =
    trimmed
      .slice(dash + 1)
      .split('+')[0]
      ?.toLowerCase() ?? ''
  if (pre === '') return false
  return pre !== 'dev' && !pre.startsWith('dev.')
}

function isStatusError(info: UpdateStatusInfo): boolean {
  return info.phase === 'error' || Boolean(info.error)
}

function normalizeReleaseListPage(raw: unknown): ReleaseListPage | null {
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  if (!Array.isArray(record.releases)) return null
  return {
    releases: record.releases as ReleaseSummary[],
    page: typeof record.page === 'number' && Number.isFinite(record.page) ? record.page : 1,
    next_page:
      typeof record.next_page === 'number' && Number.isFinite(record.next_page) ? record.next_page : null,
    has_more: Boolean(record.has_more),
    include_prerelease: Boolean(record.include_prerelease),
  }
}

export const useUpdateStore = defineStore('update', () => {
  const connection = useConnectionStore()
  const dialogs = useDialogsStore()
  const notices = useNoticesStore()

  const status = shallowRef<UpdateStatusInfo | null>(null)
  const releases = shallowRef<ReleaseSummary[]>([])
  const releasesLoaded = ref(false)
  const releasesIncludePrerelease = ref<boolean | null>(null)
  const includePrerelease = ref(false)
  const loadingReleases = ref(false)
  const releasesError = ref<string | null>(null)
  const selectedReleaseDetail = shallowRef<ReleaseSummary | null>(null)
  const releaseDetailTag = ref<string | null>(null)
  const loadingReleaseDetail = ref(false)
  const releaseDetailError = ref<string | null>(null)
  const checking = ref(false)
  const applyingOverlay = shallowRef<ApplyingOverlay | null>(null)

  const hasUpdate = computed(() => Boolean(status.value?.has_update))
  const canApplyUpdate = computed(() => Boolean(status.value?.can_apply_update))
  const isBusy = computed(
    () => checking.value || (status.value !== null && BUSY_PHASES.has(status.value.phase)),
  )

  let releasesSerial = 0
  let detailGeneration = 0
  let ackedFromVersion: string | null = null
  let pollTimer: ReturnType<typeof setTimeout> | undefined
  let stopConnectionWatch: (() => void) | undefined
  let sawDisconnect = false
  let applyStartedAt = 0
  let reloading = false

  function tryGetApi(): RefApi | undefined {
    try {
      return connection.getApi()
    } catch {
      return undefined
    }
  }

  function clearApplyWait(): void {
    if (pollTimer !== undefined) {
      clearTimeout(pollTimer)
      pollTimer = undefined
    }
    stopConnectionWatch?.()
    stopConnectionWatch = undefined
    sawDisconnect = false
  }

  function triggerReload(): void {
    if (reloading) return
    reloading = true
    clearApplyWait()
    window.location.reload()
  }

  async function maybeAckJustUpdated(next: UpdateStatusInfo): Promise<void> {
    if (connection.readonly) return
    const from = next.just_updated_from
    if (!from || ackedFromVersion === from) return
    ackedFromVersion = from
    dialogs.open({ kind: 'update', highlightCurrent: true, fromVersion: from })
    const api = tryGetApi()
    if (!api) return
    try {
      status.value = await api.ackUpdated()
    } catch (error) {
      notices.pushError(error)
    }
  }

  async function applyStatus(next: UpdateStatusInfo): Promise<UpdateStatusInfo> {
    status.value = next
    await maybeAckJustUpdated(next)
    return status.value ?? next
  }

  async function refreshStatus(): Promise<UpdateStatusInfo | null> {
    if (connection.readonly) return null
    const api = tryGetApi()
    if (!api) return null
    try {
      const next = await api.getUpdateStatus()
      return await applyStatus(next)
    } catch (error) {
      notices.pushError(error)
      return null
    }
  }

  function currentVersion(): string {
    return (
      status.value?.current_version ||
      connection.hello?.server_version ||
      connection.serverInfo?.version ||
      ''
    )
  }

  function clearReleaseDetail(): void {
    detailGeneration++
    selectedReleaseDetail.value = null
    releaseDetailTag.value = null
    loadingReleaseDetail.value = false
    releaseDetailError.value = null
  }

  function clearReleasesCatalog(): void {
    releasesSerial++
    releases.value = []
    releasesLoaded.value = false
    releasesIncludePrerelease.value = null
    loadingReleases.value = false
    releasesError.value = null
  }

  function applyReleasesCatalog(result: ReleaseListPage): void {
    clearReleaseDetail()
    releases.value = [...result.releases]
    includePrerelease.value = result.include_prerelease
    releasesIncludePrerelease.value = result.include_prerelease
    releasesLoaded.value = true
    loadingReleases.value = false
    releasesError.value = null
  }

  async function checkForUpdates(
    force = true,
    includePrereleaseOverride?: boolean,
  ): Promise<UpdateStatusInfo | null> {
    const api = tryGetApi()
    if (!api) return null
    checking.value = true
    const startSerial = releasesSerial
    let effectivePrerelease: boolean | undefined = includePrereleaseOverride
    if (effectivePrerelease === undefined && isPrereleaseVersion(currentVersion())) {
      effectivePrerelease = true
    }
    let applied: UpdateStatusInfo | null
    let needsDialogReload = false
    try {
      const response = await api.checkUpdate({
        force,
        ...(effectivePrerelease !== undefined ? { includePrerelease: effectivePrerelease } : {}),
      })
      const next = response.status
      const isError = isStatusError(next)
      const catalog = normalizeReleaseListPage(response.catalog)
      if (releasesSerial === startSerial) {
        if (catalog) {
          releasesSerial++
          applyReleasesCatalog(catalog)
        } else if (!isError) {
          releasesLoaded.value = false
          releasesError.value = null
          needsDialogReload = dialogs.current?.kind === 'update'
        }
      }
      applied = await applyStatus(next)
    } catch (error) {
      notices.pushError(error)
      return null
    } finally {
      checking.value = false
    }
    if (needsDialogReload && releasesSerial === startSerial) {
      await loadReleases({ force: true })
    }
    return applied
  }

  async function loadReleases(includePrereleaseOrOptions?: boolean | LoadReleasesOptions): Promise<void> {
    const options: LoadReleasesOptions =
      typeof includePrereleaseOrOptions === 'boolean'
        ? { includePrerelease: includePrereleaseOrOptions }
        : (includePrereleaseOrOptions ?? {})

    if (options.includePrerelease !== undefined) {
      includePrerelease.value = options.includePrerelease
    }

    const wantPre = options.includePrerelease ?? includePrerelease.value
    const force = options.force ?? false
    const useDefaultFilter = options.useDefaultFilter ?? false

    if (!force && releasesLoaded.value && releasesIncludePrerelease.value === wantPre) {
      return
    }

    const api = tryGetApi()
    if (!api) return

    const serial = ++releasesSerial
    loadingReleases.value = true
    releasesError.value = null

    try {
      const result = await api.listReleases({
        ...(useDefaultFilter ? {} : { include_prerelease: wantPre }),
        summary_only: true,
      })
      if (serial !== releasesSerial) return

      applyReleasesCatalog(result)
    } catch (error) {
      if (serial !== releasesSerial) return
      releasesError.value = describeError(error)
    } finally {
      if (serial === releasesSerial) {
        loadingReleases.value = false
      }
    }
  }

  async function loadReleaseNotes(tag: string): Promise<void> {
    const trimmed = tag.trim()
    if (!trimmed) {
      clearReleaseDetail()
      return
    }
    const api = tryGetApi()
    if (!api) return

    const generation = ++detailGeneration
    if (releaseDetailTag.value !== trimmed) {
      selectedReleaseDetail.value = null
    }
    releaseDetailTag.value = trimmed
    loadingReleaseDetail.value = true
    releaseDetailError.value = null

    try {
      const detail = await api.getReleaseNotes(trimmed)
      if (generation !== detailGeneration) return
      selectedReleaseDetail.value = detail
    } catch (error) {
      if (generation !== detailGeneration) return
      releaseDetailError.value = describeError(error)
    } finally {
      if (generation === detailGeneration) {
        loadingReleaseDetail.value = false
      }
    }
  }

  function initIncludePrereleaseForCurrentVersion(): void {
    includePrerelease.value = isPrereleaseVersion(currentVersion())
  }

  async function setIncludePrerelease(enabled: boolean): Promise<void> {
    if (includePrerelease.value === enabled) return
    includePrerelease.value = enabled
    await loadReleases({ includePrerelease: enabled, force: true })
  }

  async function applyUpdate(tag?: string): Promise<UpdateStatusInfo | null> {
    const api = tryGetApi()
    if (!api) return null
    try {
      const next = await api.applyUpdate({
        ...(tag !== undefined ? { tag } : {}),
        includePrerelease: includePrerelease.value,
      })
      return await applyStatus(next)
    } catch (error) {
      notices.pushError(error)
      return null
    }
  }

  function handleUpdateStatus(next: UpdateStatusInfo): void {
    status.value = next
    void maybeAckJustUpdated(next)
  }

  async function pollForRestart(): Promise<void> {
    pollTimer = undefined
    if (!applyingOverlay.value || reloading) return
    if (typeof fetch === 'function') {
      try {
        const response = await fetch(window.location.href, { method: 'HEAD', cache: 'no-store' })
        if (!applyingOverlay.value || reloading) return
        if (response.ok && (sawDisconnect || Date.now() - applyStartedAt >= APPLY_FALLBACK_RELOAD_MS)) {
          triggerReload()
          return
        }
        if (!response.ok) sawDisconnect = true
      } catch {
        sawDisconnect = true
      }
    }
    if (!applyingOverlay.value || reloading) return
    pollTimer = setTimeout(() => {
      void pollForRestart()
    }, APPLY_POLL_INTERVAL_MS)
  }

  function handleUpdateApplying(fromVersion: string, toVersion: string): void {
    clearApplyWait()
    reloading = false
    applyingOverlay.value = { fromVersion, toVersion }
    sawDisconnect = connection.state !== 'open'
    applyStartedAt = Date.now()

    stopConnectionWatch = watch(
      () => connection.state,
      (next) => {
        if (!applyingOverlay.value || reloading) return
        if (next !== 'open') {
          sawDisconnect = true
          return
        }
        if (sawDisconnect) {
          triggerReload()
        }
      },
    )

    pollTimer = setTimeout(() => {
      void pollForRestart()
    }, APPLY_INITIAL_DELAY_MS)
  }

  function reset(): void {
    clearApplyWait()
    reloading = false
    clearReleasesCatalog()
    clearReleaseDetail()
    ackedFromVersion = null
    status.value = null
    includePrerelease.value = false
    checking.value = false
    applyingOverlay.value = null
  }

  watch(
    () => connection.state,
    (next, prev) => {
      if (prev === 'open' && next !== 'open') {
        clearReleasesCatalog()
        clearReleaseDetail()
      }
    },
    { flush: 'sync' },
  )

  onScopeDispose(() => {
    clearApplyWait()
  })

  return {
    status,
    releases,
    releasesLoaded,
    releasesIncludePrerelease,
    includePrerelease,
    loadingReleases,
    releasesError,
    selectedReleaseDetail,
    releaseDetailTag,
    loadingReleaseDetail,
    releaseDetailError,
    checking,
    applyingOverlay,
    hasUpdate,
    canApplyUpdate,
    isBusy,
    refreshStatus,
    checkForUpdates,
    loadReleases,
    clearReleasesCatalog,
    loadReleaseNotes,
    clearReleaseDetail,
    initIncludePrereleaseForCurrentVersion,
    setIncludePrerelease,
    applyUpdate,
    handleUpdateStatus,
    handleUpdateApplying,
    reset,
  }
})
