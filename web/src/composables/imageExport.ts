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

function resolveDiagramRasterSize(width: number, height: number): { width: number; height: number } {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    throw new ImageExportError('failed')
  }
  const maxDim = Math.max(width, height)
  if (maxDim > MAX_DIAGRAM_DIM) throw new ImageExportError('limit')

  const scale = Math.min(DIAGRAM_EXPORT_SCALE, MAX_DIAGRAM_DIM / maxDim)
  const targetW = Math.round(width * scale)
  const targetH = Math.round(height * scale)
  if (
    !Number.isFinite(targetW) ||
    !Number.isFinite(targetH) ||
    targetW < 1 ||
    targetH < 1 ||
    targetW > MAX_DIAGRAM_DIM ||
    targetH > MAX_DIAGRAM_DIM ||
    targetW * targetH > MAX_BITMAP_PIXELS
  ) {
    throw new ImageExportError('limit')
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
    canvas.width = targetW
    canvas.height = targetH
    const ctx = canvas.getContext('2d')
    if (!ctx) throw new ImageExportError('failed')
    if (options) {
      ctx.fillStyle = options.background || '#ffffff'
      ctx.fillRect(0, 0, targetW, targetH)
    }
    try {
      ctx.drawImage(img, 0, 0, targetW, targetH)
    } catch {
      throw new ImageExportError('failed')
    }
    return await canvasToPngBlob(canvas, signal)
  } finally {
    URL.revokeObjectURL(tempUrl)
    if (canvas) {
      canvas.width = 0
      canvas.height = 0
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

async function copyImage(image: ExportImage, signal: AbortSignal): Promise<void> {
  if (signal.aborted) throw abortError(signal)
  if (!globalThis.isSecureContext) throw new ImageExportError('insecure')
  const clipboard = globalThis.navigator?.clipboard
  const ClipboardItemCtor = globalThis.ClipboardItem
  if (!clipboard || typeof clipboard.write !== 'function' || typeof ClipboardItemCtor !== 'function') {
    throw new ImageExportError('insecure')
  }

  let blobFailure: unknown
  let hasBlobFailure = false
  const blobPromise = pngBlob(image, signal).catch((error: unknown) => {
    blobFailure = error
    hasBlobFailure = true
    throw error
  })
  // Attach a handler so synchronous ClipboardItem rejection cannot leave an unhandled promise rejection.
  blobPromise.catch(() => {})

  let item: ClipboardItem
  try {
    item = new ClipboardItemCtor({ 'image/png': blobPromise })
  } catch (error) {
    if (error instanceof TypeError) {
      let resolvedBlob: Blob
      try {
        resolvedBlob = await blobPromise
      } catch (readError) {
        throw normalizeExportError(readError, signal)
      }
      if (signal.aborted) throw abortError(signal)
      const activation = (globalThis.navigator as Navigator & { userActivation?: { isActive?: boolean } })
        ?.userActivation
      if (activation && activation.isActive === false) {
        throw new ImageExportError('denied')
      }
      try {
        const fallbackItem = new ClipboardItemCtor({ 'image/png': resolvedBlob })
        await clipboard.write([fallbackItem])
        return
      } catch (fallbackError) {
        if (signal.aborted) throw abortError(signal)
        if (isClipboardDeniedError(fallbackError)) throw new ImageExportError('denied')
        throw new ImageExportError('failed')
      }
    }
    if (isClipboardDeniedError(error)) throw new ImageExportError('denied')
    throw new ImageExportError('failed')
  }

  try {
    await clipboard.write([item])
  } catch (error) {
    if (signal.aborted) throw abortError(signal)
    if (hasBlobFailure) throw normalizeExportError(blobFailure, signal)
    if (isClipboardDeniedError(error)) throw new ImageExportError('denied')
    throw new ImageExportError('failed')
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
