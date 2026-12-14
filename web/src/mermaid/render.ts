import { render as renderPele } from 'pele'

export interface MermaidThemeColors {
  bg: string
  fg: string
  line: string
  accent: string
  muted: string
  surface: string
  surfaceAlt: string
  border: string
  error: string
  fontFamily?: string
  fontFamilyMono?: string
}

export type MermaidRenderResult =
  { ok: true; svg: string; width: number; height: number; dataUrl: string } | { ok: false; error: string }

export interface RenderMermaidOptions {
  readonly cache?: boolean
}

const DEFAULT_FONT_FAMILY = 'sans-serif'
const DEFAULT_FONT_MONO = 'monospace'
const DEFAULT_FONT_SIZE = 16
const DEFAULT_RADIUS = '4px'
const DEFAULT_BOLD_WEIGHT = 'bold'
const DEFAULT_CACHE_CAPACITY = 64

const HEX_BASE = 16
const SHORT_HEX_LENGTH = 3
const FULL_HEX_LENGTH = 6
const SHORT_HEX_SCALE = 17
const BYTE_MAX = 255
const BYTE_HEX_PAD = 2
const PERCENT_SCALE = 100

const RE_STYLE_ATTR = /(\s)style="([^"]*)"/g
const RE_PRIVATE_VAR_DECL = /(?:^|;)\s*--_[a-zA-Z0-9-]+\s*:[^;]*/g
const RE_CSS_VAR = /var\(\s*(--(?:_[a-zA-Z0-9-]+|pele-[a-zA-Z0-9-]+))\s*(?:,\s*([^)]*))?\)/g
const RE_COLOR_MIX = /color-mix\(\s*in\s+srgb\s*,\s*([^,)]+?)\s+([+-]?\d+(?:\.\d+)?)%\s*,\s*([^)]+?)\s*\)/gi
const RE_STYLE_RX = /(?:^|;)\s*rx\s*:\s*(\d+(?:\.\d+)?)(?:px)?\s*(?=;|$)/gi
const RE_SVG_OPEN = /<svg\b([^>]*?)(\s*\/?)>/
const RE_HAS_FONT_FAMILY_ATTR = /\sfont-family\s*=/i
const RE_HAS_FONT_SIZE_ATTR = /\sfont-size\s*=/i
const RE_HAS_WIDTH_ATTR = /\swidth\s*=/i
const RE_HAS_HEIGHT_ATTR = /\sheight\s*=/i

interface RgbColor {
  r: number
  g: number
  b: number
}

export class MermaidLruCache<T> {
  private readonly entries = new Map<string, T>()
  private readonly capacity: number

  constructor(capacity = DEFAULT_CACHE_CAPACITY) {
    this.capacity = capacity
  }

  get(key: string): T | undefined {
    const hit = this.entries.get(key)
    if (hit === undefined) return undefined
    this.entries.delete(key)
    this.entries.set(key, hit)
    return hit
  }

  set(key: string, value: T): void {
    if (this.capacity <= 0) return
    if (this.entries.has(key)) {
      this.entries.delete(key)
    } else if (this.entries.size >= this.capacity) {
      const oldestKey = this.entries.keys().next().value
      if (oldestKey !== undefined) this.entries.delete(oldestKey)
    }
    this.entries.set(key, value)
  }

  clear(): void {
    this.entries.clear()
  }

  get size(): number {
    return this.entries.size
  }
}

export const mermaidCache = new MermaidLruCache<MermaidRenderResult>(DEFAULT_CACHE_CAPACITY)

function escapeXmlAttr(value: string): string {
  return value.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
}

function cleanCssDeclarations(raw: string): string {
  return raw
    .replace(/;{2,}/g, ';')
    .replace(/^;+|;+$/g, '')
    .trim()
}

