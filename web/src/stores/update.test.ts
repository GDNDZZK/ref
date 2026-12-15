import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import type { RefApi } from '../net/api.ts'
import type { ReleaseListPage, ReleaseSummary, UpdateStatusInfo } from '../proto/generated'
import { useConnectionStore } from './connection.ts'
import { useDialogsStore } from './dialogs.ts'
import { isPrereleaseVersion, useUpdateStore } from './update.ts'

function makeStatus(overrides: Partial<UpdateStatusInfo> = {}): UpdateStatusInfo {
  return {
    current_version: '0.2.7',
    is_release_build: true,
    release_target: 'x86_64-unknown-linux-gnu',
    latest_version: '0.2.7',
    latest_tag: 'v0.2.7',
    latest_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
    latest_prerelease: false,
    has_update: false,
    can_apply_update: false,
    cannot_apply_reason: null,
    phase: 'idle',
    downloaded_bytes: 0,
    total_bytes: null,
    error: null,
    checked_at: 1760000120000,
    just_updated_from: null,
    ...overrides,
  }
}

function makeRelease(overrides: Partial<ReleaseSummary> = {}): ReleaseSummary {
  return {
    tag: 'v0.2.7',
    name: 'Release v0.2.7',
    body: '### Highlights\n- Built-in updater and proxy support.',
    published_at: '2026-03-01T12:00:00Z',
    html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
    prerelease: false,
    is_current: false,
    has_matching_asset: true,
    ...overrides,
  }
}

