import { describe, expect, it, vi } from 'vitest'
import {
  BACKEND_STORAGE_KEY,
  clearSavedBackend,
  directBackendFromEnvironment,
  maskToken,
  readSavedBackend,
  resolveBackend,
  subscribeBackendStorage,
  temporaryFromSearch,
  validateBackendUrl,
  writeSavedBackend,
} from './backend.ts'

describe('backend', () => {
  it('validates ws:// and wss:// URLs and rejects invalid schemes', () => {
    expect(validateBackendUrl('')).toEqual({ ok: false, errorKey: 'dialog.backend.emptyUrl' })
    expect(validateBackendUrl('http://localhost:8080/ws')).toEqual({
      ok: false,
      errorKey: 'dialog.backend.invalidUrl',
    })
    expect(validateBackendUrl('ws://127.0.0.1:9000/ws')).toEqual({
      ok: true,
      url: 'ws://127.0.0.1:9000/ws',
    })
    expect(validateBackendUrl('wss://example.com/ws')).toEqual({
      ok: true,
      url: 'wss://example.com/ws',
    })
  })

  it('persists and clears ref.backend.v1 and masks tokens', () => {
    const store = new Map<string, string>()
    const storage = {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => {
        store.set(k, v)
      },
      removeItem: (k: string) => {
        store.delete(k)
      },
    }

    writeSavedBackend({ url: 'wss://remote.dev/ws', token: 'secret-token-1234' }, storage)
    expect(readSavedBackend(storage)).toEqual({
      url: 'wss://remote.dev/ws',
      token: 'secret-token-1234',
    })
    expect(JSON.parse(store.get(BACKEND_STORAGE_KEY)!)).toEqual({
      url: 'wss://remote.dev/ws',
      token: 'secret-token-1234',
    })
    expect(maskToken('secret-token-1234')).toBe('••••1234')
    expect(maskToken('ab')).toBe('••••')
    expect(maskToken()).toBe('')

    clearSavedBackend(storage)
    expect(readSavedBackend(storage)).toBeUndefined()
  })

  it('resolves backends in order: direct > temporary > saved > auto', () => {
    const base = {
      search: '',
      directUrl: undefined,
      defaultUrl: 'ws://localhost/ws',
      saved: { url: 'ws://saved/ws', token: 'tok-saved' },
      temporary: { url: 'ws://temp/ws', token: 'tok-temp' },
    }
    const search = '?server=wss://cli/ws&token=tok-cli'
    expect(resolveBackend({ ...base, search })).toEqual(resolveBackend(base))
    expect(resolveBackend({ ...base, directUrl: 'ws://env/ws' })).toEqual({
      source: 'direct',
      url: 'ws://env/ws',
      token: undefined,
      direct: true,
    })
    expect(resolveBackend(base)).toEqual({
      source: 'temporary',
      url: 'ws://localhost/ws',
      upstreamUrl: 'ws://temp/ws',
      token: 'tok-temp',
      direct: false,
    })
    expect(resolveBackend({ ...base, temporary: undefined })).toEqual({
      source: 'saved',
      url: 'ws://localhost/ws',
      upstreamUrl: 'ws://saved/ws',
      token: 'tok-saved',
      direct: false,
    })
    expect(resolveBackend({ search: '', directUrl: undefined, defaultUrl: 'ws://localhost/ws' })).toEqual({
      source: 'auto',
      url: 'ws://localhost/ws',
      direct: false,
    })
  })

  it('pairs the temporary token only with its target, with no fallback even for the same URL', () => {
    const saved = { url: 'wss://host/ws', token: 'saved' }
    const defaultUrl = 'ws://localhost/ws'
    const search = '?server=wss://host/ws'
    expect(temporaryFromSearch('?token=web')).toBeUndefined()
    expect(directBackendFromEnvironment({ search, directUrl: 'ws://dev' })).toBeUndefined()
    expect(temporaryFromSearch(`${search}&token=`)).toStrictEqual({ url: saved.url })
    expect(temporaryFromSearch(`${search}&token=up`)).toEqual({ url: saved.url, token: 'up' })
    expect(resolveBackend({ defaultUrl, saved, temporary: temporaryFromSearch(search) })).toEqual({
      source: 'temporary',
      direct: false,
      url: defaultUrl,
      upstreamUrl: saved.url,
      token: undefined,
    })
  })

  it('rejects ambiguous and malformed overrides before URL normalization', () => {
    for (const url of [
      '',
      'http://host',
      'ws:host',
      'ws:///host',
      'ws://@host',
      'wss://u:p@host/ws',
      'ws://host/#',
      'ws://host/#secret',
      'ws://host/?token=secret',
      'ws://host/?a=1&%74oKen=secret',
      'ws://host/\\path',
      'ws://host/\npath',
      'ws://host/\u0000path',
      ' ws://host',
    ]) {
      expect(() => temporaryFromSearch(`?server=${encodeURIComponent(url)}`)).toThrow(
        'invalid ?server= parameters',
      )
    }
    for (const suffix of ['server=ws://b', 'token=x&token=y', 'token=%09', 'token=a%26b', 'token=a%23b']) {
      const search = `?server=ws://host&${suffix}`
      expect(() => temporaryFromSearch(search)).toThrow('invalid ?server= parameters')
      expect(directBackendFromEnvironment({ search, directUrl: 'ws://dev' })).toBeUndefined()
    }
  })

  it('syncs saved backend changes across tabs via storage events', () => {
    localStorage.clear()
    const onChange = vi.fn()
    const unsubscribe = subscribeBackendStorage(onChange)
    try {
      localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify({ url: 'ws://peer:9000/ws' }))
      window.dispatchEvent(
        new StorageEvent('storage', {
          key: BACKEND_STORAGE_KEY,
          newValue: localStorage.getItem(BACKEND_STORAGE_KEY),
        }),
      )
      expect(onChange).toHaveBeenCalledWith({ url: 'ws://peer:9000/ws' })
    } finally {
      unsubscribe()
    }
  })
})
