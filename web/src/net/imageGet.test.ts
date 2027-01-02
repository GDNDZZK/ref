import { afterEach, describe, expect, it, vi } from 'vitest'
import { ImagePreviews, localImageReader } from '../model/imagePreviews.ts'
import { RefApi } from './api.ts'
import { RefError } from './connection.ts'
import type { RefConnection } from './connection.ts'
import {
  abortImageBindings,
  acceptDirectImage,
  acceptLink,
  localImageBlob,
  logoutImageSession,
  readImageBlob,
  type ImageLink,
} from './imageGet.ts'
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
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

const PNG_BYTES = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01])
const JPEG_BYTES = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10])
const GIF_BYTES = new Uint8Array([0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00])
const WEBP_BYTES = new Uint8Array([0x52, 0x49, 0x46, 0x46, 0x04, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50])

function imageHeaders(length: number, mime = 'image/png'): Record<string, string> {
  return { 'content-type': mime, 'content-length': String(length) }
}

function streamResponse(
  chunks: readonly unknown[],
  headers: Record<string, string>,
  status = 200,
): { status: number; headers: Headers; body: ReadableStream<Uint8Array> } {
  let index = 0
  const body = new ReadableStream<Uint8Array>({
    pull(controller) {
      if (index >= chunks.length) {
        controller.close()
        return
      }
      controller.enqueue(chunks[index++] as Uint8Array)
    },
  })
  return { status, headers: new Headers(headers), body }
}

