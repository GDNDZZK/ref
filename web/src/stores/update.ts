// Self-update state: status, paginated release catalog, actions, and restart/reload overlay.

import { defineStore } from 'pinia'
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { describeError } from '../errorMessage.ts'
import type { RefApi } from '../net/api.ts'
import type { ReleaseSummary, UpdatePhase, UpdateStatusInfo } from '../proto/generated'
import { useConnectionStore } from './connection.ts'
import { useDialogsStore } from './dialogs.ts'
import { useNoticesStore } from './notices.ts'

export interface ApplyingOverlay {
  fromVersion: string
  toVersion: string
}

const DEFAULT_RELEASES_PER_PAGE = 10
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

export const useUpdateStore = defineStore('update', () => {
  const connection = useConnectionStore()
  const dialogs = useDialogsStore()
  const notices = useNoticesStore()

  const status = shallowRef<UpdateStatusInfo | null>(null)
  const releases = shallowRef<ReleaseSummary[]>([])
  const page = ref(0)
  const nextPage = ref<number | null>(null)
  const hasMore = ref(false)
  const includePrerelease = ref(false)
  const loadingReleases = ref(false)
  const releasesError = ref<string | null>(null)
  const checking = ref(false)
  const applyingOverlay = shallowRef<ApplyingOverlay | null>(null)

  const hasUpdate = computed(() => Boolean(status.value?.has_update))
  const canApplyUpdate = computed(() => Boolean(status.value?.can_apply_update))
  const isBusy = computed(
    () => checking.value || (status.value !== null && BUSY_PHASES.has(status.value.phase)),
  )

  let releasesSerial = 0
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

  async function checkForUpdates(
    force = true,
    includePrereleaseOverride?: boolean,
  ): Promise<UpdateStatusInfo | null> {
    const api = tryGetApi()
    if (!api) return null
    checking.value = true
    let effectivePrerelease: boolean | undefined = includePrereleaseOverride
    if (effectivePrerelease === undefined && isPrereleaseVersion(currentVersion())) {
      effectivePrerelease = true
    }
    try {
      const next = await api.checkUpdate({
        force,
        ...(effectivePrerelease !== undefined ? { includePrerelease: effectivePrerelease } : {}),
      })
      return await applyStatus(next)
    } catch (error) {
      notices.pushError(error)
      return null
    } finally {
      checking.value = false
    }
  }

  async function loadReleases(reset = true, useDefaultFilter = false): Promise<void> {
    if (!reset && (!hasMore.value || loadingReleases.value)) return
    const api = tryGetApi()
    if (!api) return

    const serial = ++releasesSerial
    const targetPage = reset ? 1 : (nextPage.value ?? page.value + 1)
    const omitFilter = reset && useDefaultFilter
    loadingReleases.value = true
    releasesError.value = null

    try {
      const result = await api.listReleases({
        page: targetPage,
        perPage: DEFAULT_RELEASES_PER_PAGE,
        ...(omitFilter ? {} : { includePrerelease: includePrerelease.value }),
      })
      if (serial !== releasesSerial) return

      const seen = new Set<string>()
      const merged: ReleaseSummary[] = []
      const source = reset ? result.releases : [...releases.value, ...result.releases]
      for (const item of source) {
        if (seen.has(item.tag)) continue
        seen.add(item.tag)
        merged.push(item)
      }

      releases.value = merged
      page.value = result.page
      nextPage.value = result.next_page
      hasMore.value = result.has_more
      includePrerelease.value = result.include_prerelease
    } catch (error) {
      if (serial !== releasesSerial) return
      releasesError.value = describeError(error)
    } finally {
      if (serial === releasesSerial) {
        loadingReleases.value = false
      }
    }
  }

  async function loadMoreReleases(): Promise<void> {
    await loadReleases(false)
  }

  function initIncludePrereleaseForCurrentVersion(): void {
    includePrerelease.value = isPrereleaseVersion(currentVersion())
  }

  async function setIncludePrerelease(enabled: boolean): Promise<void> {
    if (includePrerelease.value === enabled) return
    includePrerelease.value = enabled
    await loadReleases(true)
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
    releasesSerial++
    ackedFromVersion = null
    status.value = null
    releases.value = []
    page.value = 0
    nextPage.value = null
    hasMore.value = false
    includePrerelease.value = false
    loadingReleases.value = false
    releasesError.value = null
    checking.value = false
    applyingOverlay.value = null
  }

  onScopeDispose(() => {
    clearApplyWait()
  })

  return {
    status,
    releases,
    page,
    nextPage,
    hasMore,
    includePrerelease,
    loadingReleases,
    releasesError,
    checking,
    applyingOverlay,
    hasUpdate,
    canApplyUpdate,
    isBusy,
    refreshStatus,
    checkForUpdates,
    loadReleases,
    loadMoreReleases,
    initIncludePrereleaseForCurrentVersion,
    setIncludePrerelease,
    applyUpdate,
    handleUpdateStatus,
    handleUpdateApplying,
    reset,
  }
})
