import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { RefError } from '../net/connection.ts'
import { exportImage, ImageExportError, type ExportImage } from './imageExport.ts'

const SAMPLE_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 180" width="320" height="180">' +
  '<rect x="10" y="10" width="300" height="160" fill="#325aaf"/></svg>'

interface CanvasSpy {
  widths: number[]
  heights: number[]
  fillStyles: string[]
  fillRects: Array<[number, number, number, number]>
  drawImages: Array<[unknown, number, number, number, number]>
  toBlobReturn: Blob | null
  noContext: boolean
  throwOnDraw: boolean
}

function setupPlatformMocks(options?: {
  naturalWidth?: number
  naturalHeight?: number
  decodeReject?: boolean
  secureContext?: boolean
  clipboardWrite?: ReturnType<typeof vi.fn>
  clipboardItemRejectPromise?: boolean
  userActivationActive?: boolean
}) {
  const createdUrls: Array<{ url: string; blob: Blob }> = []
  const revokedUrls: string[] = []
  const downloads: Array<{ href: string; download: string }> = []
  let urlSeq = 0

  vi.spyOn(URL, 'createObjectURL').mockImplementation((obj: Blob | MediaSource) => {
    urlSeq += 1
    const url = `blob:export-${urlSeq}`
    createdUrls.push({ url, blob: obj as Blob })
    return url
  })
  vi.spyOn(URL, 'revokeObjectURL').mockImplementation((url: string) => {
    revokedUrls.push(url)
  })

  const canvasSpy: CanvasSpy = {
    widths: [],
    heights: [],
    fillStyles: [],
    fillRects: [],
    drawImages: [],
    toBlobReturn: new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: 'image/png' }),
    noContext: false,
    throwOnDraw: false,
  }

  const origCreateElement = document.createElement.bind(document)
  vi.spyOn(document, 'createElement').mockImplementation((tagName: string) => {
    const el = origCreateElement(tagName)
    if (tagName.toLowerCase() === 'a') {
      const anchor = el as HTMLAnchorElement
      vi.spyOn(anchor, 'click').mockImplementation(() => {
        downloads.push({ href: anchor.href, download: anchor.download })
      })
      return anchor
    }
    if (tagName.toLowerCase() === 'canvas') {
      const canvas = el as HTMLCanvasElement
      let w = 0
      let h = 0
      Object.defineProperty(canvas, 'width', {
        get: () => w,
        set: (value: number) => {
          w = value
          if (value > 0) canvasSpy.widths.push(value)
        },
        configurable: true,
      })
      Object.defineProperty(canvas, 'height', {
        get: () => h,
        set: (value: number) => {
          h = value
          if (value > 0) canvasSpy.heights.push(value)
        },
        configurable: true,
      })
      canvas.getContext = (() => {
        if (canvasSpy.noContext) return null
        let style = ''
        return {
          get fillStyle() {
            return style
          },
          set fillStyle(val: string) {
            style = val
            canvasSpy.fillStyles.push(val)
          },
          fillRect: (x: number, y: number, rw: number, rh: number) => {
            canvasSpy.fillRects.push([x, y, rw, rh])
          },
          drawImage: (img: unknown, x: number, y: number, dw: number, dh: number) => {
            if (canvasSpy.throwOnDraw) throw new DOMException('Tainted', 'SecurityError')
            canvasSpy.drawImages.push([img, x, y, dw, dh])
          },
        }
      }) as unknown as HTMLCanvasElement['getContext']
      canvas.toBlob = ((cb: BlobCallback) => {
        cb(canvasSpy.toBlobReturn)
      }) as HTMLCanvasElement['toBlob']
      return canvas
    }
    return el
  })

  const natW = options?.naturalWidth ?? 320
  const natH = options?.naturalHeight ?? 180
  class FakeImage {
    src = ''
    decoding = ''
    naturalWidth = natW
    naturalHeight = natH
    width = natW
    height = natH
    onload: (() => void) | null = null
    onerror: (() => void) | null = null
    decode(): Promise<void> {
      if (options?.decodeReject) return Promise.reject(new DOMException('Decode failed', 'EncodingError'))
      return Promise.resolve()
    }
  }
  vi.stubGlobal('Image', FakeImage)

  const secure = options?.secureContext ?? true
  vi.stubGlobal('isSecureContext', secure)

  const clipboardWrite = options?.clipboardWrite ?? vi.fn().mockResolvedValue(undefined)
  const nav: Record<string, unknown> = {
    clipboard: { write: clipboardWrite },
  }
  if (options?.userActivationActive !== undefined) {
    nav.userActivation = { isActive: options.userActivationActive }
  }
  vi.stubGlobal('navigator', nav)

  const constructedItems: Array<Record<string, Blob | Promise<Blob>>> = []
  class FakeClipboardItem {
    readonly items: Record<string, Blob | Promise<Blob>>
    constructor(items: Record<string, Blob | Promise<Blob>>) {
      if (options?.clipboardItemRejectPromise) {
        for (const value of Object.values(items)) {
          if (value instanceof Promise) throw new TypeError('Promise values are not supported')
        }
      }
      this.items = items
      constructedItems.push(items)
    }
  }
  vi.stubGlobal('ClipboardItem', FakeClipboardItem)

  return { createdUrls, revokedUrls, downloads, canvasSpy, clipboardWrite, constructedItems }
}

