// Platform-level image and diagram export: clipboard PNG copy and safe Blob download.
// Does not read stores or component DOM; callers supply bound readers and sanitized vector descriptors.

import { safeMermaidExport } from '../mermaid/render.ts'
import { RefError } from '../net/connection.ts'

export type ExportImage =
  | { kind: 'bitmap'; name?: string; read: (signal: AbortSignal) => Promise<Blob> }
  | { kind: 'svg' | 'mermaid'; svg: string; width: number; height: number; background: string }

export type ImageAction = 'copy' | 'original' | 'png' | 'svg'

export type ImageExportErrorCode = 'insecure' | 'denied' | 'expired' | 'limit' | 'failed'

export class ImageExportError extends Error {
  readonly code: ImageExportErrorCode

  constructor(code: ImageExportErrorCode, message?: string) {
    super(message ?? code)
    this.name = 'ImageExportError'
    this.code = code
  }
}

const DIAGRAM_EXPORT_SCALE = 2
const MAX_DIAGRAM_DIM = 4096
const MAX_BITMAP_PIXELS = 32_000_000
const JPEG_HEADER_SCAN_BYTES = 256 * 1024
const MAX_STEM_LENGTH = 64

const MIME_EXTENSIONS: Readonly<Record<string, string>> = {
  'image/png': 'png',
  'image/jpeg': 'jpg',
  'image/gif': 'gif',
  'image/webp': 'webp',
}

const RE_SCHEME = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//
const RE_IMAGE_TOKEN = /^\[Image \d+\]$/i
const RE_RESERVED_DEVICE = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?$/i
const RE_TRAILING_EXT = /\.[a-zA-Z0-9]{1,10}$/

function stripUnsafeFilenameChars(value: string): string {
  let out = ''
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i)
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) continue
    const ch = value[i]!
    if ('<>:"/\\|?*'.includes(ch)) continue
    out += ch
  }
  return out
}

function abortError(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException('Aborted', 'AbortError')
}

export function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === 'AbortError'
}

export function exportImageErrorCode(error: unknown): ImageExportErrorCode {
  if (error instanceof ImageExportError) return error.code
  if (error instanceof RefError) {
    if (
      error.code === 'preview_unbound' ||
      error.code === 'attachment_missing' ||
      error.code === 'image_bridge_required' ||
      error.code === 'preview_permission'
    ) {
      return 'expired'
    }
    if (error.code === 'preview_limit') return 'limit'
    return 'failed'
  }
  return 'failed'
}

function normalizeExportError(error: unknown, signal: AbortSignal): unknown {
  if (signal.aborted) return abortError(signal)
  if (isAbortError(error) || error instanceof ImageExportError) return error
  return new ImageExportError(exportImageErrorCode(error))
}

function normalizedMime(raw: string): string {
  return raw.split(';', 1)[0]?.trim().toLowerCase() ?? ''
}

function extensionForMime(mime: string): string | undefined {
  return MIME_EXTENSIONS[normalizedMime(mime)]
}

function sanitizeBasenameStem(raw: string | undefined): string {
  if (!raw || typeof raw !== 'string') return 'image'
  const trimmed = raw.trim()
  if (trimmed === '' || trimmed.includes('?') || trimmed.includes('#')) return 'image'
  if (RE_SCHEME.test(trimmed) || RE_IMAGE_TOKEN.test(trimmed)) return 'image'

  const slashIdx = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'))
  const leaf = slashIdx >= 0 ? trimmed.slice(slashIdx + 1) : trimmed
  let stem = stripUnsafeFilenameChars(leaf).replace(/^[\s.]+|[\s.]+$/g, '')
  if (stem === '' || stem === '.' || stem === '..') return 'image'

  const extMatch = RE_TRAILING_EXT.exec(stem)
  if (extMatch && extMatch.index > 0) {
    stem = stem.slice(0, extMatch.index).replace(/[\s.]+$/g, '')
  }
  if (stem === '' || stem === '.' || stem === '..' || RE_RESERVED_DEVICE.test(stem)) return 'image'

  if (stem.length > MAX_STEM_LENGTH) {
    stem = stem.slice(0, MAX_STEM_LENGTH).replace(/[\s.]+$/g, '')
  }
  if (stem === '' || RE_RESERVED_DEVICE.test(stem)) return 'image'
  return stem
}

