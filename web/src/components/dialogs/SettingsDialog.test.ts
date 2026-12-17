import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../../i18n/index.ts'
import type { UpdateStatusInfo } from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useUpdateStore } from '../../stores/update.ts'
import SettingsDialog from './SettingsDialog.vue'

describe('SettingsDialog responsive layout styles', () => {
  it('prevents row flex-shrinking, fixed-height overlap, and button character wrapping on narrow screens', () => {
    const source = readFileSync(resolve(process.cwd(), 'src/components/dialogs/SettingsDialog.vue'), 'utf8')
    const rowMatch = source.match(/\.row\s*\{([^}]*)\}/s)
    expect(rowMatch).not.toBeNull()
    const rowRule = rowMatch![1]!
    expect(rowRule).toMatch(/\bflex:\s*none;/)
    expect(rowRule).toMatch(/\bflex-wrap:\s*wrap;/)
    expect(rowRule).toMatch(/\bmin-height:\s*48px;/)
    expect(rowRule).not.toMatch(/(?:^|[\s;])height:\s*\d/)

    expect(source).toMatch(/\.notifications\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.about-row\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.about\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.row\s+:deep\(\.dialog-button\)\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.row\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s)
    expect(source).toMatch(/\.window-controls\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(source).toMatch(/\.config-actions\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(source).toMatch(/\.window-info\s*\{[^}]*min-width:\s*0;/s)
    expect(source).toMatch(/\.backend-info\s*\{[^}]*min-width:\s*0;/s)
    expect(source).toMatch(/\.update-info\s*\{[^}]*min-width:\s*0;/s)
    expect(source).toMatch(/\.update-actions\s*\{[^}]*flex-wrap:\s*wrap;/s)
  })
})

describe('SettingsDialog footer and backend summary', () => {
  beforeEach(() => {
    localStorage.clear()
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('shows backend version, GitHub link, and Auto backend label', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore()
    const wrapper = mount(SettingsDialog, {
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })

    expect(wrapper.get('.about').text()).toBe('ref')
    expect(wrapper.get('.backend-detail').text()).toBe('Auto')

    const githubLink = wrapper.get('a.github-link')
    expect(githubLink.attributes('href')).toBe('https://github.com/GDNDZZK/ref')
    expect(githubLink.attributes('target')).toBe('_blank')
    expect(githubLink.attributes('rel')).toBe('noopener noreferrer')
    expect(githubLink.attributes('aria-label')).toBe('GitHub repository')
    expect(githubLink.find('svg').exists()).toBe(true)

    connection.hello = { server_version: '0.2.6-rc.12', protocol: 1, cwd: '/work' }
    await nextTick()
    expect(wrapper.get('.about').text()).toBe('ref 0.2.6-rc.12')

    connection.serverInfo = { version: '0.2.6-rc.12', cwd: '/work', mock: false }
    await nextTick()
    expect(wrapper.get('.about').text()).toBe('ref 0.2.6-rc.12')

    connection.serverInfo = { version: '0.2.6', cwd: '/work', mock: false }
    connection.hello = { server_version: '0.2.5', protocol: 1, cwd: '/work' }
    await nextTick()
    expect(wrapper.get('.about').text()).toBe('ref-web 0.2.6 · backend 0.2.5')

    connection.hello = undefined
    await nextTick()
    expect(wrapper.get('.about').text()).toBe('ref 0.2.6')
    wrapper.unmount()
  })

  it('formats mismatched client and backend versions in zh-CN', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore()
    connection.serverInfo = { version: '0.2.6', cwd: '/work', mock: false }
    connection.hello = { server_version: '0.2.5', protocol: 1, cwd: '/work' }

    const wrapper = mount(SettingsDialog, {
      global: { plugins: [pinia, createAppI18n(['zh-CN'])] },
    })
    expect(wrapper.get('.about').text()).toBe('ref-web 0.2.6 · 后端 0.2.5')
    wrapper.unmount()
  })

  it('renders dedicated Updates row below Backend row and keeps about-row clean', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const dialogs = useDialogsStore()
    const update = useUpdateStore()
    const checkSpy = vi.spyOn(update, 'checkForUpdates').mockResolvedValue(null)
    const wrapper = mount(SettingsDialog, {
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })

    expect(wrapper.find('.about-row .updates-btn').exists()).toBe(false)
    expect(wrapper.get('.update-row').text()).toContain('Software updates')
    expect(wrapper.get('.update-summary').text()).toBe('View release notes and check for updates')
    expect(wrapper.get('.check-updates-btn').text()).toBe('Check')
    expect(wrapper.get('.open-update-btn').text()).toBe('Release notes…')
    expect(wrapper.get('.open-update-btn .face').classes()).toContain('secondary')

    await wrapper.get('.check-updates-btn').trigger('click')
    expect(checkSpy).toHaveBeenCalledWith(true)

    const baseStatus: UpdateStatusInfo = {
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
    }
    update.handleUpdateStatus(baseStatus)
    await nextTick()
    expect(wrapper.get('.update-summary').text()).toBe('Up to date (0.2.7)')
    expect(wrapper.get('.update-summary').classes()).not.toContain('available')

    update.checking = true
    await nextTick()
    expect(wrapper.get('.check-updates-btn').text()).toBe('Checking…')
    expect(wrapper.get('.check-updates-btn').attributes('disabled')).toBeDefined()

    update.checking = false
    update.handleUpdateStatus({ ...baseStatus, phase: 'checking' })
    await nextTick()
    expect(wrapper.get('.check-updates-btn').text()).toBe('Checking…')

    update.handleUpdateStatus({ ...baseStatus, has_update: true, latest_version: '0.2.8' })
    await nextTick()
    expect(wrapper.get('.check-updates-btn').text()).toBe('Check')
    expect(wrapper.get('.update-summary').text()).toBe('Update available: v0.2.8')
    expect(wrapper.get('.update-summary').classes()).toContain('available')
    expect(wrapper.get('.open-update-btn').text()).toBe('Update…')
    expect(wrapper.get('.open-update-btn .face').classes()).toContain('primary')

    await wrapper.get('.open-update-btn').trigger('click')
    expect(dialogs.current).toEqual({ kind: 'update' })
    wrapper.unmount()
  })

  it('invalidates cached releases catalog when reloadConfig succeeds', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore()
    const update = useUpdateStore()
    update.releases = [
      {
        tag: 'v0.2.7',
        name: 'v0.2.7',
        body: '',
        published_at: '2026-03-01T00:00:00Z',
        html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
        prerelease: false,
        is_current: true,
        has_matching_asset: true,
      },
    ]
    update.releasesLoaded = true
    update.releasesIncludePrerelease = false
    const reloadSpy = vi.spyOn(connection, 'reloadConfig').mockResolvedValue({
      config: {
        agents: [],
        default_agent: 'build',
        models: [],
        commands: [],
        mcp: [],
        tui: null,
        warnings: [],
      },
      warnings: [],
    })

    const wrapper = mount(SettingsDialog, {
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    await wrapper.get('.config-actions button').trigger('click')
    await flushPromises()
    expect(reloadSpy).toHaveBeenCalledTimes(1)
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.releasesIncludePrerelease).toBeNull()
    wrapper.unmount()
  })

  it('renders Sign out button for channel connections and hides it in direct mode', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore()
    const dialogs = useDialogsStore()
    const signOutSpy = vi.spyOn(connection, 'signOut').mockImplementation(() => {})
    const closeSpy = vi.spyOn(dialogs, 'close').mockImplementation(() => {})

    const wrapper = mount(SettingsDialog, {
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    await wrapper.get('.signout-btn').trigger('click')
    expect(signOutSpy).toHaveBeenCalledTimes(1)
    expect(closeSpy).toHaveBeenCalledTimes(1)
    wrapper.unmount()

    const fakeSockets: { close: ReturnType<typeof vi.fn> }[] = []
    vi.stubGlobal(
      'WebSocket',
      class {
        close = vi.fn()
        send = vi.fn()
        constructor() {
          fakeSockets.push(this)
        }
      },
    )
    connection.start('ws://direct-cli/ws', '/work', { direct: true })
    expect(fakeSockets).toHaveLength(1)
    const directWrapper = mount(SettingsDialog, {
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    expect(directWrapper.find('.signout-row').exists()).toBe(false)
    directWrapper.unmount()
    connection.stop()
  })
})
