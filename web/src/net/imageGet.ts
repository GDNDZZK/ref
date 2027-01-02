import { RefError } from './connection.ts'
import type { ServerInfo } from './transport.ts'

export interface ImageLink {
  url: string
  mime: string
  size: number
  stable?: boolean
  readonly blob?: Blob
  revoke?: () => void
}

const HEX = /^[0-9a-f]{64}$/
const MIMES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp'])
const MAX_BYTES = 48 * 1024 * 1024
const MAX_BASE64_CHARS = (MAX_BYTES / 3) * 4
const EXPORT_HEADER = 'X-Ref-Image-Export'

const PNG_SIG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
const JPEG_SIG = [0xff, 0xd8, 0xff]
const GIF87_SIG = [0x47, 0x49, 0x46, 0x38, 0x37, 0x61]
const GIF89_SIG = [0x47, 0x49, 0x46, 0x38, 0x39, 0x61]
const RIFF_SIG = [0x52, 0x49, 0x46, 0x46]
const WEBP_SIG = [0x57, 0x45, 0x42, 0x50]

const BIND_TIMEOUT_MS = 10_000

interface Binding {
  bound: boolean
  pending?: Promise<void>
  controller?: AbortController
}

// The sealed info object is unique to one transport, including across reconnects.
const bindings = new WeakMap<ServerInfo, Binding>()
const activeBindings = new Set<AbortController>()

function unavailable(): RefError {
  return new RefError('Image unavailable', 'preview_unavailable')
}

function invalidImage(): RefError {
  return new RefError('Invalid image', 'preview_invalid_image')
}

function tooLarge(): RefError {
  return new RefError('Image too large', 'preview_limit')
}

function timedOutError(): RefError {
  return new RefError('Image timed out', 'preview_timeout')
}

function abortReason(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException('Aborted', 'AbortError')
}

function base(): string {
  const { origin, protocol, host } = location
  if ((protocol !== 'http:' && protocol !== 'https:') || !host || origin !== `${protocol}//${host}`) {
    throw unavailable()
  }
  return `${origin}/api/image/v1/`
}

async function postBinding(code: string, controller: AbortController): Promise<void> {
  const timer = setTimeout(() => controller.abort(), BIND_TIMEOUT_MS)
  activeBindings.add(controller)
  try {
    const response = await fetch(`${base()}bind`, {
      method: 'POST',
      mode: 'same-origin',
      // The page's no-referrer policy would send Origin: null for this same-origin POST.
      referrerPolicy: 'origin',
      credentials: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ bind: code }),
      signal: controller.signal,
    })
    if (!controller.signal.aborted && response.status === 204) return
  } catch {
    // Neither network errors nor response bodies belong in image error messages.
  } finally {
    clearTimeout(timer)
    activeBindings.delete(controller)
  }
  throw unavailable()
}

export function abortImageBindings(info?: ServerInfo): void {
  if (info) {
    const binding = bindings.get(info)
    if (binding) {
      binding.bound = false
      binding.controller?.abort()
    }
    return
  }
  for (const controller of [...activeBindings]) controller.abort()
}

export function logoutImageSession(): void {
  if (typeof fetch !== 'function') return
  let url: string
  try {
    url = `${base()}logout`
  } catch {
    return
  }
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), BIND_TIMEOUT_MS)
  try {
    void Promise.resolve(
      fetch(url, {
        method: 'POST',
        mode: 'same-origin',
        // The page's no-referrer policy would send Origin: null for this same-origin POST.
        referrerPolicy: 'origin',
        credentials: 'same-origin',
        redirect: 'error',
        cache: 'no-store',
        signal: controller.signal,
      }),
    )
      .catch(() => {})
      .finally(() => clearTimeout(timer))
  } catch {
    clearTimeout(timer)
  }
}

async function bind(info: ServerInfo, code: string, retry: boolean): Promise<void> {
  let binding = bindings.get(info)
  if (!binding) {
    binding = { bound: false }
    bindings.set(info, binding)
  }
  if (!retry && binding.bound) return
  if (binding.pending) {
    await binding.pending
    if (!retry && binding.bound) return
  }
  binding.bound = false
  const controller = new AbortController()
  const pending = postBinding(code, controller)
  binding.controller = controller
  binding.pending = pending
  try {
    await pending
    if (controller.signal.aborted) throw unavailable()
    binding.bound = true
  } finally {
    if (binding.pending === pending) binding.pending = undefined
    if (binding.controller === controller) binding.controller = undefined
  }
}

function isHex(value: unknown): value is string {
  return typeof value === 'string' && HEX.test(value)
}