function bitmapFileName(name: string | undefined, mime: string): string {
  const ext = extensionForMime(mime)
  if (!ext) throw new ImageExportError('failed')
  return `${sanitizeBasenameStem(name)}.${ext}`
}

function resolveSafeDiagramSvg(image: Extract<ExportImage, { kind: 'svg' | 'mermaid' }>): string {
  if (image.kind === 'mermaid') {
    const safe = safeMermaidExport(image.svg)
    if (!safe) throw new ImageExportError('failed')
    return safe
  }
  const trimmed = image.svg.trim()
  if (trimmed === '' || !trimmed.includes('<svg')) throw new ImageExportError('failed')
  return image.svg
}

type ImageSize = { width: number; height: number }

function u16be(bytes: Uint8Array, offset: number): number {
  return (bytes[offset]! << 8) | bytes[offset + 1]!
}

function u16le(bytes: Uint8Array, offset: number): number {
  return bytes[offset]! | (bytes[offset + 1]! << 8)
}

function u24le(bytes: Uint8Array, offset: number): number {
  return bytes[offset]! | (bytes[offset + 1]! << 8) | (bytes[offset + 2]! << 16)
}

function u32be(bytes: Uint8Array, offset: number): number {
  const high = (bytes[offset]! << 24) | (bytes[offset + 1]! << 16)
  const low = (bytes[offset + 2]! << 8) | bytes[offset + 3]!
  return (high | low) >>> 0
}

function u32le(bytes: Uint8Array, offset: number): number {
  const low = bytes[offset]! | (bytes[offset + 1]! << 8)
  const high = (bytes[offset + 2]! << 16) | (bytes[offset + 3]! << 24)
  return (low | high) >>> 0
}

function hasBytes(bytes: Uint8Array, expected: readonly number[], offset = 0): boolean {
  if (bytes.length < offset + expected.length) return false
  for (let i = 0; i < expected.length; i += 1) {
    if (bytes[offset + i] !== expected[i]) return false
  }
  return true
}

