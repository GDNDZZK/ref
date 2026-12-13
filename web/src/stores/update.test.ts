import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import type { RefApi } from '../net/api.ts'
import type { ReleaseListPage, UpdateStatusInfo } from '../proto/generated'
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

  it('deduplicates releases across pages and records errors cleanly', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()

    const page1: ReleaseListPage = {
      releases: [
        {
          tag: 'v0.2.7',
          name: 'v0.2.7',
          body: 'Notes 7',
          published_at: '2026-03-01T00:00:00Z',
          html_url: 'https://example.com/v0.2.7',
          prerelease: false,
          is_current: true,
          has_matching_asset: true,
        },
      ],
      page: 1,
      next_page: 2,
      has_more: true,
      include_prerelease: false,
    }
    const page2: ReleaseListPage = {
      releases: [
        ...page1.releases,
        {
          tag: 'v0.2.6',
          name: 'v0.2.6',
          body: 'Notes 6',
          published_at: '2026-02-01T00:00:00Z',
          html_url: 'https://example.com/v0.2.6',
          prerelease: false,
          is_current: false,
          has_matching_asset: true,
        },
      ],
      page: 2,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }

    const listReleases = vi
      .fn()
      .mockResolvedValueOnce(page1)
      .mockResolvedValueOnce(page2)
      .mockRejectedValueOnce(new Error('GitHub rate limit'))
    vi.spyOn(connection, 'getApi').mockReturnValue({ listReleases } as unknown as RefApi)

    await update.loadReleases(true)
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.7'])
    expect(update.hasMore).toBe(true)

    await update.loadMoreReleases()
    expect(update.releases.map((r) => r.tag)).toEqual(['v0.2.7', 'v0.2.6'])
    expect(update.hasMore).toBe(false)

    await update.loadReleases(true)
    expect(update.releasesError).toContain('GitHub rate limit')
  })

  it('omits includePrerelease when useDefaultFilter is true and syncs server-resolved flag', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()

    const serverDefaultPage: ReleaseListPage = {
      releases: [
        {
          tag: 'v0.2.8-rc.1',
          name: 'v0.2.8-rc.1',
          body: 'RC notes',
          published_at: '2026-03-05T00:00:00Z',
          html_url: 'https://example.com/v0.2.8-rc.1',
          prerelease: true,
          is_current: false,
          has_matching_asset: true,
        },
      ],
      page: 1,
      next_page: 2,
      has_more: true,
      include_prerelease: true,
    }
    const page2: ReleaseListPage = {
      releases: [],
      page: 2,
      next_page: null,
      has_more: false,
      include_prerelease: true,
    }
    const stablePage: ReleaseListPage = {
      releases: [],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }

    const listReleases = vi
      .fn()
      .mockResolvedValueOnce(serverDefaultPage)
      .mockResolvedValueOnce(page2)
      .mockResolvedValueOnce(stablePage)
    vi.spyOn(connection, 'getApi').mockReturnValue({ listReleases } as unknown as RefApi)

    connection.hello = { server_version: '0.2.7', protocol: 1, cwd: '/work' }
    update.initIncludePrereleaseForCurrentVersion()
    expect(update.includePrerelease).toBe(false)

    await update.loadReleases(true, true)
    expect(listReleases).toHaveBeenNthCalledWith(1, { page: 1, perPage: 10 })
    expect(update.includePrerelease).toBe(true)

    await update.loadMoreReleases()
    expect(listReleases).toHaveBeenNthCalledWith(2, { page: 2, perPage: 10, includePrerelease: true })

    await update.setIncludePrerelease(false)
    expect(listReleases).toHaveBeenNthCalledWith(3, { page: 1, perPage: 10, includePrerelease: false })
    expect(update.includePrerelease).toBe(false)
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
    const checkUpdate = vi.fn().mockResolvedValue(makeStatus())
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
})