export async function acceptLink(info: ServerInfo, value: unknown, retry: boolean): Promise<ImageLink> {
  if (!value || typeof value !== 'object' || Array.isArray(value) || Object.keys(value).length !== 5) {
    throw unavailable()
  }
  const { object, mime, size, bind: code, stable } = value as Record<string, unknown>
  if (!isHex(object) || !isHex(code) || typeof stable !== 'boolean') throw unavailable()
  if (typeof mime !== 'string' || !MIMES.has(mime)) {
    throw new RefError('Invalid image', 'preview_invalid_image')
  }
  if (typeof size !== 'number' || !Number.isSafeInteger(size) || size <= 0) throw unavailable()
  if (size > MAX_BYTES) throw new RefError('Image too large', 'preview_limit')
  await bind(info, code, retry)
  return { url: base() + object, mime, size, stable }
}

export function localImageBlob(mime: string, data: string): Blob {
  if (typeof mime !== 'string' || !MIMES.has(mime)) throw invalidImage()
  if (typeof data !== 'string' || data.length === 0) throw unavailable()
  if (data.length > MAX_BASE64_CHARS) throw tooLarge()
  let binary: string
  try {
    binary = atob(data)
  } catch {
    throw unavailable()
  }
  const size = binary.length
  if (size === 0) throw unavailable()
  if (size > MAX_BYTES) throw tooLarge()
  const bytes = new Uint8Array(size)
  for (let i = 0; i < size; i++) bytes[i] = binary.charCodeAt(i)
  return new Blob([bytes], { type: mime })
}

export function acceptDirectImage(value: unknown): ImageLink {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw unavailable()
  const { mime, data } = value as Record<string, unknown>
  if (typeof mime !== 'string' || !MIMES.has(mime)) throw invalidImage()
  if (typeof data !== 'string' || data.length === 0) throw unavailable()
  const blob = localImageBlob(mime, data)
  const url = URL.createObjectURL(blob)
  return {
    url,
    mime,
    size: blob.size,
    blob,
    revoke: () => URL.revokeObjectURL(url),
  }
}

function hasPrefix(bytes: Uint8Array, prefix: readonly number[], offset = 0): boolean {
  if (bytes.length < offset + prefix.length) return false
  for (let i = 0; i < prefix.length; i++) {
    if (bytes[offset + i] !== prefix[i]) return false
  }
  return true
}

function matchesSignature(mime: string, bytes: Uint8Array): boolean {
  switch (mime) {
    case 'image/png':
      return hasPrefix(bytes, PNG_SIG)
    case 'image/jpeg':
      return hasPrefix(bytes, JPEG_SIG)
    case 'image/gif':
      return hasPrefix(bytes, GIF89_SIG) || hasPrefix(bytes, GIF87_SIG)
    case 'image/webp':
      return hasPrefix(bytes, RIFF_SIG) && hasPrefix(bytes, WEBP_SIG, 8)
    default:
      return false
  }
}

function toBytes(value: unknown): Uint8Array | undefined {
  if (value instanceof Uint8Array) return value
  if (ArrayBuffer.isView(value) && Object.prototype.toString.call(value) === '[object Uint8Array]') {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
  }
  return undefined
}

function isArrayBuffer(value: unknown): value is ArrayBuffer {
  return value instanceof ArrayBuffer || Object.prototype.toString.call(value) === '[object ArrayBuffer]'
}

function discardBody(response: Response | null | undefined): void {
  if (response?.body && typeof response.body.cancel === 'function') {
    void response.body.cancel().catch(() => {})
  }
}

function raceAbort<T>(promise: Promise<T>, signal: AbortSignal): Promise<T> {
  if (signal.aborted) return Promise.reject(abortReason(signal))
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(abortReason(signal))
    signal.addEventListener('abort', onAbort, { once: true })
    promise.then(
      (value) => {
        signal.removeEventListener('abort', onAbort)
        resolve(value)
      },
      (error: unknown) => {
        signal.removeEventListener('abort', onAbort)
        reject(error)
      },
    )
  })
}

function validateResponseHeaders(response: Response, link: ImageLink): void {
  if (response.status !== 200) throw unavailable()
  const contentType = response.headers?.get('content-type')
  const mediaType = contentType?.split(';', 1)[0]?.trim().toLowerCase()
  if (mediaType !== link.mime) throw invalidImage()
  const declaredLength = response.headers?.get('content-length')
  if (declaredLength === null || declaredLength === undefined) return
  const trimmed = declaredLength.trim()
  if (!/^\d+$/.test(trimmed)) throw unavailable()
  const parsed = Number(trimmed)
  if (!Number.isSafeInteger(parsed)) throw unavailable()
  if (parsed > MAX_BYTES) throw tooLarge()
  if (parsed !== link.size) throw unavailable()
}