describe('useUpdateStore', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('acknowledges just_updated_from once and opens UpdateDialog with highlightCurrent', async () => {
    const connection = useConnectionStore()
    const dialogs = useDialogsStore()
    const update = useUpdateStore()

    const initial = makeStatus({ just_updated_from: '0.2.6' })
    const acked = makeStatus({ just_updated_from: null })
    const getUpdateStatus = vi.fn().mockResolvedValue(initial)
    const ackUpdated = vi.fn().mockResolvedValue(acked)
    vi.spyOn(connection, 'getApi').mockReturnValue({
      getUpdateStatus,
      ackUpdated,
    } as unknown as RefApi)

    await update.refreshStatus()
    expect(dialogs.current).toEqual({ kind: 'update', highlightCurrent: true, fromVersion: '0.2.6' })
    expect(ackUpdated).toHaveBeenCalledTimes(1)
    expect(update.status?.just_updated_from).toBeNull()

    // Duplicate frame with the same just_updated_from does not double-ack.
    update.handleUpdateStatus(initial)
    await nextTick()
    expect(ackUpdated).toHaveBeenCalledTimes(1)
  })

  it('loads full lightweight catalog in one request, caches by include_prerelease, and invalidates on check/disconnect/reset', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()
    connection.state = 'open'

    const stableCatalog: ReleaseListPage = {
      releases: [
        makeRelease({ tag: 'v0.2.7', name: '', body: '', is_current: true, has_matching_asset: false }),
        makeRelease({ tag: 'v0.2.6', name: '', body: '', is_current: false, has_matching_asset: false }),
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }
    const prereleaseCatalog: ReleaseListPage = {
      releases: [
        makeRelease({ tag: 'v0.2.8-rc.1', name: '', body: '', prerelease: true, has_matching_asset: false }),
        ...stableCatalog.releases,
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: true,
    }

    const listReleases = vi
      .fn()
      .mockResolvedValueOnce(stableCatalog)
      .mockResolvedValueOnce(prereleaseCatalog)
      .mockRejectedValueOnce(new Error('GitHub rate limit'))
      .mockResolvedValueOnce(prereleaseCatalog)
    const checkUpdate = vi.fn().mockResolvedValue({ status: makeStatus() })
    vi.spyOn(connection, 'getApi').mockReturnValue({ listReleases, checkUpdate } as unknown as RefApi)

    await update.loadReleases()
    expect(listReleases).toHaveBeenCalledTimes(1)
    expect(listReleases).toHaveBeenNthCalledWith(1, { include_prerelease: false, summary_only: true })
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.7', 'v0.2.6'])
    expect(update.releasesLoaded).toBe(true)
    expect(update.releasesIncludePrerelease).toBe(false)

    // Reusing cached catalog for the same include_prerelease value does not hit the API again.
    await update.loadReleases()
    expect(listReleases).toHaveBeenCalledTimes(1)

    // Toggling includePrerelease forces a fresh catalog request.
    await update.setIncludePrerelease(true)
    expect(listReleases).toHaveBeenCalledTimes(2)
    expect(listReleases).toHaveBeenNthCalledWith(2, { include_prerelease: true, summary_only: true })
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.8-rc.1', 'v0.2.7', 'v0.2.6'])
    expect(update.releasesIncludePrerelease).toBe(true)

    // checkForUpdates invalidates catalog cache; a failing reload keeps releasesError and allows retry.
    await update.checkForUpdates(true, true)
    expect(update.releasesLoaded).toBe(false)
    await update.loadReleases()
    expect(listReleases).toHaveBeenCalledTimes(3)
    expect(update.releasesError).toContain('GitHub rate limit')
    expect(update.releasesLoaded).toBe(false)

    await update.loadReleases({ force: true })
    expect(listReleases).toHaveBeenCalledTimes(4)
    expect(update.releasesError).toBeNull()
    expect(update.releasesLoaded).toBe(true)

    // Disconnecting clears the cached catalog.
    connection.state = 'closed'
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.releasesIncludePrerelease).toBeNull()
  })

  it('omits include_prerelease when useDefaultFilter is true and syncs server-resolved flag', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()

    const serverDefaultCatalog: ReleaseListPage = {
      releases: [makeRelease({ tag: 'v0.2.8-rc.1', prerelease: true, body: '' })],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: true,
    }
    const stableCatalog: ReleaseListPage = {
      releases: [],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }

    const listReleases = vi
      .fn()
      .mockResolvedValueOnce(serverDefaultCatalog)
      .mockResolvedValueOnce(stableCatalog)
    vi.spyOn(connection, 'getApi').mockReturnValue({ listReleases } as unknown as RefApi)

    connection.hello = { server_version: '0.2.7', protocol: 1, cwd: '/work' }
    update.initIncludePrereleaseForCurrentVersion()
    expect(update.includePrerelease).toBe(false)

    await update.loadReleases({ useDefaultFilter: true })
    expect(listReleases).toHaveBeenNthCalledWith(1, { summary_only: true })
    expect(update.includePrerelease).toBe(true)
    expect(update.releasesLoaded).toBe(true)
    expect(update.releasesIncludePrerelease).toBe(true)

    // Subsequent open with matching includePrerelease reuses cached catalog.
    await update.loadReleases({ useDefaultFilter: true })
    expect(listReleases).toHaveBeenCalledTimes(1)

    await update.setIncludePrerelease(false)
    expect(listReleases).toHaveBeenNthCalledWith(2, { include_prerelease: false, summary_only: true })
    expect(update.includePrerelease).toBe(false)
  })

  it('fetches release notes on demand without caching, guards against stale responses, and clears on reload/reset', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()
    connection.state = 'open'

    let resolveA!: (value: ReleaseSummary) => void
    let resolveB!: (value: ReleaseSummary) => void
    const detailA = makeRelease({ tag: 'v0.2.7', body: 'Notes A' })
    const detailB = makeRelease({ tag: 'v0.2.6', body: 'Notes B', is_current: true })

    const getReleaseNotes = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise<ReleaseSummary>((resolve) => {
            resolveA = resolve
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<ReleaseSummary>((resolve) => {
            resolveB = resolve
          }),
      )
      .mockRejectedValueOnce(new Error('Failed to fetch notes'))
      .mockResolvedValueOnce(detailB)
    const listReleases = vi.fn().mockResolvedValue({
      releases: [makeRelease({ tag: 'v0.2.7', body: '' })],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    } satisfies ReleaseListPage)
    vi.spyOn(connection, 'getApi').mockReturnValue({ getReleaseNotes, listReleases } as unknown as RefApi)

    // Rapid switch A -> B: B resolves first, late A must not overwrite B.
    const reqA = update.loadReleaseNotes('v0.2.7')
    expect(update.loadingReleaseDetail).toBe(true)
    expect(update.releaseDetailTag).toBe('v0.2.7')
    expect(update.selectedReleaseDetail).toBeNull()

    const reqB = update.loadReleaseNotes('v0.2.6')
    expect(update.releaseDetailTag).toBe('v0.2.6')
    expect(update.selectedReleaseDetail).toBeNull()

    resolveB(detailB)
    await reqB
    expect(update.selectedReleaseDetail).toEqual(detailB)
    expect(update.loadingReleaseDetail).toBe(false)
    expect(update.releaseDetailError).toBeNull()

    resolveA(detailA)
    await reqA
    expect(update.releaseDetailTag).toBe('v0.2.6')
    expect(update.selectedReleaseDetail).toEqual(detailB)

    // Re-fetching the same tag always hits the network (no multi-item cache), and errors can be retried.
    await update.loadReleaseNotes('v0.2.6')
    expect(getReleaseNotes).toHaveBeenCalledTimes(3)
    expect(update.releaseDetailError).toContain('Failed to fetch notes')
    expect(update.loadingReleaseDetail).toBe(false)

    await update.loadReleaseNotes('v0.2.6')
    expect(getReleaseNotes).toHaveBeenCalledTimes(4)
    expect(update.releaseDetailError).toBeNull()
    expect(update.selectedReleaseDetail).toEqual(detailB)

    // Reloading catalog clears detail state.
    await update.loadReleases({ force: true })
    expect(update.selectedReleaseDetail).toBeNull()
    expect(update.releaseDetailTag).toBeNull()
    expect(update.loadingReleaseDetail).toBe(false)
    expect(update.releaseDetailError).toBeNull()

    // Reset clears detail state as well.
    update.reset()
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.selectedReleaseDetail).toBeNull()
  })

  it('sets applyingOverlay and reloads after disconnect + reconnect', async () => {
    vi.useFakeTimers()
    const connection = useConnectionStore()
    const update = useUpdateStore()
    connection.state = 'open'

    const reloadSpy = vi.spyOn(window.location, 'reload').mockImplementation(() => {})
    update.handleUpdateApplying('0.2.6', '0.2.7')
    expect(update.applyingOverlay).toEqual({ fromVersion: '0.2.6', toVersion: '0.2.7' })
    expect(reloadSpy).not.toHaveBeenCalled()

    connection.state = 'connecting'
    await nextTick()
    expect(reloadSpy).not.toHaveBeenCalled()

    connection.state = 'open'
    await nextTick()
    expect(reloadSpy).toHaveBeenCalledTimes(1)
  })

  it('polls with clean timers on applyingOverlay and reloads once server responds after outage', async () => {
    vi.useFakeTimers()
    const connection = useConnectionStore()
    const update = useUpdateStore()
    connection.state = 'open'

    const reloadSpy = vi.spyOn(window.location, 'reload').mockImplementation(() => {})
    const fetchMock = vi
      .fn()
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce({ ok: true })
    vi.stubGlobal('fetch', fetchMock)

    update.handleUpdateApplying('0.2.6', '0.2.7')
    await vi.advanceTimersByTimeAsync(1500)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(reloadSpy).not.toHaveBeenCalled()

    await vi.advanceTimersByTimeAsync(1500)
    expect(fetchMock).toHaveBeenCalledTimes(2)
    expect(reloadSpy).toHaveBeenCalledTimes(1)

    // No further polling after reload is triggered.
    await vi.advanceTimersByTimeAsync(5000)
    expect(fetchMock).toHaveBeenCalledTimes(2)
  })
})

