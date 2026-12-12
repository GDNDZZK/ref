import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../../i18n/index.ts'
import type { RefApi } from '../../net/api.ts'
import type { ReleaseListPage, ReleaseSummary, UpdateStatusInfo } from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
import { useUpdateStore } from '../../stores/update.ts'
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
    vi.unstubAllGlobals()
  })

  async function mountDialog(
    options: {
      status?: UpdateStatusInfo
      pages?: ReleaseListPage[]
      prereleasePage?: ReleaseListPage
      highlightCurrent?: boolean
    } = {},
  ) {
    const connection = useConnectionStore()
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
    const listReleases = vi
      .fn()
      .mockImplementation(async (req: { page?: number; includePrerelease?: boolean } = {}) => {
        if (req.includePrerelease) return prereleasePage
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
      props: { highlightCurrent: options.highlightCurrent ?? false },
      attachTo: document.body,
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    await flushPromises()
    return { wrapper, getUpdateStatus, checkUpdate, listReleases, applyUpdate, ackUpdated }
  }

  it('renders paginated release catalog, switches versions with RichContent, loads more pages, and toggles prereleases', async () => {
    const { wrapper, listReleases } = await mountDialog()

    const items = wrapper.findAll('.release-item')
    expect(items).toHaveLength(2)
    expect(items[0]!.text()).toContain('v0.2.7')
    expect(items[0]!.text()).toContain('2026-03-01')
    expect(items[0]!.text()).toContain('Latest')
    expect(items[1]!.text()).toContain('v0.2.6')
    expect(items[1]!.text()).toContain('Current')

    // First release is selected by default and rendered via RichContent.
    const richBefore = wrapper.getComponent(RichContent)
    expect(richBefore.props('text')).toContain('Built-in updater.')
    expect(richBefore.props('keyPrefix')).toBe('release:v0.2.7')

    // Switching to the second release updates RichContent and GitHub link.
    await items[1]!.trigger('click')
    const richAfter = wrapper.getComponent(RichContent)
    expect(richAfter.props('text')).toContain('Initial release notes.')
    expect(richAfter.props('keyPrefix')).toBe('release:v0.2.6')
    expect(wrapper.get('.github-btn').attributes('href')).toBe(
      'https://github.com/GDNDZZK/ref/releases/tag/v0.2.6',
    )

    // Clicking Load more appends page 2 cleanly and hides the button when exhausted.
    const loadMoreBtn = wrapper.get('.load-more-btn')
    await loadMoreBtn.trigger('click')
    await flushPromises()
    expect(listReleases).toHaveBeenCalledWith({ page: 2, perPage: 10, includePrerelease: false })
    expect(wrapper.findAll('.release-item')).toHaveLength(3)
    expect(wrapper.findAll('.release-item')[2]!.text()).toContain('v0.2.5')
    expect(wrapper.find('.load-more-btn').exists()).toBe(false)

    // Toggling Include prereleases re-fetches page 1 with includePrerelease: true.
    const prereleaseSwitch = wrapper.get('button[role="switch"][aria-label="Include prereleases"]')
    await prereleaseSwitch.trigger('click')
    await flushPromises()
    expect(listReleases).toHaveBeenLastCalledWith({ page: 1, perPage: 10, includePrerelease: true })
    const prereleaseItems = wrapper.findAll('.release-item')
    expect(prereleaseItems).toHaveLength(1)
    expect(prereleaseItems[0]!.text()).toContain('v0.2.8-rc.1')
    expect(prereleaseItems[0]!.text()).toContain('Pre-release')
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
})