async function readBlobBytes(blob: Blob): Promise<Uint8Array> {
  return new Uint8Array(await blob.arrayBuffer())
}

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

  it('reads bridge original bytes with strict fetch options and validates all four formats', async () => {
    const cases: readonly [string, Uint8Array][] = [
      ['image/png', PNG_BYTES],
      ['image/jpeg', JPEG_BYTES],
      ['image/gif', GIF_BYTES],
      ['image/webp', WEBP_BYTES],
    ]
    for (const [mime, payload] of cases) {
      const link: ImageLink = { url: base + 'a'.repeat(64), mime, size: payload.byteLength, stable: true }
      const fetch = vi.fn().mockResolvedValueOnce(
        streamResponse([payload.subarray(0, 4), payload.subarray(4)], {
          'content-type': mime,
          'content-length': String(payload.byteLength),
        }),
      )
      vi.stubGlobal('fetch', fetch)

      const controller = new AbortController()
      const blob = await readImageBlob(link, controller.signal)
      expect(blob.type).toBe(mime)
      expect(blob.size).toBe(payload.byteLength)
      expect(await readBlobBytes(blob)).toEqual(payload)
      expect(fetch).toHaveBeenCalledOnce()
      expect(fetch).toHaveBeenCalledWith(link.url, {
        method: 'GET',
        mode: 'same-origin',
        credentials: 'same-origin',
        redirect: 'error',
        cache: 'no-store',
        headers: { 'X-Ref-Image-Export': '1' },
        signal: expect.any(AbortSignal),
      })
    }

    // Fallback when a mock response exposes arrayBuffer() without a ReadableStream body.
    const fallbackLink: ImageLink = { url: base + 'b'.repeat(64), mime: 'image/png', size: PNG_BYTES.length }
    const fetchFallback = vi.fn().mockResolvedValueOnce({
      status: 200,
      headers: new Headers({ 'content-type': 'image/png', 'content-length': String(PNG_BYTES.length) }),
      arrayBuffer: async () => PNG_BYTES.slice().buffer,
    })
    vi.stubGlobal('fetch', fetchFallback)
    const fallbackBlob = await readImageBlob(fallbackLink, new AbortController().signal)
    expect(await readBlobBytes(fallbackBlob)).toEqual(PNG_BYTES)
  })

  it('returns the exact direct blob without fetch and respects cancellation', async () => {
    const fetch = vi.fn()
    vi.stubGlobal('fetch', fetch)
    const link = acceptDirectImage({ mime: 'image/png', data: 'iVBORw0KGgo=' })
    expect(link.blob).toBeInstanceOf(Blob)

    const blob = await readImageBlob(link, new AbortController().signal)
    expect(blob).toBe(link.blob)
    expect(fetch).not.toHaveBeenCalled()

    const aborted = new AbortController()
    aborted.abort()
    await expect(readImageBlob(link, aborted.signal)).rejects.toMatchObject({ name: 'AbortError' })

    // A bare blob: URL without an attached Blob must never be fetched.
    const bareBlobLink: ImageLink = { url: link.url, mime: 'image/png', size: link.size }
    const sig = new AbortController().signal
    await expect(readImageBlob(bareBlobLink, sig)).rejects.toMatchObject({ code: 'preview_unavailable' })
    expect(fetch).not.toHaveBeenCalled()
    link.revoke?.()
  })

  it('rejects bad URLs, status, MIME, signatures, lengths, over-limit, and leaks no URL', async () => {
    const secretUrl = `${base}${'e'.repeat(64)}`
    const fetch = vi.fn()
    vi.stubGlobal('fetch', fetch)
    const signal = new AbortController().signal

    for (const badUrl of [
      'https://evil.example/api/image/v1/' + 'a'.repeat(64),
      `${base}${'a'.repeat(64)}?x=1`,
      `${base}bind`,
      `${base}${'A'.repeat(64)}`,
      'data:image/png;base64,iVBORw0KGgo=',
    ]) {
      const link: ImageLink = { url: badUrl, mime: 'image/png', size: PNG_BYTES.length }
      const error = await readImageBlob(link, signal).catch((e: unknown) => e)
      expect(error).toBeInstanceOf(RefError)
      expect(error).toMatchObject({ code: 'preview_unavailable' })
      expect((error as Error).message).not.toContain(badUrl)
    }
    expect(fetch).not.toHaveBeenCalled()

    // Over-limit link.size is rejected before fetching.
    const hugeLink: ImageLink = { url: secretUrl, mime: 'image/png', size: 48 * 1024 * 1024 + 1 }
    await expect(readImageBlob(hugeLink, signal)).rejects.toMatchObject({ code: 'preview_limit' })
    expect(fetch).not.toHaveBeenCalled()

    const link: ImageLink = { url: secretUrl, mime: 'image/png', size: PNG_BYTES.length }

    // Non-200 status and network error never echo the URL or raw error.
    fetch.mockResolvedValueOnce({ status: 404, headers: new Headers() })
    const notFound = await readImageBlob(link, signal).catch((e: unknown) => e)
    expect(notFound).toBeInstanceOf(RefError)
    expect(notFound).toMatchObject({ code: 'preview_unavailable' })
    expect((notFound as Error).message).not.toContain(secretUrl)

    fetch.mockRejectedValueOnce(new TypeError(`network failed for ${secretUrl}`))
    const netErr = await readImageBlob(link, signal).catch((e: unknown) => e)
    expect(netErr).toBeInstanceOf(RefError)
    expect(netErr).toMatchObject({ code: 'preview_unavailable' })
    expect((netErr as Error).message).not.toContain(secretUrl)

    // MIME mismatch and missing Content-Type fail with preview_invalid_image.
    fetch.mockResolvedValueOnce(streamResponse([PNG_BYTES], imageHeaders(PNG_BYTES.length, 'image/jpeg')))
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_invalid_image' })

    fetch.mockResolvedValueOnce(streamResponse([PNG_BYTES], {}))
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_invalid_image' })

    // Bad magic bytes for declared MIME fail with preview_invalid_image.
    const fakePng = new Uint8Array(PNG_BYTES.length)
    fakePng.set(JPEG_BYTES)
    fetch.mockResolvedValueOnce(streamResponse([fakePng], imageHeaders(fakePng.length)))
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_invalid_image' })

    // Over-limit Content-Length fails with preview_limit.
    fetch.mockResolvedValueOnce(streamResponse([PNG_BYTES], imageHeaders(48 * 1024 * 1024 + 1)))
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_limit' })

    // Length mismatch (header, truncated stream, oversized stream, or non-Uint8Array chunk).
    fetch.mockResolvedValueOnce(streamResponse([PNG_BYTES], imageHeaders(PNG_BYTES.length + 1)))
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_unavailable' })

    fetch.mockResolvedValueOnce(streamResponse([PNG_BYTES.subarray(0, 4)], { 'content-type': 'image/png' }))
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_unavailable' })

    fetch.mockResolvedValueOnce(
      streamResponse([PNG_BYTES, new Uint8Array([1])], { 'content-type': 'image/png' }),
    )
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_unavailable' })

    fetch.mockResolvedValueOnce(streamResponse(['not-bytes'], { 'content-type': 'image/png' }))
    await expect(readImageBlob(link, signal)).rejects.toMatchObject({ code: 'preview_unavailable' })
  })

  it('distinguishes caller abort from 10s export timeout and cleans up listeners', async () => {
    const link: ImageLink = { url: base + '1'.repeat(64), mime: 'image/png', size: PNG_BYTES.length }

    // Caller abort propagates AbortError and aborts the fetch signal.
    let fetchSignal: AbortSignal | undefined
    const fetch = vi.fn().mockImplementationOnce(
      (_input: unknown, init?: RequestInit) =>
        new Promise((_resolve, reject) => {
          fetchSignal = init?.signal ?? undefined
          fetchSignal?.addEventListener('abort', () => reject(fetchSignal?.reason), { once: true })
        }),
    )
    vi.stubGlobal('fetch', fetch)
    const caller = new AbortController()
    const pendingAbort = readImageBlob(link, caller.signal)
    await vi.waitFor(() => expect(fetchSignal).toBeDefined())
    caller.abort()
    expect(fetchSignal?.aborted).toBe(true)
    const abortErr = await pendingAbort.catch((e: unknown) => e)
    expect(abortErr).not.toBeInstanceOf(RefError)
    expect(abortErr).toMatchObject({ name: 'AbortError' })

    // 10s timeout rejects with preview_timeout while caller signal remains non-aborted.
    vi.useFakeTimers()
    let timeoutSignal: AbortSignal | undefined
    fetch.mockImplementationOnce(
      (_input: unknown, init?: RequestInit) =>
        new Promise(() => {
          timeoutSignal = init?.signal ?? undefined
        }),
    )
    const liveCaller = new AbortController()
    const pendingTimeout = readImageBlob(link, liveCaller.signal)
    const settled = expect(pendingTimeout).rejects.toMatchObject({ code: 'preview_timeout' })
    await vi.advanceTimersByTimeAsync(10_000)
    await settled
    expect(timeoutSignal?.aborted).toBe(true)
    expect(liveCaller.signal.aborted).toBe(false)
  })

  it('decodes localImageBlob without creating URLs and captures values in localImageReader', async () => {
    const createUrl = vi.spyOn(URL, 'createObjectURL')
    const blob = localImageBlob('image/png', 'iVBORw0KGgo=')
    expect(blob).toBeInstanceOf(Blob)
    expect(blob.type).toBe('image/png')
    expect(blob.size).toBe(8)
    expect(createUrl).not.toHaveBeenCalled()

    expect(() => localImageBlob('image/svg+xml', 'iVBORw0KGgo=')).toThrow('Invalid image')
    expect(() => localImageBlob('image/png', '')).toThrow('Image unavailable')
    expect(() => localImageBlob('image/png', '!!!')).toThrow('Image unavailable')

    // Oversized base64 string is rejected before calling atob().
    const atobSpy = vi.spyOn(globalThis, 'atob')
    const oversized = 'A'.repeat(64 * 1024 * 1024 + 4)
    expect(() => localImageBlob('image/png', oversized)).toThrow('Image too large')
    expect(atobSpy).not.toHaveBeenCalled()

    // localImageReader captures mime/data at creation time and checks abort on read.
    const source = { mime: 'image/png', data: 'iVBORw0KGgo=' }
    const read = localImageReader(source)
    source.mime = 'image/svg+xml'
    source.data = '!!!'

    const readBlob = await read(new AbortController().signal)
    expect(readBlob.type).toBe('image/png')
    expect(readBlob.size).toBe(8)

    const aborted = new AbortController()
    aborted.abort()
    await expect(read(aborted.signal)).rejects.toMatchObject({ name: 'AbortError' })
  })

  it('reads exact cached originals in ImagePreviews and rejects stale or replaced links', async () => {
    const { api, fetch, connection } = setup()
    const descriptor = { ...image, mime: 'image/png', size: PNG_BYTES.length }
    connection.request.mockResolvedValue({ image: descriptor })

    const cache = new ImagePreviews('stored')
    const url = await cache.load(api, 's', 'a', false)

    // Missing id or mismatched URL is rejected without fetching.
    const sig = new AbortController().signal
    await expect(cache.readOriginal('missing', url, sig)).rejects.toMatchObject({ code: 'preview_unbound' })
    const otherUrl = `${base}${'9'.repeat(64)}`
    await expect(cache.readOriginal('a', otherUrl, sig)).rejects.toMatchObject({ code: 'preview_unbound' })
    expect(fetch).toHaveBeenCalledOnce() // only the initial bind

    // Valid bridge read returns original bytes.
    fetch.mockResolvedValueOnce(streamResponse([PNG_BYTES], imageHeaders(PNG_BYTES.length)))
    const blob = await cache.readOriginal('a', url, sig)
    expect(await readBlobBytes(blob)).toEqual(PNG_BYTES)

    // Failed export read does not mark the cached preview as failed.
    fetch.mockResolvedValueOnce({ status: 404, headers: new Headers() })
    await expect(cache.readOriginal('a', url, sig)).rejects.toMatchObject({ code: 'preview_unavailable' })
    expect(cache.error('a')).toBeUndefined()
    expect(cache.url('a')).toBe(url)

    // Replacing or dropping the link while readOriginal is in flight rejects with preview_unbound.
    let resolveRead!: (value: unknown) => void
    fetch.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveRead = resolve
        }),
    )
    const inFlight = cache.readOriginal('a', url, sig)
    await vi.waitFor(() => expect(resolveRead).toBeDefined())
    cache.drop('a')
    // Even reloading the exact same URL creates a new ImageLink object, so the stale read must fail.
    const reloaded = await cache.load(api, 's', 'a', false)
    expect(reloaded).toBe(url)
    resolveRead(streamResponse([PNG_BYTES], imageHeaders(PNG_BYTES.length)))
    await expect(inFlight).rejects.toMatchObject({ code: 'preview_unbound' })

    // Direct mode ImagePreviews.readOriginal returns the exact Blob with zero fetch calls.
    connection.transportInfo = undefined
    connection.request.mockResolvedValue({ image: { mime: 'image/png', data: 'iVBORw0KGgo=' } })
    const directApi = new RefApi(connection as unknown as RefConnection, { direct: true })
    fetch.mockClear()
    const directCache = new ImagePreviews('stored')
    const directUrl = await directCache.load(directApi, 's', 'd', false)
    const directBlob = await directCache.readOriginal('d', directUrl, new AbortController().signal)
    expect(directBlob.type).toBe('image/png')
    expect(directBlob.size).toBe(8)
    expect(fetch).not.toHaveBeenCalled()
    directCache.clear()
  })
})
