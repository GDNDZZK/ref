import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createAppI18n } from '../../i18n/index.ts'
import { useConnectionStore } from '../../stores/connection.ts'
import BackendDialog from './BackendDialog.vue'

const saved = { url: 'wss://one/ws?route=a', token: 'saved-secret' }

function setup(observer = false) {
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  const pinia = createPinia()
  setActivePinia(pinia)
  const connection = useConnectionStore()
  connection.savedBackend = saved
  if (observer) connection.serverInfo = { version: 'test', cwd: '', mock: false, readonly: true }
  const change = vi.spyOn(connection, 'switchBackend').mockImplementation(() => {})
  const wrapper = mount(BackendDialog, { global: { plugins: [pinia, createAppI18n(['en'])] } })
  const url = wrapper.get('input.input')
  const token = wrapper.get('#backend-token-input')
  return { wrapper, url, token, change }
}

afterEach(() => {
  useConnectionStore().$dispose()
  vi.unstubAllGlobals()
})

describe('BackendDialog credentials', () => {
  it('does not offer saved credentials in the observer form', async () => {
    const { wrapper, url } = setup(true)
    expect((url.element as HTMLInputElement).value).toBe('')
    await url.setValue(saved.url)
    expect(wrapper.find('.clear-token').exists()).toBe(false)
    wrapper.unmount()
  })

  it('retains an existing token only for a normalized match including path and query', async () => {
    const { wrapper, url, change } = setup()
    await url.setValue('wss://ONE:443/ws?route=a')
    expect(wrapper.find('.clear-token').exists()).toBe(true)
    await wrapper.get('.right-actions .dialog-button').trigger('click')
    expect(change).toHaveBeenCalledWith({ mode: 'temporary', ...saved })
    wrapper.unmount()
  })

  it('does not save a previous token with a changed route', async () => {
    const { wrapper, url, change } = setup()
    const next = 'wss://one/ws?route=b'
    await url.setValue(next)
    expect(wrapper.find('.clear-token').exists()).toBe(false)
    await wrapper.get('.right-actions .dialog-button:last-child').trigger('click')
    expect(change).toHaveBeenCalledWith({ mode: 'saveDefault', url: next, token: undefined })
    wrapper.unmount()
  })

  it('requires retyping even a manually entered token after changing hosts', async () => {
    const { wrapper, url, token, change } = setup()
    await token.setValue('old-typed')
    const next = 'wss://two/ws'
    await url.setValue(next)
    expect((token.element as HTMLInputElement).value).toBe('')
    await token.setValue('new-typed')
    await token.trigger('keydown.enter')
    expect(change).toHaveBeenCalledWith({ mode: 'temporary', url: next, token: 'new-typed' })
    wrapper.unmount()
  })
})