describe('imageExport', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('saves original bitmap bytes with sanitized basename and real MIME extension', async () => {
    const { createdUrls, revokedUrls, downloads } = setupPlatformMocks()
    const bytes = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 1, 2, 3])
    const jpeg = new Blob([bytes], { type: 'image/jpeg' })
    const image: ExportImage = {
      kind: 'bitmap',
      name: '../../secret/photo.png',
      read: vi.fn().mockResolvedValue(jpeg),
    }

    await exportImage(image, 'original', new AbortController().signal)
    expect(downloads).toHaveLength(1)
    expect(downloads[0]?.download).toBe('photo.jpg')
    expect(createdUrls[0]?.blob).toBe(jpeg)
    expect(revokedUrls).toEqual([])
    vi.runAllTimers()
    expect(revokedUrls).toEqual([createdUrls[0]!.url])
  })

  it('falls back to safe defaults for URLs, queries, device names, tokens, and controls', async () => {
    const { downloads } = setupPlatformMocks()
    const cases: Array<[string | undefined, string, string]> = [
      ['https://example.invalid/a.png?token=abc', 'image/png', 'image.png'],
      ['photo.png?sig=1', 'image/png', 'image.png'],
      ['[Image 1]', 'image/webp', 'image.webp'],
      ['CON.png', 'image/gif', 'image.gif'],
      ['..', 'image/png', 'image.png'],
      ['a\u0000b\nc.svg', 'image/png', 'abc.png'],
      [undefined, 'image/webp', 'image.webp'],
    ]

    for (const [name, mime, expected] of cases) {
      await exportImage(
        {
          kind: 'bitmap',
          name,
          read: async () => new Blob([new Uint8Array([1, 2, 3, 4])], { type: mime }),
        },
        'original',
        new AbortController().signal,
      )
      expect(downloads[downloads.length - 1]?.download).toBe(expected)
    }
    vi.runAllTimers()
  })

  it('rasterizes SVG at 2x with backdrop, constrains long edge to 4096, and rejects oversize', async () => {
    const { canvasSpy, downloads, createdUrls, revokedUrls } = setupPlatformMocks()
    const svgImage: ExportImage = {
      kind: 'svg',
      svg: SAMPLE_SVG,
      width: 320,
      height: 180,
      background: '#16171a',
    }

    await exportImage(svgImage, 'png', new AbortController().signal)
    expect(canvasSpy.widths).toEqual([640])
    expect(canvasSpy.heights).toEqual([360])
    expect(canvasSpy.fillStyles).toEqual(['#16171a'])
    expect(canvasSpy.fillRects).toEqual([[0, 0, 640, 360]])
    expect(downloads[0]?.download).toBe('diagram.png')
    vi.runAllTimers()
    expect(revokedUrls).toHaveLength(createdUrls.length)

    // Wide logical size <= 4096 is constrained proportionally to 4096.
    await exportImage(
      { kind: 'svg', svg: SAMPLE_SVG, width: 3000, height: 1500, background: '#ffffff' },
      'png',
      new AbortController().signal,
    )
    expect(canvasSpy.widths[1]).toBe(4096)
    expect(canvasSpy.heights[1]).toBe(2048)

    // Logical size > 4096 is also scaled proportionally down to 4096 without falsely reporting limit.
    await exportImage(
      { kind: 'svg', svg: SAMPLE_SVG, width: 5000, height: 2000, background: '#ffffff' },
      'png',
      new AbortController().signal,
    )
    expect(canvasSpy.widths[2]).toBe(4096)
    expect(canvasSpy.heights[2]).toBe(1638)

    // Non-positive or non-finite logical sizes fail explicitly with failed.
    await expect(
      exportImage(
        { kind: 'svg', svg: SAMPLE_SVG, width: 0, height: 100, background: '#ffffff' },
        'png',
        new AbortController().signal,
      ),
    ).rejects.toMatchObject({ code: 'failed' })
  })

  it('sanitizes Mermaid SVG on export and rejects unsafe Mermaid markup', async () => {
    const { downloads, createdUrls } = setupPlatformMocks()
    const safeMermaid: ExportImage = {
      kind: 'mermaid',
      svg:
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50" width="100" height="50"' +
        ' style="max-width:100%;height:auto;color:#111"><rect width="100%" height="100%" fill="#fff"/></svg>',
      width: 100,
      height: 50,
      background: '#ffffff',
    }
    await exportImage(safeMermaid, 'svg', new AbortController().signal)
    expect(downloads[0]?.download).toBe('diagram.svg')
    const savedText = await createdUrls[0]!.blob.text()
    expect(savedText).not.toContain('style=')
    expect(savedText).toContain('xmlns="http://www.w3.org/2000/svg"')

    const unsafeMermaid: ExportImage = {
      kind: 'mermaid',
      svg: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><script>alert(1)</script></svg>',
      width: 10,
      height: 10,
      background: '#ffffff',
    }
    await expect(exportImage(unsafeMermaid, 'svg', new AbortController().signal)).rejects.toMatchObject({
      code: 'failed',
    })
  })

  it('enforces the 32 MP pixel budget on bitmap copy without blocking original save', async () => {
    setupPlatformMocks({ naturalWidth: 8000, naturalHeight: 5000 })
    const png = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: 'image/png' })
    const read = vi.fn(async () => png)
    const huge: ExportImage = { kind: 'bitmap', name: 'huge.png', read }

    await expect(exportImage(huge, 'original', new AbortController().signal)).resolves.toBeUndefined()
    await expect(exportImage(huge, 'copy', new AbortController().signal)).rejects.toMatchObject({
      code: 'limit',
    })
  })

  it('copies PNG via Promise ClipboardItem and falls back when Promise values fail', async () => {
    const clipboardWrite = vi.fn().mockImplementation(
      async (items: Array<{ items: Record<string, unknown> }>) => {
        const value = items[0]?.items['image/png']
        expect(value).toBeInstanceOf(Promise)
        const blob = await (value as Promise<Blob>)
        expect(blob.type).toBe('image/png')
      },
    )

    const { createdUrls, revokedUrls } = setupPlatformMocks({ clipboardWrite })
    const image: ExportImage = {
      kind: 'bitmap',
      read: async () => new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: 'image/png' }),
    }
    await exportImage(image, 'copy', new AbortController().signal)
    expect(clipboardWrite).toHaveBeenCalledOnce()
    expect(revokedUrls).toEqual(createdUrls.map((entry) => entry.url))

    // Fallback when ClipboardItem rejects Promise values synchronously and user activation stays active.
    const fallbackWrite = vi.fn().mockResolvedValue(undefined)
    const fallback = setupPlatformMocks({
      clipboardWrite: fallbackWrite,
      clipboardItemRejectPromise: true,
      userActivationActive: true,
    })
    await exportImage(image, 'copy', new AbortController().signal)
    expect(fallbackWrite).toHaveBeenCalledOnce()
    expect(fallback.constructedItems[0]?.['image/png']).toBeInstanceOf(Blob)

    // Without user activation, fallback rejects with denied.
    setupPlatformMocks({
      clipboardItemRejectPromise: true,
      userActivationActive: false,
    })
    await expect(exportImage(image, 'copy', new AbortController().signal)).rejects.toMatchObject({
      code: 'denied',
    })
  })

  it('maps insecure context, denial, expired binding, and canvas failures to error codes', async () => {
    setupPlatformMocks({ secureContext: false })
    const bitmap: ExportImage = {
      kind: 'bitmap',
      read: async () => new Blob([new Uint8Array([1, 2, 3, 4])], { type: 'image/png' }),
    }
    await expect(exportImage(bitmap, 'copy', new AbortController().signal)).rejects.toMatchObject({
      code: 'insecure',
    })

    setupPlatformMocks({
      clipboardWrite: vi.fn().mockRejectedValue(new DOMException('Denied', 'NotAllowedError')),
    })
    await expect(exportImage(bitmap, 'copy', new AbortController().signal)).rejects.toMatchObject({
      code: 'denied',
    })

    setupPlatformMocks()
    const expired: ExportImage = {
      kind: 'bitmap',
      read: async () => {
        throw new RefError('Expired', 'preview_unbound')
      },
    }
    await expect(exportImage(expired, 'original', new AbortController().signal)).rejects.toBeInstanceOf(
      ImageExportError,
    )
    await expect(exportImage(expired, 'original', new AbortController().signal)).rejects.toMatchObject({
      code: 'expired',
    })

    const { canvasSpy, createdUrls, revokedUrls } = setupPlatformMocks()
    canvasSpy.toBlobReturn = null
    await expect(
      exportImage(
        { kind: 'svg', svg: SAMPLE_SVG, width: 100, height: 50, background: '#ffffff' },
        'png',
        new AbortController().signal,
      ),
    ).rejects.toMatchObject({ code: 'failed' })
    expect(revokedUrls).toEqual(createdUrls.map((entry) => entry.url))
  })

  it('rejects >32 MP PNG, JPEG, GIF, and WebP headers before image decoding', async () => {
    const pngHeader = new Uint8Array(24)
    pngHeader.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 0)
    pngHeader.set([0x49, 0x48, 0x44, 0x52], 12)
    new DataView(pngHeader.buffer).setUint32(16, 8000, false)
    new DataView(pngHeader.buffer).setUint32(20, 5000, false)

    const jpegHeader = new Uint8Array(21)
    jpegHeader.set([0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x13, 0x88, 0x1f, 0x40, 0x03], 0)

    const gifHeader = new Uint8Array([0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x40, 0x1f, 0x88, 0x13])

    const webpHeader = new Uint8Array(30)
    webpHeader.set([0x52, 0x49, 0x46, 0x46], 0)
    webpHeader.set([0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x58], 8)
    webpHeader[24] = 7999 & 0xff
    webpHeader[25] = (7999 >> 8) & 0xff
    webpHeader[27] = 4999 & 0xff
    webpHeader[28] = (4999 >> 8) & 0xff

    const cases: Array<[Uint8Array, string]> = [
      [pngHeader, 'image/png'],
      [jpegHeader, 'image/jpeg'],
      [gifHeader, 'image/gif'],
      [webpHeader, 'image/webp'],
    ]
    for (const [bytes, mime] of cases) {
      const { createdUrls } = setupPlatformMocks({ naturalWidth: 10, naturalHeight: 10 })
      const blob = new Blob([bytes], { type: mime })
      await expect(
        exportImage({ kind: 'bitmap', read: async () => blob }, 'copy', new AbortController().signal),
      ).rejects.toMatchObject({ code: 'limit' })
      expect(createdUrls).toHaveLength(0)
    }
  })

  it('aborts child blob work on early clipboard failure and falls back on Promise write error', async () => {
    let childSignal: AbortSignal | undefined
    setupPlatformMocks({
      clipboardWrite: vi.fn().mockRejectedValue(new DOMException('Denied', 'NotAllowedError')),
    })
    const slow: ExportImage = {
      kind: 'bitmap',
      read: (sig) => {
        childSignal = sig
        return new Promise<Blob>(() => {})
      },
    }
    await expect(exportImage(slow, 'copy', new AbortController().signal)).rejects.toMatchObject({
      code: 'denied',
    })
    expect(childSignal?.aborted).toBe(true)

    const write = vi.fn().mockImplementationOnce(async () => {
      throw new TypeError('Promise ClipboardItem unsupported')
    })
    write.mockResolvedValueOnce(undefined)
    const { constructedItems } = setupPlatformMocks({ clipboardWrite: write, userActivationActive: true })
    const png: ExportImage = {
      kind: 'bitmap',
      read: async () => new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: 'image/png' }),
    }
    await exportImage(png, 'copy', new AbortController().signal)
    expect(write).toHaveBeenCalledTimes(2)
    expect(constructedItems[1]?.['image/png']).toBeInstanceOf(Blob)
  })
})
