import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../../i18n/index.ts'
import type { RefApi } from '../../net/api.ts'
import type { ReleaseListPage, ReleaseSummary, UpdateStatusInfo } from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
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
      pages?: ReleaseListPage[]
      prereleasePage?: ReleaseListPage
      highlightCurrent?: boolean
      fromVersion?: string
      defaultIncludePrerelease?: boolean
      locale?: 'en' | 'zh-CN'
      serverVersion?: string
    } = {},
  ) {
    const connection = useConnectionStore()
    if (options.serverVersion !== undefined) {
      connection.hello = { server_version: options.serverVersion, protocol: 1, cwd: '/work' }
    }
    const status = options.status ?? makeStatus()
    const page1: ReleaseListPage = options.pages?.[0] ?? {
      releases: [
        makeRelease({
          tag: 'v0.2.7',
          name: 'Release v0.2.7',
          body: '### Highlights\n- Built-in updater.',
          published_at: '2026-03-01T12:00:00Z',
          is_current: false,
        }),
        makeRelease({
          tag: 'v0.2.6',
          name: 'Release v0.2.6',
          body: '### Highlights\n- Initial release notes.',
          published_at: '2026-02-15T08:30:00Z',
          html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.6',
          is_current: true,
        }),
      ],
      page: 1,
      next_page: 2,
      has_more: true,
      include_prerelease: false,
    }
    const page2: ReleaseListPage = options.pages?.[1] ?? {
      releases: [
        makeRelease({
          tag: 'v0.2.5',
          name: 'Release v0.2.5',
          body: 'Older notes for v0.2.5.',
          published_at: '2026-01-20T09:00:00Z',
          html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.5',
          is_current: false,
        }),
      ],
      page: 2,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    }
    const prereleasePage: ReleaseListPage = options.prereleasePage ?? {
      releases: [
        makeRelease({
          tag: 'v0.2.8-rc.1',
          name: 'v0.2.8-rc.1',
          body: 'Pre-release notes.',
          published_at: '2026-03-05T10:00:00Z',
          html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.8-rc.1',
          prerelease: true,
          is_current: false,
        }),
        makeRelease({
          tag: 'v0.2.7',
          name: 'Release v0.2.7',
          body: '### Highlights\n- Built-in updater.',
          published_at: '2026-03-01T12:00:00Z',
          is_current: false,
        }),
      ],
      page: 1,
      next_page: null,
      has_more: false,
      include_prerelease: true,
    }

    const getUpdateStatus = vi.fn().mockResolvedValue(status)
    const checkUpdate = vi.fn().mockResolvedValue(status)
    const applyUpdate = vi.fn().mockResolvedValue({ ...status, phase: 'downloading' as const })
    const ackUpdated = vi.fn().mockResolvedValue({ ...status, just_updated_from: null })
    const defaultPrerelease =
      options.defaultIncludePrerelease ?? isPrereleaseVersion(options.serverVersion ?? status.current_version)
    const listReleases = vi
      .fn()
      .mockImplementation(async (req: { page?: number; includePrerelease?: boolean } = {}) => {
        const wantsPrerelease = req.includePrerelease ?? defaultPrerelease
        if (wantsPrerelease) return prereleasePage
        if (req.page === 2) return page2
        return page1
      })

    vi.spyOn(connection, 'getApi').mockReturnValue({
      getUpdateStatus,
      checkUpdate,
      listReleases,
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
    return { wrapper, getUpdateStatus, checkUpdate, listReleases, applyUpdate, ackUpdated }
  }

  it('renders paginated release catalog, preserves scroll & selection on load more, and re-selects on prerelease toggle', async () => {
    const { wrapper, listReleases } = await mountDialog()

    const items = wrapper.findAll('.release-item')
    expect(items).toHaveLength(2)
    expect(items[0]!.text()).toContain('v0.2.7')
    expect(items[0]!.text()).toContain('Latest')
    expect(items[0]!.text()).toContain('Stable')
    expect(items[1]!.text()).toContain('v0.2.6')
    expect(items[1]!.text()).toContain('Current')
    expect(items[1]!.text()).toContain('Stable')
    expect(wrapper.get('.notes-meta').text()).toContain('Stable')

    // Current release is selected by default regardless of highlightCurrent.
    const richBefore = wrapper.getComponent(RichContent)
    expect(richBefore.props('text')).toContain('Initial release notes.')
    expect(richBefore.props('keyPrefix')).toBe('release:v0.2.6')

    // Switching to v0.2.7 updates RichContent and GitHub link.
    await items[0]!.trigger('click')
    const richAfter = wrapper.getComponent(RichContent)
    expect(richAfter.props('text')).toContain('Built-in updater.')
    expect(richAfter.props('keyPrefix')).toBe('release:v0.2.7')
    expect(wrapper.get('.github-btn').attributes('href')).toBe(
      'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
    )

    // Clicking Load more appends page 2 cleanly while preserving catalog scrollTop and active selection.
    const catalogEl = wrapper.get('.catalog-list').element as HTMLElement
    catalogEl.scrollTop = 120
    const firstBefore = wrapper.findAll('.release-item')[0]!.element
    const loadMoreBtn = wrapper.get('.load-more-btn')
    await loadMoreBtn.trigger('click')
    await flushPromises()
    expect(listReleases).toHaveBeenCalledWith({ page: 2, perPage: 10, includePrerelease: false })
    const itemsAfterLoadMore = wrapper.findAll('.release-item')
    expect(itemsAfterLoadMore).toHaveLength(3)
    expect(itemsAfterLoadMore[0]!.element).toBe(firstBefore)
    expect(itemsAfterLoadMore[2]!.text()).toContain('v0.2.5')
    expect(wrapper.find('.load-more-btn').exists()).toBe(false)
    expect(catalogEl.scrollTop).toBe(120)
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.7')

    // Toggling Show prereleases re-fetches page 1 and re-selects newest overall (not sticking to v0.2.7).
    const prereleaseSwitch = wrapper.get('button[role="switch"][aria-label="Show prereleases"]')
    await prereleaseSwitch.trigger('click')
    await flushPromises()
    expect(listReleases).toHaveBeenLastCalledWith({ page: 1, perPage: 10, includePrerelease: true })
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

  it('shows Update now and invokes applyUpdate when can_apply_update is true', async () => {
    const { wrapper, applyUpdate } = await mountDialog({
      status: makeStatus({
        has_update: true,
        can_apply_update: true,
        latest_tag: 'v0.2.7',
      }),
    })

    const applyBtn = wrapper.get('.apply-btn')
    expect(applyBtn.text()).toBe('Update now')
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
    const { wrapper, listReleases } = await mountDialog({
      serverVersion: '0.2.7-rc.7',
      status: makeStatus({ current_version: '0.2.7-rc.7', has_update: true, latest_tag: 'v0.2.7-rc.8' }),
      prereleasePage: {
        releases: [
          makeRelease({ tag: 'v0.2.7-rc.8', name: 'v0.2.7-rc.8', prerelease: true, is_current: false }),
          makeRelease({ tag: 'v0.2.7-rc.7', name: 'v0.2.7-rc.7', prerelease: true, is_current: true }),
          makeRelease({ tag: 'v0.2.6', name: 'v0.2.6', prerelease: false, is_current: false }),
        ],
        page: 1,
        next_page: null,
        has_more: false,
        include_prerelease: true,
      },
    })

    expect(listReleases).toHaveBeenCalledTimes(1)
    expect(listReleases).toHaveBeenCalledWith({ page: 1, perPage: 10 })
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

    expect(listReleases).toHaveBeenCalledWith({ page: 1, perPage: 10 })
    const prereleaseSwitch = wrapper.get('button[role="switch"][aria-label="Show prereleases"]')
    expect(prereleaseSwitch.attributes('aria-checked')).toBe('true')
    expect(wrapper.get('.updated-pill').text()).toBe('Updated from 0.2.6 to 0.2.7')
    wrapper.unmount()
  })

  it('auto-loads next catalog page on downward scroll near bottom and renders loading-more state', async () => {
    let resolvePage2: ((page: ReleaseListPage) => void) | undefined
    const { wrapper, listReleases } = await mountDialog()
    listReleases.mockImplementationOnce(
      () =>
        new Promise<ReleaseListPage>((resolve) => {
          resolvePage2 = resolve
        }),
    )

    const catalogEl = wrapper.get('.catalog-list').element as HTMLElement
    let scrollTop = 0
    Object.defineProperty(catalogEl, 'clientHeight', { configurable: true, get: () => 200 })
    Object.defineProperty(catalogEl, 'scrollHeight', { configurable: true, get: () => 500 })
    Object.defineProperty(catalogEl, 'scrollTop', {
      configurable: true,
      get: () => scrollTop,
      set: (value: number) => {
        scrollTop = value
      },
    })

    // Scrolling down within 120px of bottom triggers loadMoreReleases automatically.
    scrollTop = 210
    await wrapper.get('.catalog-list').trigger('scroll')
    await nextTick()
    expect(listReleases).toHaveBeenCalledWith({ page: 2, perPage: 10, includePrerelease: false })
    expect(wrapper.get('.catalog-more-state').text()).toBe('Loading…')
    expect(wrapper.find('.load-more-btn').exists()).toBe(false)

    resolvePage2!({
      releases: [makeRelease({ tag: 'v0.2.5', name: 'Release v0.2.5' })],
      page: 2,
      next_page: null,
      has_more: false,
      include_prerelease: false,
    })
    await flushPromises()
    expect(wrapper.findAll('.release-item')).toHaveLength(3)
    expect(wrapper.find('.catalog-more-state').exists()).toBe(false)
    wrapper.unmount()
  })

  it('formats catalog dates with relativeTimeText and detail header timestamps in English locale with 24h time', async () => {
    const fixedNow = new Date(2026, 5, 15, 20, 30, 30).getTime()
    const fifteenMinAgo = new Date(2026, 5, 15, 20, 15, 30).toISOString()
    vi.spyOn(Date, 'now').mockReturnValue(fixedNow)

    const { wrapper } = await mountDialog({
      locale: 'en',
      pages: [
        {
          releases: [
            makeRelease({ tag: 'v0.2.7', published_at: fifteenMinAgo, is_current: true }),
            makeRelease({ tag: 'v0.2.6', published_at: '2026-03-01', is_current: false }),
          ],
          page: 1,
          next_page: null,
          has_more: false,
          include_prerelease: false,
        },
      ],
    })

    const dates = wrapper.findAll('.release-date')
    expect(dates[0]!.text()).toBe('15m ago')
    expect(dates[0]!.attributes('title')).toBe('Jun 15, 2026 20:15:30')
    expect(wrapper.get('.meta-date').text()).toBe('Jun 15, 2026 20:15:30')

    await wrapper.findAll('.release-item')[1]!.trigger('click')
    expect(wrapper.get('.meta-date').text()).toBe('Mar 1, 2026')
    wrapper.unmount()
  })

  it('formats detail header timestamps in zh-CN locale with 24h time and date-only fallback', async () => {
    const fixedNow = new Date(2026, 11, 12, 20, 30, 30).getTime()
    const fifteenMinAgo = new Date(2026, 11, 12, 20, 15, 30).toISOString()
    vi.spyOn(Date, 'now').mockReturnValue(fixedNow)

    const { wrapper } = await mountDialog({
      locale: 'zh-CN',
      pages: [
        {
          releases: [
            makeRelease({ tag: 'v0.2.7', published_at: fifteenMinAgo, is_current: true }),
            makeRelease({ tag: 'v0.2.6', published_at: '2026-12-12', is_current: false }),
          ],
          page: 1,
          next_page: null,
          has_more: false,
          include_prerelease: false,
        },
      ],
    })

    const dates = wrapper.findAll('.release-date')
    expect(dates[0]!.text()).toBe('15 分钟前')
    expect(dates[0]!.attributes('title')).toBe('2026年12月12日 20:15:30')
    expect(wrapper.get('.meta-date').text()).toBe('2026年12月12日 20:15:30')

    await wrapper.findAll('.release-item')[1]!.trigger('click')
    expect(wrapper.get('.meta-date').text()).toBe('2026年12月12日')
    wrapper.unmount()
  })

  it('clears resetSelectionPending when a reset reload fails so Load more keeps current selection', async () => {
    const { wrapper, listReleases, checkUpdate } = await mountDialog()

    // User selects v0.2.7 instead of default current release v0.2.6.
    await wrapper.findAll('.release-item')[0]!.trigger('click')
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.7')

    // Check for updates triggers a reset loadReleases(true) that fails while keeping existing items.
    listReleases.mockRejectedValueOnce(new Error('GitHub rate limit'))
    await wrapper.get('.check-btn').trigger('click')
    await flushPromises()
    expect(checkUpdate).toHaveBeenCalledWith({ force: true, includePrerelease: false })
    expect(wrapper.get('.catalog-inline-error').text()).toContain('GitHub rate limit')
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.7')

    // Inline error hides Load more fallback; retrying loads page 2 and preserves v0.2.7.
    expect(wrapper.find('.load-more-btn').exists()).toBe(false)
    await wrapper.get('.catalog-inline-error button').trigger('click')
    await flushPromises()
    expect(wrapper.findAll('.release-item')).toHaveLength(3)
    expect(wrapper.getComponent(RichContent).props('keyPrefix')).toBe('release:v0.2.7')
    wrapper.unmount()
  })
})