function buildVarTable(theme: MermaidThemeColors): Map<string, string> {
  const fontFamily = theme.fontFamily?.trim() || DEFAULT_FONT_FAMILY
  const fontMono = theme.fontFamilyMono?.trim() || DEFAULT_FONT_MONO
  return new Map<string, string>([
    ['--_bg', theme.bg],
    ['--_fg', theme.fg],
    ['--_l', theme.line],
    ['--_c', theme.accent],
    ['--_m', theme.muted],
    ['--_s', theme.surface],
    ['--_a', theme.surfaceAlt],
    ['--_b', theme.border],
    ['--_r', DEFAULT_RADIUS],
    ['--_fm', fontMono],
    ['--_hw', DEFAULT_BOLD_WEIGHT],
    ['--_tw', DEFAULT_BOLD_WEIGHT],
    ['--_w', DEFAULT_BOLD_WEIGHT],
    ['--pele-bg', theme.bg],
    ['--pele-fg', theme.fg],
    ['--pele-line', theme.line],
    ['--pele-accent', theme.accent],
    ['--pele-muted', theme.muted],
    ['--pele-surface', theme.surface],
    ['--pele-surface-alt', theme.surfaceAlt],
    ['--pele-border', theme.border],
    ['--pele-critical', theme.error],
    ['--pele-radius', DEFAULT_RADIUS],
    ['--pele-font', fontFamily],
    ['--pele-font-mono', fontMono],
    ['--pele-heading-weight', DEFAULT_BOLD_WEIGHT],
    ['--pele-title-weight', DEFAULT_BOLD_WEIGHT],
    ['--pele-bold-weight', DEFAULT_BOLD_WEIGHT],
  ])
}

function parseHexColor(input: string): RgbColor | null {
  const trimmed = input.trim()
  if (!trimmed.startsWith('#')) return null
  const hex = trimmed.slice(1)
  if (!/^[0-9a-fA-F]+$/.test(hex)) return null
  if (hex.length === SHORT_HEX_LENGTH) {
    return {
      r: Number.parseInt(hex.charAt(0), HEX_BASE) * SHORT_HEX_SCALE,
      g: Number.parseInt(hex.charAt(1), HEX_BASE) * SHORT_HEX_SCALE,
      b: Number.parseInt(hex.charAt(2), HEX_BASE) * SHORT_HEX_SCALE,
    }
  }
  if (hex.length === FULL_HEX_LENGTH) {
    return {
      r: Number.parseInt(hex.slice(0, 2), HEX_BASE),
      g: Number.parseInt(hex.slice(2, 4), HEX_BASE),
      b: Number.parseInt(hex.slice(4, 6), HEX_BASE),
    }
  }
  return null
}

function toHexByte(value: number): string {
  const clamped = Math.max(0, Math.min(BYTE_MAX, Math.round(value)))
  return clamped.toString(HEX_BASE).padStart(BYTE_HEX_PAD, '0')
}

function mixSrgbHex(a: RgbColor, b: RgbColor, weightA: number): string {
  const weightB = 1 - weightA
  const r = toHexByte(a.r * weightA + b.r * weightB)
  const g = toHexByte(a.g * weightA + b.g * weightB)
  const bl = toHexByte(a.b * weightA + b.b * weightB)
  return `#${r}${g}${bl}`
}

function resolveColorMix(svg: string, bgHex: string): string {
  return svg.replace(RE_COLOR_MIX, (full, color1Raw: string, pctRaw: string, color2Raw: string) => {
    const pct = Number(pctRaw)
    if (!Number.isFinite(pct) || pct < 0 || pct > PERCENT_SCALE) return full
    const c1 = parseHexColor(color1Raw)
    if (c1 === null) return full
    const c2Source = color2Raw.trim().toLowerCase() === 'transparent' ? bgHex : color2Raw
    const c2 = parseHexColor(c2Source)
    if (c2 === null) return full
    return mixSrgbHex(c1, c2, pct / PERCENT_SCALE)
  })
}

interface SvgDimensions {
  width: number
  height: number
}

function finalizeRootSvg(svg: string, fontFamily: string, bg: string, dimensions?: SvgDimensions): string {
  return svg.replace(RE_SVG_OPEN, (_full, attrs: string, closing: string) => {
    let nextAttrs = attrs
    if (
      dimensions &&
      Number.isFinite(dimensions.width) &&
      dimensions.width > 0 &&
      !RE_HAS_WIDTH_ATTR.test(nextAttrs)
    ) {
      nextAttrs += ` width="${Math.ceil(dimensions.width)}"`
    }
    if (
      dimensions &&
      Number.isFinite(dimensions.height) &&
      dimensions.height > 0 &&
      !RE_HAS_HEIGHT_ATTR.test(nextAttrs)
    ) {
      nextAttrs += ` height="${Math.ceil(dimensions.height)}"`
    }
    if (!RE_HAS_FONT_FAMILY_ATTR.test(nextAttrs)) {
      nextAttrs += ` font-family="${escapeXmlAttr(fontFamily)}"`
    }
    if (!RE_HAS_FONT_SIZE_ATTR.test(nextAttrs)) {
      nextAttrs += ` font-size="${DEFAULT_FONT_SIZE}"`
    }
    if (closing.includes('/')) {
      return `<svg${nextAttrs}${closing}>`
    }
    return `<svg${nextAttrs}><rect width="100%" height="100%" fill="${escapeXmlAttr(bg)}" />`
  })
}

