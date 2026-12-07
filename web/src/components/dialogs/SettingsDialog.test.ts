import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../../i18n/index.ts'
import { useConnectionStore } from '../../stores/connection.ts'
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
})
