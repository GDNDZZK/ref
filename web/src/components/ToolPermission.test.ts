import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { describe, expect, it, vi } from 'vitest'
import permissionFixture from '../../../crates/proto/fixtures/session_event/permission.json'
import { createAppI18n } from '../i18n/index.ts'
import type { PermissionRequest } from '../proto/generated'
import { useConnectionStore } from '../stores/connection.ts'
import ToolPermission from './ToolPermission.vue'

const BASE_REQUEST = permissionFixture.request as PermissionRequest

function mountPermission(request: PermissionRequest | undefined) {
  return mount(ToolPermission, {
    props: { request, waiting: 0 },
    global: { plugins: [createPinia(), createAppI18n(['en'])] },
  })
}

describe('ToolPermission', () => {
  it('renders the preview diff block above the buttons when preview is present', () => {
    const wrapper = mountPermission(BASE_REQUEST)

    expect(wrapper.text()).toContain('Preview')
    expect(wrapper.get('.added').text()).toBe('+1')
    expect(wrapper.get('.removed').text()).toBe('-1')
    expect(wrapper.find('.rows').exists()).toBe(true)
    expect(wrapper.find('.chip').exists()).toBe(false)

    const previewEl = wrapper.get('.rows').element
    const choicesEl = wrapper.get('.choices').element
    expect(previewEl.compareDocumentPosition(choicesEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  it('omits the preview block when preview is absent', () => {
    const wrapper = mountPermission({ ...BASE_REQUEST, preview: undefined })

    expect(wrapper.text()).not.toContain('Preview')
    expect(wrapper.find('.rows').exists()).toBe(false)
    expect(wrapper.find('.added').exists()).toBe(false)
    expect(wrapper.find('.removed').exists()).toBe(false)
  })

  it('shows the truncated marker when preview.truncated is true', () => {
    const wrapper = mountPermission({
      ...BASE_REQUEST,
      preview: {
        ...BASE_REQUEST.preview!,
        added: 20,
        removed: 5,
        truncated: true,
      },
    })

    expect(wrapper.get('.added').text()).toBe('+20')
    expect(wrapper.get('.removed').text()).toBe('-5')
    expect(wrapper.get('.chip').text()).toBe('truncated')
  })

  it('shows updated modifier and Esc keycaps on the permission buttons', () => {
    const wrapper = mountPermission(BASE_REQUEST)
    const expected = /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent || '')
      ? ['⌘↵', '⌘⇧↵', 'Esc']
      : ['Ctrl+↵', 'Ctrl+⇧↵', 'Esc']
    expect(wrapper.findAll('.choice kbd').map((node) => node.text())).toEqual(expected)
  })

  it('shows waiting status without approval buttons in readonly mode', () => {
    const pinia = createPinia()
    useConnectionStore(pinia).hello = { server_version: '0.2.8', cwd: '', readonly: true }
    const wrapper = mount(ToolPermission, {
      props: { request: BASE_REQUEST, waiting: 1 },
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    expect(wrapper.findAll('.choice')).toHaveLength(0)
    expect(wrapper.get('.readonly-status').text()).toBe('Waiting for the owner to approve')
    expect(wrapper.get('.more').text()).toContain('1')
    wrapper.unmount()
  })

  it('constrains folding grid column and inner wrappers so diff previews can scroll horizontally', () => {
    const source = readFileSync(resolve(process.cwd(), 'src/components/ToolPermission.vue'), 'utf8')
    expect(source).toMatch(/\.permission\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\);/s)
    expect(source).toMatch(/\.fold\s*\{[^}]*min-width:\s*0;/s)
    expect(source).toMatch(/\.section\s*\{[^}]*min-width:\s*0;/s)
  })

  it('deactivates diff highlighting once the permission request is answered', async () => {
    const wrapper = mountPermission(BASE_REQUEST)
    await flushPromises()
    await vi.waitFor(() => expect(wrapper.find('.rows .row.added .token').exists()).toBe(true))

    await wrapper.setProps({ request: undefined })
    await flushPromises()
    expect(wrapper.find('.rows').exists()).toBe(true)
    expect(wrapper.find('.rows .row.added .token').exists()).toBe(false)
    wrapper.unmount()
  })
})