export function postProcessMermaidSvg(
  svg: string,
  theme: MermaidThemeColors,
  dimensions?: SvgDimensions,
): string {
  const fontFamily = theme.fontFamily?.trim() || DEFAULT_FONT_FAMILY
  const vars = buildVarTable(theme)

  // 1. Drop --_* custom property definitions on inline style attributes.
  const withoutPrivateVars = svg.replace(RE_STYLE_ATTR, (_full, ws: string, rawStyle: string) => {
    const cleaned = cleanCssDeclarations(rawStyle.replace(RE_PRIVATE_VAR_DECL, ''))
    return cleaned === '' ? '' : `${ws}style="${cleaned}"`
  })

  // 2. Resolve var(--_*) and var(--pele-*, fallback) tokens.
  const withResolvedVars = withoutPrivateVars.replace(
    RE_CSS_VAR,
    (full, name: string, fallback: string | undefined) => {
      const mapped = vars.get(name)
      if (mapped !== undefined) return escapeXmlAttr(mapped)
      const trimmedFallback = fallback?.trim()
      if (trimmedFallback) return escapeXmlAttr(trimmedFallback)
      return full
    },
  )

  // 3. Evaluate color-mix(in srgb, #hex1 P%, #hex2 | transparent) into #rrggbb.
  const withResolvedMix = resolveColorMix(withResolvedVars, theme.bg)

  // 4. Convert style="rx:<N>px" into standalone SVG rx/ry attributes.
  const withRxAttrs = withResolvedMix.replace(RE_STYLE_ATTR, (_full, ws: string, rawStyle: string) => {
    let rxValue: string | undefined
    const withoutRx = rawStyle.replace(RE_STYLE_RX, (_m, value: string) => {
      rxValue = value
      return ''
    })
    const cleaned = cleanCssDeclarations(withoutRx)
    if (rxValue === undefined) {
      return cleaned === '' ? '' : `${ws}style="${cleaned}"`
    }
    const rxAttrs = `rx="${rxValue}" ry="${rxValue}"`
    return cleaned === '' ? `${ws}${rxAttrs}` : `${ws}style="${cleaned}" ${rxAttrs}`
  })

  // 5. Ensure root <svg> carries explicit dimensions, font attributes, and a solid theme backdrop for lightboxes.
  return finalizeRootSvg(withRxAttrs, fontFamily, theme.bg, dimensions)
}

function buildThemeKey(theme: MermaidThemeColors): string {
  return [
    theme.bg,
    theme.fg,
    theme.line,
    theme.accent,
    theme.muted,
    theme.surface,
    theme.surfaceAlt,
    theme.border,
    theme.error,
    theme.fontFamily ?? '',
    theme.fontFamilyMono ?? '',
  ].join('\0')
}

export function renderMermaidSvg(
  source: string,
  theme: MermaidThemeColors,
  options: RenderMermaidOptions = {},
): MermaidRenderResult {
  if (source.trim() === '') {
    return { ok: false, error: 'Empty diagram' }
  }

  const cacheKey = `${buildThemeKey(theme)}\0${source}`
  const cached = mermaidCache.get(cacheKey)
  if (cached !== undefined) {
    return cached
  }

  let rawSvg: string
  let width: number
  let height: number
  try {
    const rendered = renderPele(source, {
      fontFamily: theme.fontFamily,
      fontFamilyMono: theme.fontFamilyMono,
    })
    rawSvg = rendered.svg
    width = rendered.width
    height = rendered.height
  } catch (error) {
    const message = error instanceof Error && error.message ? error.message : String(error)
    return { ok: false, error: message || 'Failed to render diagram' }
  }

  const processedSvg = postProcessMermaidSvg(rawSvg, theme, { width, height })
  const dataUrl = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(processedSvg)}`
  const result: MermaidRenderResult = {
    ok: true,
    svg: processedSvg,
    width,
    height,
    dataUrl,
  }
  if (options.cache !== false) {
    mermaidCache.set(cacheKey, result)
  }
  return result
}

export function completeMermaidPrefix(source: string): string {
  const lastNewline = source.lastIndexOf('\n')
  if (lastNewline < 0) return ''
  const prefix = source.slice(0, lastNewline)
  return prefix.trim().includes('\n') ? prefix : ''
}
