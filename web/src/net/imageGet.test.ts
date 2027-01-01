import { afterEach, describe, expect, it, vi } from 'vitest'
import { ImagePreviews } from '../model/imagePreviews.ts'
import { RefApi } from './api.ts'
import { RefError } from './connection.ts'
import type { RefConnection } from './connection.ts'
import { abortImageBindings, acceptDirectImage, acceptLink, logoutImageSession } from './imageGet.ts'
import type { ServerInfo } from './transport.ts'

const image = {
  object: 'b'.repeat(64),
  bind: 'c'.repeat(64),
  mime: 'image/jpeg',
  size: 1024,
  stable: true,
}
const base = `${location.origin}/api/image/v1/`
const info = (): ServerInfo => ({ version: '1', cwd: '/', mock: false, image_get_v1: true })

function setup() {
  const fetch = vi.fn().mockResolvedValue({ status: 204 })
  vi.stubGlobal('fetch', fetch)
  const connection = {
    transportInfo: info() as ServerInfo | undefined,
    state: 'open',
    request: vi.fn().mockResolvedValue({ image }),
  }
  const api = new RefApi(connection as unknown as RefConnection)
  return { api, fetch, connection }
}

afterEach(() => {
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe('image GET', () => {
  it('binds once per connection, reuses global URLs without 80s rebinds, and rebinds on retry', async () => {
    const now = vi.spyOn(performance, 'now').mockReturnValue(0)
    const { api, fetch, connection } = setup()
    const other = { ...image, object: 'd'.repeat(64), bind: 'e'.repeat(64) }
    connection.request.mockResolvedValueOnce({ image }).mockResolvedValueOnce({ image: other })
    const [a, b] = await Promise.all([api.getImage('s', 'a'), api.getImage('t', 'b')])
    expect(a).toEqual({ url: base + image.object, mime: image.mime, size: 1024, stable: true })
    expect(b.url).toBe(base + other.object)
    expect(fetch).toHaveBeenCalledOnce()
    const binding = expect.objectContaining({
      method: 'POST',
      mode: 'same-origin',
      referrerPolicy: 'origin',
      credentials: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ bind: image.bind }),
    })
    expect(fetch).toHaveBeenLastCalledWith(`${base}bind`, binding)
    expect(connection.request).toHaveBeenNthCalledWith(1, { op: 'get_image', session_id: 's', image_id: 'a' })

    // No periodic 80s rebind: the 24h cookie stays bound on the same connection.
    now.mockReturnValue(30 * 60_000)
    await api.getImage('s', 'a')
    expect(fetch).toHaveBeenCalledOnce()

    // Explicit or 404 auto-retry refreshes the Cookie via POST /api/image/v1/bind.
    await api.getImage('s', 'a', true)
    expect(connection.request).toHaveBeenLastCalledWith({
      op: 'get_image',
      session_id: 's',
      image_id: 'a',
      web_retry: true,
    })
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(fetch).toHaveBeenLastCalledWith(`${base}bind`, binding)

    // A fresh transport binds once again.
    connection.transportInfo = info()
    connection.request.mockClear()
    fetch.mockClear()
    const sameObject = { ...image, bind: 'f'.repeat(64) }
    connection.request.mockResolvedValueOnce({ image }).mockResolvedValueOnce({ image: sameObject })
    const [first, second] = await Promise.all([api.getImage('s', 'a'), api.getImage('t', 'a')])
    expect(first.url).toBe(base + image.object)
    expect(second.url).toBe(first.url)
    expect(fetch).toHaveBeenCalledOnce()
  })

  it('does not send a get_image through a legacy or closed transport', async () => {
    const { api, fetch, connection } = setup()
    for (const legacy of [undefined, { ...info(), image_get_v1: undefined }]) {
      connection.transportInfo = legacy
      await expect(api.getImage('s', 'a')).rejects.toMatchObject({ code: 'image_bridge_required' })
    }
    connection.transportInfo = info()
    connection.state = 'closed'
    await expect(api.getImage('s', 'a')).rejects.toMatchObject({ code: 'preview_unbound' })
    expect(connection.request).not.toHaveBeenCalled()
    expect(fetch).not.toHaveBeenCalled()
  })

  it('rejects legacy bytes, URL overrides, and invalid link descriptors', async () => {
    const { fetch } = setup()
    const transport = info()
    const accept = (value: unknown) => acceptLink(transport, value, false)
    for (const value of [
      null,
      [],
      { mime: 'image/png', data: 'AAAA' },
      { ...image, data: 'AAAA' },
      { ...image, url: 'https://example.org/x' },
      { ...image, scope: 'a'.repeat(64) },
      { ...image, object: '../x' },
      { ...image, object: 'A'.repeat(64) },
      { ...image, bind: 'a'.repeat(63) },
      { ...image, mime: 'image/svg+xml' },
      { ...image, size: 0 },
      { ...image, size: 1.5 },
      { ...image, size: 48 * 1024 * 1024 + 1 },
      { ...image, stable: 'yes' },
    ]) {
      await expect(accept(value)).rejects.toBeInstanceOf(RefError)
    }
    expect(fetch).not.toHaveBeenCalled()
  })

  it('never uses a failed bind or forwards network details, but allows a fresh attempt', async () => {
    const { api, fetch, connection } = setup()
    fetch.mockResolvedValueOnce({ status: 404 }).mockRejectedValueOnce(new Error('secret'))
    await expect(api.getImage('s', 'a')).rejects.toMatchObject({ code: 'preview_unavailable' })
    await expect(api.getImage('s', 'a')).rejects.toThrow('Image unavailable')
    await api.getImage('s', 'a', true)
    expect(fetch).toHaveBeenCalledTimes(3)
    connection.request.mockRejectedValueOnce(new RefError('denied', 'read_only'))
    await expect(api.getImage('s', 'a')).rejects.toMatchObject({ code: 'read_only' })
    connection.request.mockRejectedValueOnce(new RefError('failed'))
    await expect(api.getImage('s', 'a')).rejects.toMatchObject({ code: 'preview_unavailable' })
    expect(fetch).toHaveBeenCalledTimes(3)
  })

  it('reuses cached URLs across 30+ minutes and auto-retries once per revision', async () => {
    const now = vi.spyOn(performance, 'now').mockReturnValue(0)
    const { api, connection, fetch } = setup()
    const cache = new ImagePreviews('stored')
    const load = (retry = false) => cache.load(api, 's', 'a', retry)
    const url = await load()
    expect(url).toBe(base + image.object)

    // Still reused with zero RPCs after 30 minutes (no 30s client expiry).
    now.mockReturnValue(30 * 60_000)
    expect(await load()).toBe(url)
    expect(connection.request).toHaveBeenCalledOnce()

    // First decode/404 failure triggers one silent auto-retry without recording a failure.
    expect(cache.decodeFailed('a', url, true)).toBe(true)
    expect(cache.error('a')).toBeUndefined()
    const fresh = { ...image, object: 'd'.repeat(64), bind: 'e'.repeat(64), stable: false }
    connection.request.mockResolvedValueOnce({ image: fresh })
    const retriedUrl = await load(true)
    expect(retriedUrl).toBe(base + fresh.object)
    expect(fetch).toHaveBeenCalledTimes(2)

    // Second decode failure for the same revision does NOT auto-retry again; records error.
    expect(cache.decodeFailed('a', retriedUrl, true)).toBe(false)
    expect(cache.error('a')).toBe('preview_unavailable')
    await expect(load()).rejects.toMatchObject({ code: 'preview_unavailable' })

    // Dropping the entry (new revision) resets autoRetried.
    cache.drop('a')
    const reloaded = await load()
    expect(cache.decodeFailed('a', reloaded, true)).toBe(true)
  })

  it('discards replies from an old transport both before and after binding', async () => {
    const { api, fetch, connection } = setup()
    const old = api.getImage('s', 'a')
    connection.transportInfo = info()
    await expect(old).rejects.toMatchObject({ code: 'preview_unbound' })
    expect(fetch).not.toHaveBeenCalled()
    fetch.mockImplementationOnce(async () => {
      connection.state = 'connecting'
      return { status: 204 }
    })
    await expect(api.getImage('s', 'a')).rejects.toMatchObject({ code: 'preview_unbound' })
    expect(fetch).toHaveBeenCalledOnce()
  })

  it('decodes raw get_image replies into revocable blob URLs in direct dev mode', async () => {
    const revoke = vi.spyOn(URL, 'revokeObjectURL')
    const { fetch, connection } = setup()
    connection.transportInfo = undefined
    connection.request.mockResolvedValue({ image: { mime: 'image/png', data: 'iVBORw0KGgo=' } })
    const directApi = new RefApi(connection as unknown as RefConnection, { direct: true })

    const link = await directApi.getImage('s', 'a', true)
    expect(connection.request).toHaveBeenLastCalledWith({ op: 'get_image', session_id: 's', image_id: 'a' })
    expect(fetch).not.toHaveBeenCalled()
    expect(link.url.startsWith('blob:')).toBe(true)
    expect(link.mime).toBe('image/png')
    expect(link.size).toBe(8)
    link.revoke?.()
    expect(revoke).toHaveBeenCalledWith(link.url)

    const cache = new ImagePreviews('stored')
    const cachedUrl = await cache.load(directApi, 's', 'a', false)
    expect(cachedUrl.startsWith('blob:')).toBe(true)
    cache.drop('a')
    expect(revoke).toHaveBeenCalledWith(cachedUrl)

    const secondUrl = await cache.load(directApi, 's', 'b', false)
    cache.clear()
    expect(revoke).toHaveBeenCalledWith(secondUrl)

    expect(() => acceptDirectImage({ mime: 'image/svg+xml', data: 'AAAA' })).toThrow('Invalid image')
    for (const bad of [null, [], { mime: 'image/png', data: '' }, { mime: 'image/png', data: '!!!' }]) {
      expect(() => acceptDirectImage(bad)).toThrow('Image unavailable')
    }
  })

  it('aborts in-flight bind requests and posts best-effort logout on sign-out', async () => {
    const { api, fetch, connection } = setup()
    let signal: AbortSignal | undefined
    let resolveBind!: (value: { status: number }) => void
    fetch.mockImplementationOnce(
      (_input: unknown, init?: RequestInit) =>
        new Promise((resolve) => {
          signal = init?.signal ?? undefined
          resolveBind = resolve
        }),
    )
    const pending = api.getImage('s', 'a')
    await vi.waitFor(() => expect(signal).toBeDefined())
    abortImageBindings(connection.transportInfo)
    expect(signal?.aborted).toBe(true)
    resolveBind({ status: 204 })
    await expect(pending).rejects.toMatchObject({ code: 'preview_unavailable' })

    // Aborted bind never marks the transport bound: the next request must bind fresh.
    await api.getImage('s', 'a')
    expect(fetch).toHaveBeenCalledTimes(2)

    logoutImageSession()
    expect(fetch).toHaveBeenLastCalledWith(
      `${base}logout`,
      expect.objectContaining({
        method: 'POST',
        mode: 'same-origin',
        referrerPolicy: 'origin',
        credentials: 'same-origin',
        redirect: 'error',
        cache: 'no-store',
      }),
    )
  })

  it('preserves autoRetried quota across LRU capacity eviction until drop', async () => {
    const { api, connection } = setup()
    const big = 20 * 1024 * 1024
    const make = (tag: string, size = big) => ({ ...image, object: tag.repeat(64), size })
    connection.request
      .mockResolvedValueOnce({ image: make('1') })
      .mockResolvedValueOnce({ image: make('2') })
      .mockResolvedValueOnce({ image: make('3') })
      .mockResolvedValueOnce({ image: make('4') })
      .mockResolvedValueOnce({ image: make('5') })
      .mockResolvedValueOnce({ image: make('6') })

    const cache = new ImagePreviews('markdown')
    const url1 = await cache.load(api, 's', 'a', false)
    expect(cache.decodeFailed('a', url1, true)).toBe(true)
    await cache.load(api, 's', 'a', true)

    // Evict 'a' by filling past the 48 MiB markdown cache capacity.
    await cache.load(api, 's', 'b', false)
    await cache.load(api, 's', 'c', false)
    expect(cache.url('a')).toBeUndefined()

    // Reloading the same revision after capacity eviction must NOT grant another auto-retry.
    const reloaded = await cache.load(api, 's', 'a', false)
    expect(cache.decodeFailed('a', reloaded, true)).toBe(false)
    expect(cache.error('a')).toBe('preview_unavailable')

    // Only an explicit drop (binding/revision change) resets autoRetried.
    cache.drop('a')
    const fresh = await cache.load(api, 's', 'a', false)
    expect(cache.decodeFailed('a', fresh, true)).toBe(true)
  })
})