function parsePngDimensions(bytes: Uint8Array): ImageSize | undefined {
  if (bytes.length < 24) return undefined
  if (!hasBytes(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return undefined
  if (!hasBytes(bytes, [0x49, 0x48, 0x44, 0x52], 12)) return undefined
  return { width: u32be(bytes, 16), height: u32be(bytes, 20) }
}

function parseGifDimensions(bytes: Uint8Array): ImageSize | undefined {
  if (bytes.length < 10) return undefined
  if (!hasBytes(bytes, [0x47, 0x49, 0x46, 0x38])) return undefined
  if ((bytes[4] !== 0x37 && bytes[4] !== 0x39) || bytes[5] !== 0x61) return undefined
  return { width: u16le(bytes, 6), height: u16le(bytes, 8) }
}

function parseWebpDimensions(bytes: Uint8Array): ImageSize | undefined {
  if (bytes.length < 20) return undefined
  if (!hasBytes(bytes, [0x52, 0x49, 0x46, 0x46]) || !hasBytes(bytes, [0x57, 0x45, 0x42, 0x50], 8)) {
    return undefined
  }
  if (hasBytes(bytes, [0x56, 0x50, 0x38, 0x20], 12)) {
    if (bytes.length < 30 || !hasBytes(bytes, [0x9d, 0x01, 0x2a], 23)) return undefined
    return { width: u16le(bytes, 26) & 0x3fff, height: u16le(bytes, 28) & 0x3fff }
  }
  if (hasBytes(bytes, [0x56, 0x50, 0x38, 0x4c], 12)) {
    if (bytes.length < 25 || bytes[20] !== 0x2f) return undefined
    const bits = u32le(bytes, 21)
    return { width: (bits & 0x3fff) + 1, height: ((bits >>> 14) & 0x3fff) + 1 }
  }
  if (hasBytes(bytes, [0x56, 0x50, 0x38, 0x58], 12)) {
    if (bytes.length < 30) return undefined
    return { width: u24le(bytes, 24) + 1, height: u24le(bytes, 27) + 1 }
  }
  return undefined
}

function parseJpegDimensions(bytes: Uint8Array): ImageSize | undefined {
  if (bytes.length < 4 || bytes[0] !== 0xff || bytes[1] !== 0xd8) return undefined
  let offset = 2
  while (offset + 1 < bytes.length) {
    if (bytes[offset] !== 0xff) return undefined
    while (offset < bytes.length && bytes[offset] === 0xff) offset += 1
    if (offset >= bytes.length) return undefined
    const marker = bytes[offset++]!
    if (marker === 0xd9 || marker === 0xda) return undefined
    if (marker === 0x00 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) continue
    if (offset + 2 > bytes.length) return undefined
    const length = u16be(bytes, offset)
    if (length < 2 || offset + length > bytes.length) return undefined
    const isSof = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc
    if (isSof) {
      if (length < 7) return undefined
      return { width: u16be(bytes, offset + 5), height: u16be(bytes, offset + 3) }
    }
    offset += length
  }
  return undefined
}

function parseBitmapDimensions(bytes: Uint8Array, mime: string): ImageSize | undefined {
  let dims: ImageSize | undefined
  switch (mime) {
    case 'image/png':
      dims = parsePngDimensions(bytes)
      break
    case 'image/jpeg':
      dims = parseJpegDimensions(bytes)
      break
    case 'image/gif':
      dims = parseGifDimensions(bytes)
      break
    case 'image/webp':
      dims = parseWebpDimensions(bytes)
      break
    default:
      return undefined
  }
  if (!dims || dims.width <= 0 || dims.height <= 0) return undefined
  return dims
}

async function readBitmapDimensions(blob: Blob, signal: AbortSignal): Promise<ImageSize | undefined> {
  if (signal.aborted) throw abortError(signal)
  const mime = normalizedMime(blob.type)
  const sliceLimit = mime === 'image/jpeg' ? JPEG_HEADER_SCAN_BYTES : 64
  let buffer: ArrayBuffer
  try {
    buffer = await blob.slice(0, Math.min(blob.size, sliceLimit)).arrayBuffer()
  } catch {
    return undefined
  }
  if (signal.aborted) throw abortError(signal)
  return parseBitmapDimensions(new Uint8Array(buffer), mime)
}

function resolveDiagramRasterSize(width: number, height: number): ImageSize {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    throw new ImageExportError('failed')
  }
  const maxDim = Math.max(width, height)
  const scale = Math.min(DIAGRAM_EXPORT_SCALE, MAX_DIAGRAM_DIM / maxDim)
  const targetW = Math.min(MAX_DIAGRAM_DIM, Math.max(1, Math.round(width * scale)))
  const targetH = Math.min(MAX_DIAGRAM_DIM, Math.max(1, Math.round(height * scale)))
  if (!Number.isFinite(targetW) || !Number.isFinite(targetH) || targetW < 1 || targetH < 1) {
    throw new ImageExportError('failed')
  }
  return { width: targetW, height: targetH }
}

function loadImage(url: string, signal: AbortSignal): Promise<HTMLImageElement> {
  if (signal.aborted) return Promise.reject(abortError(signal))
  return new Promise<HTMLImageElement>((resolve, reject) => {
    const img = new Image()
    let settled = false
    const finish = (cb: () => void) => {
      if (settled) return
      settled = true
      signal.removeEventListener('abort', onAbort)
      img.onload = null
      img.onerror = null
      cb()
    }
    const onAbort = () => {
      finish(() => {
        img.src = ''
        reject(abortError(signal))
      })
    }
    signal.addEventListener('abort', onAbort, { once: true })
    img.decoding = 'async'
    if (typeof img.decode === 'function') {
      img.src = url
      void img.decode().then(
        () => finish(() => resolve(img)),
        () => finish(() => reject(new ImageExportError('failed'))),
      )
      return
    }
    img.onload = () => finish(() => resolve(img))
    img.onerror = () => finish(() => reject(new ImageExportError('failed')))
    img.src = url
  })
}

function canvasToPngBlob(canvas: HTMLCanvasElement, signal: AbortSignal): Promise<Blob> {
  if (signal.aborted) return Promise.reject(abortError(signal))
  return new Promise<Blob>((resolve, reject) => {
    let settled = false
    const finish = (cb: () => void) => {
      if (settled) return
      settled = true
      signal.removeEventListener('abort', onAbort)
      cb()
    }
    const onAbort = () => finish(() => reject(abortError(signal)))
    signal.addEventListener('abort', onAbort, { once: true })
    try {
      canvas.toBlob((blob) => {
        finish(() => {
          if (!blob) reject(new ImageExportError('failed'))
          else resolve(blob)
        })
      }, 'image/png')
    } catch {
      finish(() => reject(new ImageExportError('failed')))
    }
  })
}

async function renderToPng(
  blob: Blob,
  signal: AbortSignal,
  options?: { width: number; height: number; background: string },
): Promise<Blob> {
  if (signal.aborted) throw abortError(signal)
  const tempUrl = URL.createObjectURL(blob)
  let canvas: HTMLCanvasElement | undefined
  try {
    const img = await loadImage(tempUrl, signal)
    if (signal.aborted) throw abortError(signal)

    let targetW: number
    let targetH: number
    if (options) {
      targetW = options.width
      targetH = options.height
    } else {
      targetW = img.naturalWidth || img.width
      targetH = img.naturalHeight || img.height
      if (!Number.isFinite(targetW) || !Number.isFinite(targetH) || targetW <= 0 || targetH <= 0) {
        throw new ImageExportError('failed')
      }
      if (targetW * targetH > MAX_BITMAP_PIXELS) {
        throw new ImageExportError('limit')
      }
    }

    canvas = document.createElement('canvas')
    let ctx: CanvasRenderingContext2D | null
    try {
      canvas.width = targetW
      canvas.height = targetH
      ctx = canvas.getContext('2d')
    } catch {
      throw new ImageExportError('failed')
    }
    if (!ctx) throw new ImageExportError('failed')
    try {
      if (options) {
        ctx.fillStyle = options.background || '#ffffff'
        ctx.fillRect(0, 0, targetW, targetH)
      }
      ctx.drawImage(img, 0, 0, targetW, targetH)
    } catch {
      throw new ImageExportError('failed')
    }
    return await canvasToPngBlob(canvas, signal)
  } finally {
    URL.revokeObjectURL(tempUrl)
    if (canvas) {
      try {
        canvas.width = 0
        canvas.height = 0
      } catch {
        // Ignore teardown errors on already-invalidated canvases.
      }
    }
  }
}

async function pngBlob(image: ExportImage, signal: AbortSignal): Promise<Blob> {
  if (signal.aborted) throw abortError(signal)
  if (image.kind === 'bitmap') {
    let sourceBlob: Blob
    try {
      sourceBlob = await image.read(signal)
    } catch (error) {
      throw normalizeExportError(error, signal)
    }
    if (signal.aborted) throw abortError(signal)
    if (!sourceBlob || sourceBlob.size <= 0 || !extensionForMime(sourceBlob.type)) {
      throw new ImageExportError('failed')
    }
    const headerSize = await readBitmapDimensions(sourceBlob, signal)
    if (headerSize && headerSize.width * headerSize.height > MAX_BITMAP_PIXELS) {
      throw new ImageExportError('limit')
    }
    return renderToPng(sourceBlob, signal)
  }

  const safeSvg = resolveSafeDiagramSvg(image)
  const size = resolveDiagramRasterSize(image.width, image.height)
  const svgBlob = new Blob([safeSvg], { type: 'image/svg+xml;charset=utf-8' })
  return renderToPng(svgBlob, signal, {
    width: size.width,
    height: size.height,
    background: image.background,
  })
}

function saveBlob(blob: Blob, name: string): void {
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  let scheduled = false
  try {
    anchor.href = url
    anchor.download = name
    anchor.rel = 'noopener'
    anchor.hidden = true
    document.body.appendChild(anchor)
    anchor.click()
    scheduled = true
    setTimeout(() => URL.revokeObjectURL(url), 0)
  } finally {
    anchor.remove()
    if (!scheduled) URL.revokeObjectURL(url)
  }
}

function isClipboardDeniedError(error: unknown): boolean {
  return error instanceof DOMException && (error.name === 'NotAllowedError' || error.name === 'SecurityError')
}

function isPromiseItemUnsupportedError(error: unknown): boolean {
  if (error instanceof TypeError) return true
  return error instanceof DOMException && (error.name === 'NotSupportedError' || error.name === 'DataError')
}

async function copyImage(image: ExportImage, signal: AbortSignal): Promise<void> {
  if (signal.aborted) throw abortError(signal)
  if (!globalThis.isSecureContext) throw new ImageExportError('insecure')
  const clipboard = globalThis.navigator?.clipboard
  const ClipboardItemCtor = globalThis.ClipboardItem
  if (!clipboard || typeof clipboard.write !== 'function' || typeof ClipboardItemCtor !== 'function') {
    throw new ImageExportError('insecure')
  }

  const blobController = new AbortController()
  const onParentAbort = () => blobController.abort(abortError(signal))
  signal.addEventListener('abort', onParentAbort, { once: true })

  let blobFailure: unknown
  let hasBlobFailure = false
  let resolvedBlob: Blob | undefined
  const blobPromise = pngBlob(image, blobController.signal).then(
    (blob) => {
      resolvedBlob = blob
      return blob
    },
    (error: unknown) => {
      blobFailure = error
      hasBlobFailure = true
      throw error
    },
  )
  // Attach a handler so synchronous or early rejection cannot leave an unhandled promise rejection.
  blobPromise.catch(() => {})

  const hasActiveGesture = (): boolean => {
    const activation = (globalThis.navigator as Navigator & { userActivation?: { isActive?: boolean } })
      ?.userActivation
    return !activation || activation.isActive !== false
  }

  const writeResolvedBlob = async (blob: Blob): Promise<void> => {
    if (signal.aborted) throw abortError(signal)
    if (!hasActiveGesture()) throw new ImageExportError('denied')
    try {
      const fallbackItem = new ClipboardItemCtor({ 'image/png': blob })
      await clipboard.write([fallbackItem])
    } catch (fallbackError) {
      if (signal.aborted) throw abortError(signal)
      if (isClipboardDeniedError(fallbackError)) throw new ImageExportError('denied')
      throw new ImageExportError('failed')
    }
  }

  const writeFallback = async (): Promise<void> => {
    if (resolvedBlob) {
      await writeResolvedBlob(resolvedBlob)
      return
    }
    if (!hasActiveGesture()) {
      blobController.abort()
      throw new ImageExportError('denied')
    }
    let blob: Blob
    try {
      blob = await blobPromise
    } catch (readError) {
      throw normalizeExportError(readError, signal)
    }
    await writeResolvedBlob(blob)
  }

  try {
    let item: ClipboardItem
    try {
      item = new ClipboardItemCtor({ 'image/png': blobPromise })
    } catch (error) {
      if (isPromiseItemUnsupportedError(error)) {
        await writeFallback()
        return
      }
      blobController.abort()
      if (isClipboardDeniedError(error)) throw new ImageExportError('denied')
      throw new ImageExportError('failed')
    }

    try {
      await clipboard.write([item])
    } catch (error) {
      if (signal.aborted) throw abortError(signal)
      if (hasBlobFailure) {
        blobController.abort()
        throw normalizeExportError(blobFailure, signal)
      }
      if (isPromiseItemUnsupportedError(error)) {
        await writeFallback()
        return
      }
      blobController.abort()
      if (isClipboardDeniedError(error)) throw new ImageExportError('denied')
      throw new ImageExportError('failed')
    }
  } finally {
    signal.removeEventListener('abort', onParentAbort)
    blobController.abort()
  }
}

export async function exportImage(
  image: ExportImage,
  action: ImageAction,
  signal: AbortSignal,
): Promise<void> {
  if (signal.aborted) throw abortError(signal)

  if (action === 'copy') {
    return copyImage(image, signal)
  }

  if (action === 'original') {
    if (image.kind !== 'bitmap') throw new ImageExportError('failed')
    let blob: Blob
    try {
      blob = await image.read(signal)
    } catch (error) {
      throw normalizeExportError(error, signal)
    }
    if (signal.aborted) throw abortError(signal)
    if (!blob || blob.size <= 0) throw new ImageExportError('failed')
    const filename = bitmapFileName(image.name, blob.type)
    saveBlob(blob, filename)
    return
  }

  if (action === 'svg') {
    if (image.kind === 'bitmap') throw new ImageExportError('failed')
    const safeSvg = resolveSafeDiagramSvg(image)
    if (signal.aborted) throw abortError(signal)
    saveBlob(new Blob([safeSvg], { type: 'image/svg+xml;charset=utf-8' }), 'diagram.svg')
    return
  }

  if (action === 'png') {
    if (image.kind === 'bitmap') throw new ImageExportError('failed')
    const blob = await pngBlob(image, signal)
    if (signal.aborted) throw abortError(signal)
    saveBlob(blob, 'diagram.png')
    return
  }

  throw new ImageExportError('failed')
}