async function readStreamBytes(
  body: ReadableStream<Uint8Array>,
  expectedSize: number,
  controllerSignal: AbortSignal,
  callerSignal: AbortSignal,
  isTimedOut: () => boolean,
): Promise<Uint8Array<ArrayBuffer>> {
  const reader = body.getReader()
  const cancelReader = () => {
    void reader.cancel().catch(() => {})
  }
  controllerSignal.addEventListener('abort', cancelReader, { once: true })
  const chunks: Uint8Array[] = []
  let total = 0
  try {
    for (;;) {
      if (callerSignal.aborted) throw abortReason(callerSignal)
      if (isTimedOut()) throw timedOutError()
      const { done, value } = await raceAbort(reader.read(), controllerSignal)
      if (callerSignal.aborted) throw abortReason(callerSignal)
      if (isTimedOut()) throw timedOutError()
      if (done) break
      const chunk = toBytes(value)
      if (!chunk) {
        cancelReader()
        throw unavailable()
      }
      const next = total + chunk.byteLength
      if (next > MAX_BYTES) {
        cancelReader()
        throw tooLarge()
      }
      if (next > expectedSize) {
        cancelReader()
        throw unavailable()
      }
      chunks.push(chunk)
      total = next
    }
  } finally {
    controllerSignal.removeEventListener('abort', cancelReader)
    try {
      reader.releaseLock()
    } catch {
      // Older stream implementations may refuse releaseLock while settling.
    }
  }
  if (total !== expectedSize) throw unavailable()
  const output = new Uint8Array(new ArrayBuffer(expectedSize))
  let offset = 0
  for (const chunk of chunks) {
    output.set(chunk, offset)
    offset += chunk.byteLength
  }
  return output
}

async function readResponseBytes(
  response: Response,
  expectedSize: number,
  controllerSignal: AbortSignal,
  callerSignal: AbortSignal,
  isTimedOut: () => boolean,
): Promise<Uint8Array<ArrayBuffer>> {
  const body = response.body
  if (body && typeof body.getReader === 'function') {
    return readStreamBytes(body, expectedSize, controllerSignal, callerSignal, isTimedOut)
  }
  if (typeof response.arrayBuffer !== 'function') throw unavailable()
  const buffer = await raceAbort(response.arrayBuffer(), controllerSignal)
  if (callerSignal.aborted) throw abortReason(callerSignal)
  if (isTimedOut()) throw timedOutError()
  if (!isArrayBuffer(buffer)) throw unavailable()
  if (buffer.byteLength > MAX_BYTES) throw tooLarge()
  if (buffer.byteLength !== expectedSize) throw unavailable()
  const output = new Uint8Array(new ArrayBuffer(expectedSize))
  output.set(new Uint8Array(buffer))
  return output
}

export async function readImageBlob(link: ImageLink, signal: AbortSignal): Promise<Blob> {
  if (signal.aborted) throw abortReason(signal)
  if (!MIMES.has(link.mime)) throw invalidImage()
  if (!Number.isSafeInteger(link.size) || link.size <= 0) throw unavailable()
  if (link.size > MAX_BYTES) throw tooLarge()

  if (link.blob !== undefined) {
    if (link.blob.size > MAX_BYTES) throw tooLarge()
    if (link.blob.size <= 0 || link.blob.size !== link.size) throw unavailable()
    if (link.blob.type !== link.mime) throw invalidImage()
    return link.blob
  }

  const prefix = base()
  if (!link.url.startsWith(prefix) || !isHex(link.url.slice(prefix.length))) throw unavailable()
  if (typeof fetch !== 'function') throw unavailable()

  const controller = new AbortController()
  let timedOut = false
  const onAbort = () => controller.abort(abortReason(signal))
  signal.addEventListener('abort', onAbort, { once: true })
  const timer = setTimeout(() => {
    timedOut = true
    controller.abort()
  }, BIND_TIMEOUT_MS)

  try {
    const response = await raceAbort(
      Promise.resolve(
        fetch(link.url, {
          method: 'GET',
          mode: 'same-origin',
          credentials: 'same-origin',
          redirect: 'error',
          cache: 'no-store',
          headers: { [EXPORT_HEADER]: '1' },
          signal: controller.signal,
        }),
      ),
      controller.signal,
    )
    if (signal.aborted) {
      discardBody(response)
      throw abortReason(signal)
    }
    if (timedOut) {
      discardBody(response)
      throw timedOutError()
    }
    try {
      validateResponseHeaders(response, link)
    } catch (error) {
      discardBody(response)
      throw error
    }
    const bytes = await readResponseBytes(response, link.size, controller.signal, signal, () => timedOut)
    if (!matchesSignature(link.mime, bytes)) throw invalidImage()
    return new Blob([bytes], { type: link.mime })
  } catch (error) {
    if (signal.aborted) throw abortReason(signal)
    if (timedOut) throw timedOutError()
    if (error instanceof RefError) throw error
    throw unavailable()
  } finally {
    clearTimeout(timer)
    signal.removeEventListener('abort', onAbort)
  }
}
