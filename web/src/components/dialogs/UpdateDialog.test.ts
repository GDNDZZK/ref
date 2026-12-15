import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../../i18n/index.ts'
import type { RefApi } from '../../net/api.ts'
import type { ReleaseListPage, ReleaseSummary, UpdateStatusInfo } from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { isPrereleaseVersion, useUpdateStore } from '../../stores/update.ts'
import RichContent from '../RichContent.vue'
import UpdateDialog from './UpdateDialog.vue'

function makeStatus(overrides: Partial<UpdateStatusInfo> = {}): UpdateStatusInfo {
  return {
    current_version: '0.2.6',
    is_release_build: true,
    release_target: 'x86_64-unknown-linux-gnu',
    latest_version: '0.2.7',
    latest_tag: 'v0.2.7',
    latest_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
    latest_prerelease: false,
    has_update: true,
    can_apply_update: true,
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

describe('UpdateDialog', () => {
  let pinia = createPinia()

  beforeEach(() => {
    pinia = createPinia()
    setActivePinia(pinia)
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  })

  afterEach(() => {
    document.body.innerHTML = ''
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  async function mountDialog(
    options: {
      status?: UpdateStatusInfo
      catalog?: ReleaseListPage
      prereleaseCatalog?: ReleaseListPage
      detailsByTag?: Record<string, ReleaseSummary>
      highlightCurrent?: boolean
      fromVersion?: string
      defaultIncludePrerelease?: boolean
      locale?: 'en' | 'zh-CN'
      serverVersion?: string
    } = {},
  ) {
    const connection = useConnectionStore()
    useDialogsStore().open({ kind: 'update' })
    if (options.serverVersion !== undefined) {
      connection.hello = { server_version: options.serverVersion, protocol: 1, cwd: '/work' }
    }
    const status = options.status ?? makeStatus()

    const fullDetails: Record<string, ReleaseSummary> = {
      'v0.2.7': makeRelease({
        tag: 'v0.2.7',
        name: 'Release v0.2.7',
        body: '### Highlights\n- Built-in updater.',
        published_at: '2026-03-01T12:00:00Z',
        is_current: false,
        has_matching_asset: true,
      }),
      'v0.2.6': makeRelease({
        tag: 'v0.2.6',
        name: 'Release v0.2.6',
        body: '### Highlights\n- Initial release notes.',
        published_at: '2026-02-15T08:30:00Z',
        html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.6',
        is_current: true,
        has_matching_asset: true,
      }),
      'v0.2.5': makeRelease({
        tag: 'v0.2.5',
        name: 'Release v0.2.5',
        body: 'Older notes for v0.2.5.',
        published_at: '2026-01-20T09:00:00Z',
        html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.5',
        is_current: false,
        has_matching_asset: true,
      }),
      'v0.2.8-rc.1': makeRelease({
        tag: 'v0.2.8-rc.1',
        name: 'v0.2.8-rc.1',
        body: 'Pre-release notes.',
        published_at: '2026-03-05T10:00:00Z',
        html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.8-rc.1',
        prerelease: true,
        is_current: false,
        has_matching_asset: true,
      }),
      ...options.detailsByTag,
    }

    const stableCatalog: ReleaseListPage = options.catalog ?? {
      releases: [
        makeRelease({
          tag: 'v0.2.7',
          name: '',
          body: '',
          published_at: '2026-03-01T12:00:00Z',
          is_current: false,
          has_matching_asset: false,
        }),
        makeRelease({
          tag: 'v0.2.6',
          name: '',
          body: '',
          published_at: '2026-02-15T08:30:00Z',
          html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.6',
          is_current: true,
          has_matching_asset: false,
        }),
        makeRelease({
          tag: 'v0.2.5',
          name: '',
          body: '',
          published_at: '2026-01-20T09:00:00Z',
          html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.5',
          is_current: false,
          has_matching_asset: false,
        }),
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }
    const prereleaseCatalog: ReleaseListPage = options.prereleaseCatalog ?? {
      releases: [
        makeRelease({
          tag: 'v0.2.8-rc.1',
          name: '',
          body: '',
          published_at: '2026-03-05T10:00:00Z',
          html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.8-rc.1',
          prerelease: true,
          is_current: false,
          has_matching_asset: false,
        }),
        stableCatalog.releases[0]!,
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: true,
    }

    const getUpdateStatus = vi.fn().mockResolvedValue(status)
    const checkUpdate = vi.fn().mockResolvedValue({ status })
    const applyUpdate = vi.fn().mockResolvedValue({ ...status, phase: 'downloading' as const })
    const ackUpdated = vi.fn().mockResolvedValue({ ...status, just_updated_from: null })
    const defaultPrerelease =
      options.defaultIncludePrerelease ?? isPrereleaseVersion(options.serverVersion ?? status.current_version)
    const listReleases = vi
      .fn()
      .mockImplementation(async (req: { include_prerelease?: boolean; summary_only?: boolean } = {}) => {
        const wantsPrerelease = req.include_prerelease ?? defaultPrerelease
        if (wantsPrerelease) return prereleaseCatalog
        return stableCatalog
      })
    const getReleaseNotes = vi.fn().mockImplementation(async (tag: string) => {
      const match = fullDetails[tag] ?? stableCatalog.releases.find((r) => r.tag === tag)
      if (!match) throw new Error(`Unknown release ${tag}`)
      return match
    })

    vi.spyOn(connection, 'getApi').mockReturnValue({
      getUpdateStatus,
      checkUpdate,
      listReleases,
      getReleaseNotes,
      applyUpdate,
      ackUpdated,
    } as unknown as RefApi)

    const wrapper = mount(UpdateDialog, {
      props: {
        highlightCurrent: options.highlightCurrent ?? false,
        ...(options.fromVersion !== undefined ? { fromVersion: options.fromVersion } : {}),
      },
      attachTo: document.body,
      global: { plugins: [pinia, createAppI18n([options.locale ?? 'en'])] },
    })
    await flushPromises()
    return { wrapper, getUpdateStatus, checkUpdate, listReleases, getReleaseNotes, applyUpdate, ackUpdated }
  }

  it('renders full catalog without load-more, fetches release notes on selection, and re-fetches on prerelease toggle', async () => {
    const { wrapper, listReleases, getReleaseNotes } = await mountDialog()

    expect(listReleases).toHaveBeenCalledTimes(1)
    expect(listReleases).toHaveBeenCalledWith({ summary_only: true })
    expect(wrapper.find('.load-more-btn').exists()).toBe(false)

    const items = wrapper.findAll('.release-item')
    expect(items).toHaveLength(3)
    expect(items[0]!.text()).toContain('v0.2.7')
    expect(items[0]!.text()).toContain('Latest')
    expect(items[0]!.text()).toContain('Stable')
    expect(items[1]!.text()).toContain('v0.2.6')
    expect(items[1]!.text()).toContain('Current')
    expect(items[1]!.text()).toContain('Stable')
    expect(items[2]!.text()).toContain('v0.2.5')
    expect(wrapper.get('.notes-meta').text()).toContain('Stable')

    // Current release is selected by default and fetches its release notes on demand.
    expect(getReleaseNotes).toHaveBeenCalledTimes(1)
    expect(getReleaseNotes).toHaveBeenCalledWith('v0.2.6')
    const richBefore = wrapper.getComponent(RichContent)
    expect(richBefore.props('text')).toContain('Initial release notes.')
    expect(richBefore.props('keyPrefix')).toBe('release:v0.2.6')
    expect(wrapper.get('.notes-title').text()).toBe('Release v0.2.6')

    // Switching to v0.2.7 fetches v0.2.7 release notes and updates RichContent & GitHub link.
    await items[0]!.trigger('click')
    await flushPromises()
    expect(getReleaseNotes).toHaveBeenCalledTimes(2)
    expect(getReleaseNotes).toHaveBeenLastCalledWith('v0.2.7')
    const richAfter = wrapper.getComponent(RichContent)
    expect(richAfter.props('text')).toContain('Built-in updater.')
    expect(richAfter.props('keyPrefix')).toBe('release:v0.2.7')
    expect(wrapper.get('.notes-title').text()).toBe('Release v0.2.7')
    expect(wrapper.get('.github-btn').attributes('href')).toBe(
      'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
    )

    // Toggling Show prereleases forces a fresh catalog fetch and selects newest overall.
    const prereleaseSwitch = wrapper.get('button[role="switch"][aria-label="Show prereleases"]')
    await prereleaseSwitch.trigger('click')
    await flushPromises()
    expect(listReleases).toHaveBeenLastCalledWith({ include_prerelease: true, summary_only: true })
    expect(getReleaseNotes).toHaveBeenLastCalledWith('v0.2.8-rc.1')
    const prereleaseItems = wrapper.findAll('.release-item')
    expect(prereleaseItems).toHaveLength(2)
    expect(prereleaseItems[0]!.text()).toContain('v0.2.8-rc.1')
    expect(prereleaseItems[0]!.text()).toContain('Latest')
    expect(prereleaseItems[0]!.text()).toContain('Pre-release')
    expect(prereleaseItems[1]!.text()).not.toContain('Latest')
    expect(prereleaseItems[1]!.text()).toContain('Stable')
    expect(wrapper.get('.notes-meta').text()).toContain('Pre-release')
    expect(wrapper.getComponent(RichContent).props('text')).toContain('Pre-release notes.')

    wrapper.unmount()
  })

  it('reuses cached catalog across dialog reopens while fetching single-version release notes fresh', async () => {
    const first = await mountDialog()
    expect(first.listReleases).toHaveBeenCalledTimes(1)
    expect(first.getReleaseNotes).toHaveBeenCalledTimes(1)
    expect(first.getReleaseNotes).toHaveBeenCalledWith('v0.2.6')
    first.wrapper.unmount()

    const second = await mountDialog()
    expect(second.listReleases).not.toHaveBeenCalled()
    expect(second.getReleaseNotes).toHaveBeenCalledTimes(1)
    expect(second.getReleaseNotes).toHaveBeenCalledWith('v0.2.6')
    expect(second.wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.6')
    second.wrapper.unmount()
  })

  it('renders header immediately from catalog while loading notes, and guards rapid A -> B switching', async () => {
    const { wrapper, getReleaseNotes } = await mountDialog()

    let resolveA!: (value: ReleaseSummary) => void
    let resolveB!: (value: ReleaseSummary) => void
    getReleaseNotes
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

    const items = wrapper.findAll('.release-item')
    await items[0]!.trigger('click') // v0.2.7 (latest_tag)
    await nextTick()
    expect(wrapper.get('.notes-title').text()).toBe('v0.2.7')
    expect(wrapper.get('.notes-state').text()).toBe('Loading release notes…')

    await items[2]!.trigger('click') // v0.2.5
    await nextTick()
    expect(wrapper.get('.notes-title').text()).toBe('v0.2.5')

    resolveB(makeRelease({ tag: 'v0.2.5', name: 'Release v0.2.5', body: 'Fresh notes for v0.2.5.' }))
    await flushPromises()
    expect(wrapper.getComponent(RichContent).props('text')).toBe('Fresh notes for v0.2.5.')
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.5')

    // Late resolution of A must not overwrite B.
    resolveA(makeRelease({ tag: 'v0.2.7', name: 'Release v0.2.7', body: 'Stale notes A' }))
    await flushPromises()
    expect(wrapper.get('.notes-title').text()).toBe('Release v0.2.5')
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.5')
    wrapper.unmount()
  })

  it('shows error and retry button when release notes fail to load, and handles empty body', async () => {
    const { wrapper, getReleaseNotes } = await mountDialog()

    getReleaseNotes
      .mockRejectedValueOnce(new Error('Network timeout'))
      .mockResolvedValueOnce(makeRelease({ tag: 'v0.2.7', name: 'Release v0.2.7', body: '   ' }))

    await wrapper.findAll('.release-item')[0]!.trigger('click')
    await flushPromises()
    expect(wrapper.get('.notes-error').text()).toContain('Network timeout')
    expect(wrapper.findComponent(RichContent).exists()).toBe(false)

    await wrapper.get('.notes-error button').trigger('click')
    await flushPromises()
    expect(getReleaseNotes).toHaveBeenLastCalledWith('v0.2.7')
    expect(wrapper.get('.notes-empty').text()).toBe('No release notes provided for this version.')
    wrapper.unmount()
  })

  it('hides Update now when can_apply_update is false while keeping Check for updates and View on GitHub', async () => {
    const { wrapper, checkUpdate } = await mountDialog({
      status: makeStatus({
        is_release_build: false,
        has_update: false,
        can_apply_update: false,
        cannot_apply_reason: 'Self-update is only supported for official release builds.',
      }),
    })

    expect(wrapper.find('.apply-btn').exists()).toBe(false)
    expect(wrapper.find('.check-btn').exists()).toBe(true)
    expect(wrapper.get('.github-btn').attributes('target')).toBe('_blank')
    expect(wrapper.get('.github-btn').attributes('rel')).toBe('noopener noreferrer')
    expect(wrapper.text()).toContain('Development build')
    expect(wrapper.text()).toContain('Self-update is only supported for official release builds.')

    await wrapper.get('.check-btn').trigger('click')
    await flushPromises()
    expect(checkUpdate).toHaveBeenCalledWith({ force: true, includePrerelease: false })

    wrapper.unmount()
  })

  it('hides Update now when has_update is false even if can_apply_update is true', async () => {
    const { wrapper } = await mountDialog({
      status: makeStatus({
        has_update: false,
        can_apply_update: true,
      }),
    })
    expect(wrapper.find('.apply-btn').exists()).toBe(false)
    wrapper.unmount()
  })

  it('shows Update now and invokes applyUpdate when can_apply_update and has_matching_asset are true', async () => {
    const { wrapper, applyUpdate } = await mountDialog({
      status: makeStatus({
        has_update: true,
        can_apply_update: true,
        latest_tag: 'v0.2.7',
      }),
    })

    await wrapper.findAll('.release-item')[0]!.trigger('click')
    await flushPromises()
    const applyBtn = wrapper.get('.apply-btn')
    expect(applyBtn.text()).toBe('Update now')
    expect(applyBtn.attributes('disabled')).toBeUndefined()
    await applyBtn.trigger('click')
    await flushPromises()
    expect(applyUpdate).toHaveBeenCalledWith({ tag: 'v0.2.7', includePrerelease: false })

    wrapper.unmount()
  })

  it('selects the current release when highlightCurrent is true and renders progress and error states', async () => {
    const { wrapper } = await mountDialog({ highlightCurrent: true })
    const update = useUpdateStore()

    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.6')

    update.handleUpdateStatus(
      makeStatus({
        phase: 'downloading',
        downloaded_bytes: 512 * 1024,
        total_bytes: 1024 * 1024,
      }),
    )
    await nextTick()
    expect(wrapper.get('.progress-bar-wrap').text()).toContain('50%')
    expect(wrapper.get('.progress-fill').attributes('style')).toContain('width: 50%')

    update.handleUpdateStatus(
      makeStatus({
        phase: 'error',
        error: 'Checksum mismatch',
      }),
    )
    await nextTick()
    expect(wrapper.get('.alert.error').text()).toContain('Checksum mismatch')

    wrapper.unmount()
  })

  it('defaults Show prereleases ON for prerelease builds with a single server-resolved catalog fetch', async () => {
    const { wrapper, listReleases, getReleaseNotes } = await mountDialog({
      serverVersion: '0.2.7-rc.7',
      status: makeStatus({ current_version: '0.2.7-rc.7', has_update: true, latest_tag: 'v0.2.7-rc.8' }),
      prereleaseCatalog: {
        releases: [
          makeRelease({ tag: 'v0.2.7-rc.8', name: '', body: '', prerelease: true, is_current: false }),
          makeRelease({ tag: 'v0.2.7-rc.7', name: '', body: '', prerelease: true, is_current: true }),
          makeRelease({ tag: 'v0.2.6', name: '', body: '', prerelease: false, is_current: false }),
        ],
        page: 1,
        next_page: null,
        has_more: false,
        include_prerelease: true,
      },
      detailsByTag: {
        'v0.2.7-rc.7': makeRelease({
          tag: 'v0.2.7-rc.7',
          name: 'v0.2.7-rc.7',
          prerelease: true,
          is_current: true,
        }),
      },
    })

    expect(listReleases).toHaveBeenCalledTimes(1)
    expect(listReleases).toHaveBeenCalledWith({ summary_only: true })
    expect(getReleaseNotes).toHaveBeenCalledWith('v0.2.7-rc.7')
    const prereleaseSwitch = wrapper.get('button[role="switch"][aria-label="Show prereleases"]')
    expect(prereleaseSwitch.attributes('aria-checked')).toBe('true')
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.7-rc.7')
    const items = wrapper.findAll('.release-item')
    expect(items[0]!.text()).toContain('Latest')
    expect(items[1]!.text()).toContain('Current')
    expect(items[2]!.text()).toContain('Stable')
    wrapper.unmount()
  })

  it('honors server-resolved include_prerelease=true on stable builds and renders post-update pill', async () => {
    const { wrapper, listReleases } = await mountDialog({
      serverVersion: '0.2.7',
      status: makeStatus({ current_version: '0.2.7', has_update: false }),
      defaultIncludePrerelease: true,
      fromVersion: '0.2.6',
    })

    expect(listReleases).toHaveBeenCalledWith({ summary_only: true })
    const prereleaseSwitch = wrapper.get('button[role="switch"][aria-label="Show prereleases"]')
    expect(prereleaseSwitch.attributes('aria-checked')).toBe('true')
    expect(wrapper.get('.updated-pill').text()).toBe('Updated from 0.2.6 to 0.2.7')
    wrapper.unmount()
  })

  it('formats catalog dates with relativeTimeText and detail header timestamps in English locale with 24h time', async () => {
    const fixedNow = new Date(2026, 5, 15, 20, 30, 30).getTime()
    const fifteenMinAgo = new Date(2026, 5, 15, 20, 15, 30).toISOString()
    vi.spyOn(Date, 'now').mockReturnValue(fixedNow)

    const { wrapper } = await mountDialog({
      locale: 'en',
      catalog: {
        releases: [
          makeRelease({ tag: 'v0.2.7', published_at: fifteenMinAgo, is_current: true, body: '' }),
          makeRelease({ tag: 'v0.2.6', published_at: '2026-03-01', is_current: false, body: '' }),
        ],
        page: 1,
        next_page: null,
        has_more: false,
        include_prerelease: false,
      },
      detailsByTag: {
        'v0.2.7': makeRelease({ tag: 'v0.2.7', published_at: fifteenMinAgo, is_current: true }),
        'v0.2.6': makeRelease({ tag: 'v0.2.6', published_at: '2026-03-01', is_current: false }),
      },
    })

    const dates = wrapper.findAll('.release-date')
    expect(dates[0]!.text()).toBe('15m ago')
    expect(dates[0]!.attributes('title')).toBe('Jun 15, 2026 20:15:30')
    expect(wrapper.get('.meta-date').text()).toBe('Jun 15, 2026 20:15:30')

    await wrapper.findAll('.release-item')[1]!.trigger('click')
    await flushPromises()
    expect(wrapper.get('.meta-date').text()).toBe('Mar 1, 2026')
    wrapper.unmount()
  })

  it('formats detail header timestamps in zh-CN locale with 24h time and date-only fallback', async () => {
    const fixedNow = new Date(2026, 11, 12, 20, 30, 30).getTime()
    const fifteenMinAgo = new Date(2026, 11, 12, 20, 15, 30).toISOString()
    vi.spyOn(Date, 'now').mockReturnValue(fixedNow)

    const { wrapper } = await mountDialog({
      locale: 'zh-CN',
      catalog: {
        releases: [
          makeRelease({ tag: 'v0.2.7', published_at: fifteenMinAgo, is_current: true, body: '' }),
          makeRelease({ tag: 'v0.2.6', published_at: '2026-12-12', is_current: false, body: '' }),
        ],
        page: 1,
        next_page: null,
        has_more: false,
        include_prerelease: false,
      },
      detailsByTag: {
        'v0.2.7': makeRelease({ tag: 'v0.2.7', published_at: fifteenMinAgo, is_current: true }),
        'v0.2.6': makeRelease({ tag: 'v0.2.6', published_at: '2026-12-12', is_current: false }),
      },
    })

    const dates = wrapper.findAll('.release-date')
    expect(dates[0]!.text()).toBe('15 分钟前')
    expect(dates[0]!.attributes('title')).toBe('2026年12月12日 20:15:30')
    expect(wrapper.get('.meta-date').text()).toBe('2026年12月12日 20:15:30')

    await wrapper.findAll('.release-item')[1]!.trigger('click')
    await flushPromises()
    expect(wrapper.get('.meta-date').text()).toBe('2026年12月12日')
    wrapper.unmount()
  })

  it('preserves selection when check-triggered catalog reload fails and supports retry', async () => {
    const { wrapper, listReleases, getReleaseNotes, checkUpdate } = await mountDialog()

    // User selects v0.2.7 instead of default current release v0.2.6.
    await wrapper.findAll('.release-item')[0]!.trigger('click')
    await flushPromises()
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.7')

    // Check for updates triggers a forced catalog reload that fails while keeping existing items.
    listReleases.mockRejectedValueOnce(new Error('GitHub rate limit'))
    await wrapper.get('.check-btn').trigger('click')
    await flushPromises()
    expect(checkUpdate).toHaveBeenCalledWith({ force: true, includePrerelease: false })
    expect(listReleases).toHaveBeenLastCalledWith({ include_prerelease: false, summary_only: true })
    expect(wrapper.get('.catalog-inline-error').text()).toContain('GitHub rate limit')
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.7')

    // Retrying catalog reload fetches fresh catalog and re-selects default current release v0.2.6.
    await wrapper.get('.catalog-inline-error button').trigger('click')
    await flushPromises()
    expect(wrapper.find('.catalog-inline-error').exists()).toBe(false)
    expect(getReleaseNotes).toHaveBeenLastCalledWith('v0.2.6')
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.6')
    wrapper.unmount()
  })

  it('consumes catalog from checkUpdate without calling listReleases, and avoids listReleases when opened after Settings check', async () => {
    const connection = useConnectionStore()
    const update = useUpdateStore()
    const initialCatalog: ReleaseListPage = {
      releases: [
        makeRelease({ tag: 'v0.2.8', name: '', body: '', is_current: false }),
        makeRelease({ tag: 'v0.2.7', name: '', body: '', is_current: true }),
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }
    const refreshedCatalog: ReleaseListPage = {
      releases: [
        makeRelease({ tag: 'v0.2.9', name: '', body: '', is_current: false }),
        ...initialCatalog.releases,
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }
    const checkUpdate = vi
      .fn()
      .mockResolvedValueOnce({
        status: makeStatus({ current_version: '0.2.7', latest_tag: 'v0.2.8' }),
        catalog: initialCatalog,
      })
      .mockResolvedValueOnce({
        status: makeStatus({ current_version: '0.2.7', latest_tag: 'v0.2.9' }),
        catalog: refreshedCatalog,
      })
      .mockResolvedValueOnce({
        status: makeStatus({ current_version: '0.2.7', phase: 'error', error: 'Rate limit' }),
      })
    const listReleases = vi.fn()
    const getReleaseNotes = vi
      .fn()
      .mockResolvedValue(makeRelease({ tag: 'v0.2.7', is_current: true, body: 'Notes v0.2.7' }))
    vi.spyOn(connection, 'getApi').mockReturnValue({
      getUpdateStatus: vi.fn().mockResolvedValue(makeStatus({ current_version: '0.2.7' })),
      checkUpdate,
      listReleases,
      getReleaseNotes,
    } as unknown as RefApi)

    // Settings check returns catalog; opening UpdateDialog afterward uses cached catalog with 0 listReleases calls.
    await update.checkForUpdates(true)
    expect(listReleases).not.toHaveBeenCalled()

    useDialogsStore().open({ kind: 'update' })
    const wrapper = mount(UpdateDialog, {
      attachTo: document.body,
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    await flushPromises()
    expect(listReleases).not.toHaveBeenCalled()
    expect(getReleaseNotes).toHaveBeenCalledWith('v0.2.7')
    expect(wrapper.findAll('.release-item')).toHaveLength(2)

    // Clicking Check inside UpdateDialog consumes refreshed catalog without calling listReleases.
    await wrapper.get('.check-btn').trigger('click')
    await flushPromises()
    expect(checkUpdate).toHaveBeenCalledTimes(2)
    expect(listReleases).not.toHaveBeenCalled()
    expect(wrapper.findAll('.release-item')).toHaveLength(3)
    expect(getReleaseNotes).toHaveBeenCalledTimes(2)

    // Clicking Check inside UpdateDialog when backend returns error omits catalog and does not fall back to listReleases.
    await wrapper.get('.check-btn').trigger('click')
    await flushPromises()
    expect(checkUpdate).toHaveBeenCalledTimes(3)
    expect(listReleases).not.toHaveBeenCalled()
    expect(wrapper.get('.alert.error').text()).toContain('Rate limit')
    wrapper.unmount()
  })
})
