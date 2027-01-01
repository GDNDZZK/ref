import { afterEach, describe, expect, it, vi } from 'vitest'
import { ImagePreviews } from '../model/imagePreviews.ts'
import { RefApi } from './api.ts'
import { RefError } from './connection.ts'
import type { RefConnection } from './connection.ts'
import { acceptDirectImage, acceptLink } from './imageGet.ts'
import type { ServerInfo } from './transport.ts'

const image = {
  scope: 'a'.repeat(64),
  object: 'b'.repeat(64),
  bind: 'c'.repeat(64),
  mime: 'image/jpeg',
  size: 1024,
  ttl_ms: 30_000,
}
const base = `${location.origin}/api/image/v1/${image.scope}/`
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
  it('shares a bind across objects, returns only links and renews conservatively', async () => {
    const now = vi.spyOn(performance, 'now').mockReturnValue(0)
    const { api, fetch, connection } = setup()
    const other = { ...image, object: 'd'.repeat(64), bind: 'e'.repeat(64) }
    connection.request.mockResolvedValueOnce({ image }).mockResolvedValueOnce({ image: other })
    const [a, b] = await Promise.all([api.getImage('s', 'a'), api.getImage('t', 'b')])
    expect(a).toEqual({ url: base + image.object, mime: image.mime, size: 1024, expiresAt: 29_000 })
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
    now.mockReturnValue(79_999)
    await api.getImage('s', 'a')
    expect(fetch).toHaveBeenCalledOnce()
    now.mockReturnValue(80_001)
    await api.getImage('s', 'a')
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(fetch).toHaveBeenLastCalledWith(`${base}bind`, binding)
    await api.getImage('s', 'a', true)
    expect(connection.request).toHaveBeenLastCalledWith({
      op: 'get_image',
      session_id: 's',
      image_id: 'a',
      web_retry: true,
    })
    expect(fetch).toHaveBeenCalledTimes(3)
    expect(fetch).toHaveBeenLastCalledWith(`${base}bind`, binding)

    connection.transportInfo = info()
    connection.request.mockClear()
    fetch.mockClear()
    const sameObject = { ...image, bind: 'f'.repeat(64) }
    connection.request.mockResolvedValueOnce({ image }).mockResolvedValueOnce({ image: sameObject })
    const [first, second] = await Promise.all([api.getImage('s', 'a'), api.getImage('t', 'a')])
    expect(connection.request.mock.calls).toEqual([
      [{ op: 'get_image', session_id: 's', image_id: 'a' }],
      [{ op: 'get_image', session_id: 't', image_id: 'a' }],
    ])
    expect(first.url === base + image.object).toBe(true)
    expect(second.url === first.url).toBe(true)
    expect(fetch).toHaveBeenCalledOnce()
    expect(fetch).toHaveBeenLastCalledWith(`${base}bind`, binding)
  })

  it('does not send a get_image through a direct, legacy or closed transport', async () => {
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

  it('rejects legacy bytes, URL overrides, invalid descriptors and scope changes', async () => {
    const { fetch } = setup()
    const transport = info()
    const accept = (value: unknown) => acceptLink(transport, value, performance.now(), false)
    for (const value of [
      null,
      { mime: 'image/png', data: 'AAAA' },
      { ...image, data: 'AAAA' },
      { ...image, url: 'https://example.org/x' },
      { ...image, object: '../x' },
      { ...image, scope: 'A'.repeat(64) },
      { ...image, bind: 'a'.repeat(63) },
      { ...image, mime: 'image/svg+xml' },
      { ...image, size: 0 },
      { ...image, size: 1.5 },
      { ...image, size: 48 * 1024 * 1024 + 1 },
      { ...image, ttl_ms: 30_001 },
      { ...image, ttl_ms: -1 },
      { ...image, ttl_ms: 1 },
    ]) {
      await expect(accept(value)).rejects.toBeInstanceOf(RefError)
    }
    expect(fetch).not.toHaveBeenCalled()
    await accept(image)
    await expect(accept({ ...image, scope: 'd'.repeat(64) })).rejects.toThrow()
    expect(fetch).toHaveBeenCalledOnce()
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

  it('does not fall back if the browser silently blocks the HttpOnly cookie', async () => {
    const { api, connection, fetch } = setup()
    const cache = new ImagePreviews('stored')
    const load = (retry = false) => cache.load(api, 's', 'a', retry)
    const url = await load()
    // A 204 cannot tell JS whether Set-Cookie worked. Only the native img error is visible.
    cache.decodeFailed('a', url)
    await expect(load()).rejects.toMatchObject({ code: 'preview_unavailable' })
    expect(connection.request).toHaveBeenCalledOnce()
    expect(fetch).toHaveBeenCalledOnce()
    const fresh = { ...image, object: 'd'.repeat(64), bind: 'e'.repeat(64) }
    connection.request.mockResolvedValueOnce({ image: fresh })
    expect(await load(true)).toBe(base + fresh.object)
    expect(fetch).toHaveBeenCalledTimes(2)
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

  it('starts the lease when the RPC reply arrives and still deducts binding latency', async () => {
    const now = vi.spyOn(performance, 'now').mockReturnValue(0)
    const { api, fetch, connection } = setup()
    connection.request.mockImplementationOnce(async () => {
      now.mockReturnValue(40_000)
      return { image }
    })
    const delayed = await api.getImage('s', 'a')
    expect(delayed).toEqual({ url: base + image.object, mime: image.mime, size: 1024, expiresAt: 69_000 })
    expect(fetch).toHaveBeenCalledOnce()

    fetch.mockImplementationOnce(async () => {
      now.mockReturnValue(70_000)
      return { status: 204 }
    })
    await expect(api.getImage('s', 'a', true)).rejects.toMatchObject({ code: 'preview_unavailable' })
    expect(fetch).toHaveBeenCalledTimes(2)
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
    expect(link.expiresAt).toBe(Number.POSITIVE_INFINITY)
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
})