describe('isPrereleaseVersion and initIncludePrereleaseForCurrentVersion', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  it('classifies prerelease versions while excluding stable and -dev builds', () => {
    expect(isPrereleaseVersion('0.2.7-rc.7')).toBe(true)
    expect(isPrereleaseVersion('0.2.7-beta.1')).toBe(true)
    expect(isPrereleaseVersion('0.2.7-alpha')).toBe(true)
    expect(isPrereleaseVersion('0.2.7-rc.1+build.2')).toBe(true)
    expect(isPrereleaseVersion('0.2.7')).toBe(false)
    expect(isPrereleaseVersion('0.2.7-dev')).toBe(false)
    expect(isPrereleaseVersion('0.2.7-dev.1')).toBe(false)
    expect(isPrereleaseVersion('0.2.7-DEV.2')).toBe(false)
    expect(isPrereleaseVersion('0.2.7-dev+abc123')).toBe(false)
    expect(isPrereleaseVersion('')).toBe(false)
  })

  it('initializes includePrerelease from current version without triggering a fetch', () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()
    const listReleases = vi.fn()
    vi.spyOn(connection, 'getApi').mockReturnValue({ listReleases } as unknown as RefApi)

    connection.serverInfo = { version: '0.2.8-beta.2', cwd: '/work', mock: false }
    update.initIncludePrereleaseForCurrentVersion()
    expect(update.includePrerelease).toBe(true)
    expect(listReleases).not.toHaveBeenCalled()

    connection.hello = { server_version: '0.2.7-dev.1', protocol: 1, cwd: '/work' }
    update.initIncludePrereleaseForCurrentVersion()
    expect(update.includePrerelease).toBe(false)

    update.handleUpdateStatus(makeStatus({ current_version: '0.2.7-rc.7' }))
    update.initIncludePrereleaseForCurrentVersion()
    expect(update.includePrerelease).toBe(true)

    update.handleUpdateStatus(makeStatus({ current_version: '0.2.7' }))
    update.initIncludePrereleaseForCurrentVersion()
    expect(update.includePrerelease).toBe(false)
    expect(listReleases).not.toHaveBeenCalled()
  })

  it('sends includePrerelease override or prerelease-only default in checkForUpdates', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()
    const checkUpdate = vi.fn().mockResolvedValue({ status: makeStatus() })
    vi.spyOn(connection, 'getApi').mockReturnValue({ checkUpdate } as unknown as RefApi)

    // Stable build omits includePrerelease so the server honors ref.json update.prerelease.
    connection.hello = { server_version: '0.2.7', protocol: 1, cwd: '/work' }
    update.includePrerelease = true
    await update.checkForUpdates(true)
    expect(checkUpdate).toHaveBeenLastCalledWith({ force: true })

    // Prerelease build sends includePrerelease: true even before UpdateDialog initializes the toggle.
    update.reset()
    connection.hello = { server_version: '0.2.7-rc.7', protocol: 1, cwd: '/work' }
    await update.checkForUpdates(true)
    expect(checkUpdate).toHaveBeenLastCalledWith({ force: true, includePrerelease: true })

    // Explicit override (used by UpdateDialog Check button) always forwards the toggle value.
    update.handleUpdateStatus(makeStatus({ current_version: '0.2.7-rc.7' }))
    await update.checkForUpdates(true, false)
    expect(checkUpdate).toHaveBeenLastCalledWith({ force: true, includePrerelease: false })

    await update.checkForUpdates(true, true)
    expect(checkUpdate).toHaveBeenLastCalledWith({ force: true, includePrerelease: true })
  })

  it('consumes catalog from checkForUpdates without extra listReleases and falls back only on non-error legacy server when dialog is open', async () => {
    const connection = useConnectionStore()
    const dialogs = useDialogsStore()
    const update = useUpdateStore()
    connection.state = 'open'

    const catalog: ReleaseListPage = {
      releases: [
        makeRelease({ tag: 'v0.2.8-rc.1', prerelease: true, body: '' }),
        makeRelease({ tag: 'v0.2.7', is_current: true, body: '' }),
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: true,
    }
    const checkUpdate = vi
      .fn()
      .mockResolvedValueOnce({ status: makeStatus({ has_update: true, latest_tag: 'v0.2.8-rc.1' }), catalog })
      .mockResolvedValueOnce({ status: makeStatus({ phase: 'error', error: 'GitHub rate limit' }) })
      .mockResolvedValueOnce({ status: makeStatus() })
    const listReleases = vi.fn().mockResolvedValue({
      releases: [makeRelease({ tag: 'v0.2.7', is_current: true, body: '' })],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    } satisfies ReleaseListPage)
    vi.spyOn(connection, 'getApi').mockReturnValue({ checkUpdate, listReleases } as unknown as RefApi)

    // 1) Settings checkUpdate with catalog populates cache and prevents subsequent loadReleases call.
    await update.checkForUpdates(true)
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.8-rc.1', 'v0.2.7'])
    expect(update.releasesLoaded).toBe(true)
    expect(update.releasesIncludePrerelease).toBe(true)
    expect(update.includePrerelease).toBe(true)
    expect(listReleases).not.toHaveBeenCalled()

    await update.loadReleases()
    expect(listReleases).not.toHaveBeenCalled()

    // 2) Error status without catalog does not invalidate cached catalog or trigger fallback listReleases.
    dialogs.open({ kind: 'update' })
    await update.checkForUpdates(true, true)
    expect(listReleases).not.toHaveBeenCalled()
    expect(update.releasesLoaded).toBe(true)
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.8-rc.1', 'v0.2.7'])
    await update.loadReleases()
    expect(listReleases).not.toHaveBeenCalled()

    // 3) Legacy server response (no catalog, no error) while UpdateDialog is open falls back to listReleases.
    await update.checkForUpdates(true, false)
    expect(listReleases).toHaveBeenCalledTimes(1)
    expect(update.releasesLoaded).toBe(true)
    expect(update.releasesIncludePrerelease).toBe(false)
  })

  it('validates and normalizes catalog in checkForUpdates without throwing on malformed payloads', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()
    connection.state = 'open'

    const checkUpdate = vi
      .fn()
      .mockResolvedValueOnce({
        status: makeStatus({ latest_version: '0.2.8' }),
        catalog: { releases: [makeRelease({ tag: 'v0.2.8', body: '' })] },
      })
      .mockResolvedValueOnce({
        status: makeStatus({ latest_version: '0.2.9' }),
        catalog: null,
      })
      .mockResolvedValueOnce({
        status: makeStatus({ latest_version: '0.2.10' }),
        catalog: {},
      })
      .mockResolvedValueOnce({
        status: makeStatus({ latest_version: '0.2.11' }),
        catalog: 'invalid',
      })
    vi.spyOn(connection, 'getApi').mockReturnValue({ checkUpdate } as unknown as RefApi)

    await update.checkForUpdates(true)
    expect(update.status?.latest_version).toBe('0.2.8')
    expect(update.releasesLoaded).toBe(true)
    expect(update.releasesIncludePrerelease).toBe(false)
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.8'])

    await update.checkForUpdates(true)
    expect(update.status?.latest_version).toBe('0.2.9')
    expect(update.releasesLoaded).toBe(false)

    await update.checkForUpdates(true)
    expect(update.status?.latest_version).toBe('0.2.10')
    expect(update.releasesLoaded).toBe(false)

    await update.checkForUpdates(true)
    expect(update.status?.latest_version).toBe('0.2.11')
    expect(update.releasesLoaded).toBe(false)
  })

  it('discards stale catalog from checkForUpdates when filter changes or cache clears mid-flight while applying status', async () => {
    const connection = useConnectionStore()
    const dialogs = useDialogsStore()
    const update = useUpdateStore()
    connection.state = 'open'
    dialogs.open({ kind: 'update' })

    const stableCatalog: ReleaseListPage = {
      releases: [makeRelease({ tag: 'v0.2.7', is_current: true, body: '' })],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }
    const prereleaseCatalog: ReleaseListPage = {
      releases: [
        makeRelease({ tag: 'v0.2.8-rc.1', prerelease: true, body: '' }),
        makeRelease({ tag: 'v0.2.7', is_current: true, body: '' }),
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: true,
    }

    let resolveFirst!: (value: { status: UpdateStatusInfo; catalog?: ReleaseListPage }) => void
    let resolveSecond!: (value: { status: UpdateStatusInfo; catalog?: ReleaseListPage }) => void
    const checkUpdate = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveFirst = resolve
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveSecond = resolve
          }),
      )
    const listReleases = vi.fn().mockResolvedValue(prereleaseCatalog)
    vi.spyOn(connection, 'getApi').mockReturnValue({ checkUpdate, listReleases } as unknown as RefApi)

    // 1) Switching prerelease toggle while checkForUpdates is in flight discards late catalog.
    const firstCheck = update.checkForUpdates(true, false)
    await update.setIncludePrerelease(true)
    expect(update.releasesIncludePrerelease).toBe(true)
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.8-rc.1', 'v0.2.7'])

    resolveFirst({
      status: makeStatus({ has_update: true, latest_version: '0.2.8' }),
      catalog: stableCatalog,
    })
    await firstCheck
    expect(update.releasesIncludePrerelease).toBe(true)
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.8-rc.1', 'v0.2.7'])
    expect(update.status?.has_update).toBe(true)
    expect(update.status?.latest_version).toBe('0.2.8')
    expect(listReleases).toHaveBeenCalledTimes(1)

    // 2) Disconnecting / clearing cache while checkForUpdates is in flight prevents stale repopulation.
    const secondCheck = update.checkForUpdates(true, true)
    connection.state = 'closed'
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)

    resolveSecond({
      status: makeStatus({ has_update: true, latest_version: '0.2.9' }),
      catalog: prereleaseCatalog,
    })
    await secondCheck
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.releasesIncludePrerelease).toBeNull()
    expect(update.status?.latest_version).toBe('0.2.9')
    expect(listReleases).toHaveBeenCalledTimes(1)
  })
})
