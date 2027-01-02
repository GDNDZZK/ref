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

const SVG_NS = 'http://www.w3.org/2000/svg'
const MAX_EXPORT_BYTES = 2 * 1024 * 1024
const MAX_EXPORT_ELEMENTS = 8192
const MAX_EXPORT_DEPTH = 64
const MAX_EXPORT_ATTR_LEN = 4096
const MAX_EXPORT_STYLE_LEN = 16 * 1024
const MAX_EXPORT_PATH_BYTES = 256 * 1024
const MAX_EXPORT_PATH_NUMBERS = 65536
const MAX_EXPORT_COORD = 1e6
const MAX_EXPORT_TRANSFORM_OPS = 16
const MAX_EXPORT_FONT_FAMILIES = 16
const EXPORT_UTF8 = new TextEncoder()

const MERMAID_ALLOWED_ELEMENTS = new Set([
  'svg',
  'g',
  'defs',
  'title',
  'desc',
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'path',
  'text',
  'tspan',
  'linearGradient',
  'radialGradient',
  'stop',
  'marker',
  'clipPath',
])

const MERMAID_TEXT_ONLY_ELEMENTS = new Set(['title', 'desc'])

const MERMAID_PRESENTATION_HOSTS = new Set([
  'svg',
  'g',
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'path',
  'text',
  'tspan',
  'marker',
  'clipPath',
])

const MERMAID_PRESENTATION_ATTRS = new Set([
  'fill',
  'fill-opacity',
  'fill-rule',
  'stroke',
  'stroke-opacity',
  'stroke-width',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-miterlimit',
  'stroke-dasharray',
  'stroke-dashoffset',
  'opacity',
  'color',
  'font-family',
  'font-size',
  'font-weight',
  'font-style',
  'text-anchor',
  'dominant-baseline',
  'baseline-shift',
  'text-decoration',
  'letter-spacing',
  'word-spacing',
  'direction',
  'marker-start',
  'marker-mid',
  'marker-end',
  'clip-path',
])

const MERMAID_STOP_ATTRS = new Set(['stop-color', 'stop-opacity'])
const MERMAID_OPACITY_ATTRS = new Set(['fill-opacity', 'stroke-opacity', 'opacity', 'stop-opacity'])
const MERMAID_DROPPED_METADATA_ATTRS = new Set([
  'class',
  'role',
  'aria-hidden',
  'aria-roledescription',
  'aria-labelledby',
  'aria-describedby',
  'data-id',
  'data-icon',
  'pointer-events',
])

const MERMAID_ELEMENT_ATTRS: Readonly<Record<string, ReadonlySet<string>>> = {
  svg: new Set(['viewBox', 'width', 'height', 'x', 'y', 'preserveAspectRatio', 'overflow', 'id', 'style']),
  g: new Set(['id', 'style', 'transform']),
  defs: new Set(['id']),
  title: new Set(['id']),
  desc: new Set(['id']),
  rect: new Set(['id', 'style', 'transform', 'x', 'y', 'width', 'height', 'rx', 'ry']),
  circle: new Set(['id', 'style', 'transform', 'cx', 'cy', 'r']),
  ellipse: new Set(['id', 'style', 'transform', 'cx', 'cy', 'rx', 'ry']),
  line: new Set(['id', 'style', 'transform', 'x1', 'y1', 'x2', 'y2']),
  polyline: new Set(['id', 'style', 'transform', 'points']),
  polygon: new Set(['id', 'style', 'transform', 'points']),
  path: new Set(['id', 'style', 'transform', 'd']),
  text: new Set(['id', 'style', 'transform', 'x', 'y', 'dx', 'dy', 'textLength']),
  tspan: new Set(['id', 'style', 'x', 'y', 'dx', 'dy', 'textLength']),
  linearGradient: new Set([
    'id',
    'x1',
    'y1',
    'x2',
    'y2',
    'gradientUnits',
    'gradientTransform',
    'spreadMethod',
  ]),
  radialGradient: new Set([
    'id',
    'cx',
    'cy',
    'r',
    'fx',
    'fy',
    'fr',
    'gradientUnits',
    'gradientTransform',
    'spreadMethod',
  ]),
  stop: new Set(['id', 'style', 'offset']),
  marker: new Set([
    'id',
    'viewBox',
    'refX',
    'refY',
    'markerWidth',
    'markerHeight',
    'orient',
    'markerUnits',
    'preserveAspectRatio',
    'overflow',
    'style',
  ]),
  clipPath: new Set(['id', 'clipPathUnits', 'transform', 'style']),
}

const MERMAID_NON_NEGATIVE_LENGTHS = new Set([
  'width',
  'height',
  'rx',
  'ry',
  'r',
  'fr',
  'markerWidth',
  'markerHeight',
])
const MERMAID_SIGNED_LENGTHS = new Set(['x', 'y', 'cx', 'cy', 'x1', 'y1', 'x2', 'y2', 'fx', 'fy'])
const MERMAID_FILL_RULES = new Set(['nonzero', 'evenodd'])
const MERMAID_LINE_CAPS = new Set(['butt', 'round', 'square'])
const MERMAID_LINE_JOINS = new Set(['miter', 'round', 'bevel'])
const MERMAID_FONT_STYLES = new Set(['normal', 'italic', 'oblique'])
const MERMAID_TEXT_ANCHORS = new Set(['start', 'middle', 'end'])
const MERMAID_DOMINANT_BASELINES = new Set([
  'auto',
  'middle',
  'central',
  'hanging',
  'alphabetic',
  'ideographic',
  'mathematical',
  'text-before-edge',
  'text-after-edge',
  'text-top',
  'text-bottom',
])
const MERMAID_TEXT_DECORATIONS = new Set(['none', 'underline', 'overline', 'line-through'])
const MERMAID_DIRECTIONS = new Set(['ltr', 'rtl'])
const MERMAID_UNITS = new Set(['userSpaceOnUse', 'objectBoundingBox'])
const MERMAID_MARKER_UNITS = new Set(['strokeWidth', 'userSpaceOnUse'])
const MERMAID_SPREAD_METHODS = new Set(['pad', 'reflect', 'repeat'])
const MERMAID_OVERFLOWS = new Set(['visible', 'hidden'])
const MERMAID_XML_SPACE = new Set(['preserve', 'default'])
const MERMAID_MARKER_REFX_KEYWORDS = new Set(['left', 'center', 'right'])
const MERMAID_MARKER_REFY_KEYWORDS = new Set(['top', 'center', 'bottom'])
const MERMAID_TRANSFORM_FNS = new Set(['translate', 'rotate', 'scale', 'skewX', 'skewY', 'matrix'])

const MERMAID_NAMED_COLORS = new Set([
  'aliceblue',
  'antiquewhite',
  'aqua',
  'aquamarine',
  'azure',
  'beige',
  'bisque',
  'black',
  'blue',
  'blueviolet',
  'brown',
  'burlywood',
  'cadetblue',
  'chartreuse',
  'chocolate',
  'coral',
  'cornflowerblue',
  'crimson',
  'cyan',
  'darkblue',
  'darkcyan',
  'darkgray',
  'darkgreen',
  'darkgrey',
  'darkmagenta',
  'darkorange',
  'darkred',
  'darkslategray',
  'darkslategrey',
  'darkviolet',
  'deeppink',
  'deepskyblue',
  'dimgray',
  'dimgrey',
  'dodgerblue',
  'firebrick',
  'forestgreen',
  'fuchsia',
  'gainsboro',
  'gold',
  'goldenrod',
  'gray',
  'green',
  'greenyellow',
  'grey',
  'hotpink',
  'indianred',
  'indigo',
  'ivory',
  'khaki',
  'lavender',
  'lightblue',
  'lightcoral',
  'lightcyan',
  'lightgray',
  'lightgreen',
  'lightgrey',
  'lightpink',
  'lightsalmon',
  'lightseagreen',
  'lightskyblue',
  'lightslategray',
  'lightslategrey',
  'lightsteelblue',
  'lime',
  'limegreen',
  'linen',
  'magenta',
  'maroon',
  'mediumblue',
  'mediumorchid',
  'mediumpurple',
  'mediumseagreen',
  'mediumslateblue',
  'mediumvioletred',
  'midnightblue',
  'navy',
  'olive',
  'olivedrab',
  'orange',
  'orangered',
  'orchid',
  'palegreen',
  'paleturquoise',
  'peru',
  'pink',
  'plum',
  'purple',
  'rebeccapurple',
  'red',
  'rosybrown',
  'royalblue',
  'saddlebrown',
  'salmon',
  'sandybrown',
  'seagreen',
  'sienna',
  'silver',
  'skyblue',
  'slateblue',
  'slategray',
  'slategrey',
  'snow',
  'springgreen',
  'steelblue',
  'tan',
  'teal',
  'thistle',
  'tomato',
  'turquoise',
  'violet',
  'wheat',
  'white',
  'whitesmoke',
  'yellow',
  'yellowgreen',
])

const RE_EXPORT_NUMBER = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/
const RE_EXPORT_LENGTH = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)(px|em|rem|%)?$/i
const RE_EXPORT_ANGLE = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)(deg|rad|turn)?$/i
const RE_EXPORT_SAFE_ID = /^[A-Za-z_][A-Za-z0-9_.:-]{0,127}$/
const RE_EXPORT_URL_REF = /^url\(\s*#([A-Za-z_][A-Za-z0-9_.:-]{0,127})\s*\)$/
const RE_EXPORT_PAR = /^(?:none|x(?:Min|Mid|Max)Y(?:Min|Mid|Max)(?:\s+(?:meet|slice))?)$/
const RE_EXPORT_TRANSFORM_OP = /([a-zA-Z]{1,16})\s*\(([^()]*)\)/y
const RE_EXPORT_TRANSFORM_SEP = /\s*(?:,\s*)?/y
const RE_EXPORT_PATH_NUMBER = /[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?/y
const RE_EXPORT_FONT_SHORTHAND = new RegExp(
  [
    '^(?:(normal|italic|oblique)\\s+)?',
    '(?:(normal|bold|bolder|lighter|[1-9]00)\\s+)?',
    '(\\d+(?:\\.\\d+)?)(px|em|rem)',
    '(?:\\s*/\\s*(?:normal|\\d+(?:\\.\\d+)?(?:px|em|rem|%)?))?',
    '\\s+(.+)$',
  ].join(''),
  'i',
)
const RE_EXPORT_FORBIDDEN_META = /url\s*\(|javascript:|expression\s*\(|[<>{}\\]/i

const EXPORT_PATH_ARITY: Readonly<Record<string, number>> = {
  M: 2,
  m: 2,
  L: 2,
  l: 2,
  H: 1,
  h: 1,
  V: 1,
  v: 1,
  C: 6,
  c: 6,
  S: 4,
  s: 4,
  Q: 4,
  q: 4,
  T: 2,
  t: 2,
  A: 7,
  a: 7,
  Z: 0,
  z: 0,
}

type MermaidRefKind = 'gradient' | 'marker' | 'clipPath'

interface MermaidExportContext {
  elementCount: number
  totalPathBytes: number
  totalPathNumbers: number
  gradientIds: Set<string>
  markerIds: Set<string>
  clipPathIds: Set<string>
  duplicateIds: Set<string>
  seenIds: Set<string>
  refs: Array<{ kind: MermaidRefKind; id: string }>
  resolvedAttrs: WeakMap<Element, Map<string, string>>
}

function isValidExportXmlCodePoint(cp: number): boolean {
  if (cp === 0x09 || cp === 0x0a || cp === 0x0d) return true
  if (cp >= 0x20 && cp <= 0xd7ff) return true
  if (cp >= 0xe000 && cp <= 0xfffd) return true
  return cp >= 0x10000 && cp <= 0x10ffff
}

function hasInvalidExportXmlChars(text: string): boolean {
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i)
    if (code >= 0xd800 && code <= 0xdbff) {
      if (i + 1 >= text.length) return true
      const low = text.charCodeAt(i + 1)
      if (low < 0xdc00 || low > 0xdfff) return true
      i += 1
      continue
    }
    if (code >= 0xdc00 && code <= 0xdfff) return true
    if (!isValidExportXmlCodePoint(code)) return true
  }
  return false
}

function validateExportEntities(text: string): boolean {
  let idx = text.indexOf('&')
  while (idx >= 0) {
    const semi = text.indexOf(';', idx + 1)
    if (semi < 0) return false
    const ref = text.slice(idx + 1, semi)
    if (ref === 'amp' || ref === 'lt' || ref === 'gt' || ref === 'quot' || ref === 'apos') {
      idx = text.indexOf('&', semi + 1)
      continue
    }
    if (ref.startsWith('#x') || ref.startsWith('#X')) {
      const hex = ref.slice(2)
      if (!/^[0-9a-fA-F]{1,6}$/.test(hex)) return false
      if (!isValidExportXmlCodePoint(Number.parseInt(hex, 16))) return false
      idx = text.indexOf('&', semi + 1)
      continue
    }
    if (ref.startsWith('#')) {
      const dec = ref.slice(1)
      if (!/^[0-9]{1,7}$/.test(dec)) return false
      if (!isValidExportXmlCodePoint(Number.parseInt(dec, 10))) return false
      idx = text.indexOf('&', semi + 1)
      continue
    }
    return false
  }
  return true
}

function stripSafeXmlDeclaration(source: string): string | undefined {
  const text = source.startsWith('\uFEFF') ? source.slice(1) : source
  const trimmedStart = text.trimStart()
  if (!trimmedStart.startsWith('<?xml')) return text
  const afterXml = trimmedStart[5]
  if (!afterXml || !/[\s?]/.test(afterXml)) return undefined
  const closeIdx = trimmedStart.indexOf('?>', 5)
  if (closeIdx < 0) return undefined
  const inner = trimmedStart.slice(5, closeIdx).trim()
  if (!/\bversion\s*=\s*(?:"1\.[01]"|'1\.[01]')/.test(inner)) return undefined
  const encodingMatch = /\bencoding\s*=\s*(?:"([^"]*)"|'([^']*)')/.exec(inner)
  if (encodingMatch) {
    const enc = (encodingMatch[1] ?? encodingMatch[2] ?? '').toLowerCase()
    if (enc !== 'utf-8') return undefined
  }
  return trimmedStart.slice(closeIdx + 2)
}

function validateExportMarkupSafety(xml: string): boolean {
  let pos = 0
  while (pos < xml.length) {
    const lt = xml.indexOf('<', pos)
    const chunkEnd = lt < 0 ? xml.length : lt
    if (chunkEnd > pos && !validateExportEntities(xml.slice(pos, chunkEnd))) return false
    if (lt < 0) break
    if (xml.startsWith('<!--', lt)) {
      const close = xml.indexOf('-->', lt + 4)
      if (close < 0) return false
      pos = close + 3
      continue
    }
    if (xml.startsWith('<![CDATA[', lt)) {
      const close = xml.indexOf(']]>', lt + 9)
      if (close < 0) return false
      pos = close + 3
      continue
    }
    if (xml.startsWith('<!', lt) || xml.startsWith('<?', lt)) return false
    const gt = xml.indexOf('>', lt + 1)
    if (gt < 0) return false
    if (!validateExportEntities(xml.slice(lt + 1, gt))) return false
    pos = gt + 1
  }
  return true
}

function parseExportNumber(raw: string): number | undefined {
  const trimmed = raw.trim()
  if (!RE_EXPORT_NUMBER.test(trimmed)) return undefined
  const value = Number(trimmed)
  return Number.isFinite(value) ? value : undefined
}

function formatExportNumber(value: number): string {
  const rounded = Math.abs(value) < 1e-9 ? 0 : Number(value.toFixed(4))
  return String(rounded)
}

function parseExportLength(
  raw: string,
  allowNegative: boolean,
  allowedUnits: readonly string[],
): string | undefined {
  const match = RE_EXPORT_LENGTH.exec(raw.trim())
  if (!match) return undefined
  const value = Number(match[1])
  const unit = (match[2] ?? '').toLowerCase()
  if (!Number.isFinite(value) || Math.abs(value) > MAX_EXPORT_COORD) return undefined
  if (!allowNegative && value < 0) return undefined
  if (unit !== '' && !allowedUnits.includes(unit)) return undefined
  const formatted = formatExportNumber(value)
  if (unit === '' || unit === 'px') return formatted
  return `${formatted}${unit}`
}

function parseExportCoordList(raw: string, allowedUnits: readonly string[]): string | undefined {
  const trimmed = raw.trim()
  if (trimmed === '' || trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) {
    return undefined
  }
  const tokens = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (tokens.length > 64) return undefined
  const out: string[] = []
  for (const token of tokens) {
    const parsed = parseExportLength(token, true, allowedUnits)
    if (parsed === undefined) return undefined
    out.push(parsed)
  }
  return out.join(' ')
}

function parseExportViewBox(raw: string): string | undefined {
  const trimmed = raw.trim()
  if (trimmed === '' || trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) {
    return undefined
  }
  const parts = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (parts.length !== 4) return undefined
  const nums = parts.map(parseExportNumber)
  const [minX, minY, width, height] = nums
  if (minX === undefined || minY === undefined || width === undefined || height === undefined) {
    return undefined
  }
  if (Math.abs(minX) > MAX_EXPORT_COORD || Math.abs(minY) > MAX_EXPORT_COORD) return undefined
  if (width <= 0 || height <= 0 || width > MAX_EXPORT_COORD || height > MAX_EXPORT_COORD) return undefined
  return [minX, minY, width, height].map(formatExportNumber).join(' ')
}

function parseExportAlpha(raw: string): number | undefined {
  const trimmed = raw.trim()
  if (trimmed.endsWith('%')) {
    const pct = parseExportNumber(trimmed.slice(0, -1))
    if (pct === undefined || pct < 0 || pct > 100) return undefined
    return pct / 100
  }
  const num = parseExportNumber(trimmed)
  if (num === undefined || num < 0 || num > 1) return undefined
  return num
}

function parseExportRgbChannel(raw: string): number | undefined {
  const trimmed = raw.trim()
  if (trimmed.endsWith('%')) {
    const pct = parseExportNumber(trimmed.slice(0, -1))
    if (pct === undefined || pct < 0 || pct > 100) return undefined
    return Math.round((pct / 100) * 255)
  }
  const num = parseExportNumber(trimmed)
  if (num === undefined || num < 0 || num > 255) return undefined
  return Math.round(num)
}

function parseExportRgbColor(trimmed: string): string | undefined {
  if (!trimmed.endsWith(')')) return undefined
  const lower = trimmed.toLowerCase()
  const isRgba = lower.startsWith('rgba(')
  if (!isRgba && !lower.startsWith('rgb(')) return undefined
  const inner = trimmed.slice(isRgba ? 5 : 4, -1).trim()
  if (inner.includes('(') || inner.includes(')')) return undefined
  let rgbParts: string[]
  let alphaRaw: string | undefined
  if (inner.includes(',')) {
    const parts = inner.split(',')
    if (parts.length !== (isRgba ? 4 : 3)) return undefined
    rgbParts = parts.slice(0, 3)
    alphaRaw = parts[3]
  } else {
    const slash = inner.split('/')
    if (slash.length > 2) return undefined
    rgbParts = slash[0]!.trim().split(/\s+/)
    if (rgbParts.length !== 3) return undefined
    alphaRaw = slash[1]
  }
  const r = parseExportRgbChannel(rgbParts[0]!)
  const g = parseExportRgbChannel(rgbParts[1]!)
  const b = parseExportRgbChannel(rgbParts[2]!)
  if (r === undefined || g === undefined || b === undefined) return undefined
  if (alphaRaw === undefined) return `rgb(${r}, ${g}, ${b})`
  const alpha = parseExportAlpha(alphaRaw)
  if (alpha === undefined) return undefined
  return `rgba(${r}, ${g}, ${b}, ${formatExportNumber(alpha)})`
}

function parseExportPaint(
  raw: string,
  allowNone: boolean,
  allowUrl: boolean,
  ctx: MermaidExportContext,
): string | undefined {
  if (raw.length > MAX_EXPORT_ATTR_LEN) return undefined
  const trimmed = raw.trim()
  const lower = trimmed.toLowerCase()
  if (lower === 'none') return allowNone ? 'none' : undefined
  if (lower === 'transparent') return 'transparent'
  if (lower === 'currentcolor') return 'currentColor'
  if (trimmed.startsWith('#')) {
    const hex = trimmed.slice(1)
    if (/^(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/.test(hex)) {
      return `#${hex.toLowerCase()}`
    }
    return undefined
  }
  if (MERMAID_NAMED_COLORS.has(lower)) return lower
  const rgb = parseExportRgbColor(trimmed)
  if (rgb !== undefined) return rgb
  if (allowUrl) {
    const match = RE_EXPORT_URL_REF.exec(trimmed)
    if (match) {
      const id = match[1]!
      ctx.refs.push({ kind: 'gradient', id })
      return `url(#${id})`
    }
  }
  return undefined
}

function parseExportUrlRef(
  raw: string,
  kind: 'marker' | 'clipPath',
  ctx: MermaidExportContext,
): string | undefined {
  const trimmed = raw.trim()
  if (trimmed.toLowerCase() === 'none') return 'none'
  const match = RE_EXPORT_URL_REF.exec(trimmed)
  if (!match) return undefined
  const id = match[1]!
  ctx.refs.push({ kind, id })
  return `url(#${id})`
}

function sanitizeExportFontFamily(raw: string): string | undefined {
  const text = raw.trim()
  if (text === '' || text.length > MAX_EXPORT_ATTR_LEN) return undefined
  const parts: string[] = []
  let cursor = 0
  while (cursor < text.length) {
    while (cursor < text.length && /\s/.test(text[cursor]!)) cursor += 1
    if (cursor >= text.length) return undefined
    const quote = text[cursor]
    if (quote === "'" || quote === '"') {
      const end = text.indexOf(quote, cursor + 1)
      if (end < 0) return undefined
      const inner = text.slice(cursor + 1, end).trim()
      if (!/^[A-Za-z0-9 _.-]{1,64}$/.test(inner)) return undefined
      parts.push(`'${inner}'`)
      cursor = end + 1
      while (cursor < text.length && /\s/.test(text[cursor]!)) cursor += 1
      if (cursor < text.length) {
        if (text[cursor] !== ',') return undefined
        cursor += 1
      }
      continue
    }
    const comma = text.indexOf(',', cursor)
    const slice = (comma < 0 ? text.slice(cursor) : text.slice(cursor, comma)).trim()
    if (!/^[A-Za-z0-9 _.-]{1,64}$/.test(slice)) return undefined
    if (slice.toLowerCase().includes('url')) return undefined
    parts.push(slice.includes(' ') ? `'${slice}'` : slice)
    if (comma < 0) break
    cursor = comma + 1
    if (cursor >= text.length) return undefined
  }
  if (parts.length === 0 || parts.length > MAX_EXPORT_FONT_FAMILIES) return undefined
  return parts.join(', ')
}

function parseExportFontSize(raw: string): string | undefined {
  const trimmed = raw.trim()
  const lower = trimmed.toLowerCase()
  if (lower === 'smaller' || lower === 'larger') return lower
  const match = RE_EXPORT_LENGTH.exec(trimmed)
  if (!match) return undefined
  const value = Number(match[1])
  const unit = (match[2] ?? 'px').toLowerCase()
  if (!Number.isFinite(value) || value <= 0) return undefined
  if (unit === 'px') {
    if (value < 1 || value > 1024) return undefined
    return `${formatExportNumber(value)}px`
  }
  if (unit === 'em' || unit === 'rem') {
    if (value < 0.1 || value > 16) return undefined
    return `${formatExportNumber(value)}${unit}`
  }
  if (unit === '%') {
    if (value < 10 || value > 1000) return undefined
    return `${formatExportNumber(value)}%`
  }
  return undefined
}

function parseExportFontWeight(raw: string): string | undefined {
  const trimmed = raw.trim().toLowerCase()
  if (trimmed === 'normal' || trimmed === 'bold' || trimmed === 'bolder' || trimmed === 'lighter') {
    return trimmed
  }
  if (/^[1-9]\d{2}$/.test(trimmed) || trimmed === '1000') {
    const num = Number(trimmed)
    if (num >= 100 && num <= 1000) return String(num)
  }
  return undefined
}

function parseExportDashArray(raw: string): string | undefined {
  const trimmed = raw.trim()
  if (trimmed.toLowerCase() === 'none') return 'none'
  if (trimmed === '' || trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) {
    return undefined
  }
  const tokens = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (tokens.length === 0 || tokens.length > 64) return undefined
  const out: string[] = []
  for (const token of tokens) {
    const value = parseExportNumber(token)
    if (value === undefined || value < 0 || value > MAX_EXPORT_COORD) return undefined
    out.push(formatExportNumber(value))
  }
  return out.join(' ')
}

function validateExportPresentationProp(
  name: string,
  raw: string,
  ctx: MermaidExportContext,
): string | undefined {
  if (raw.length > MAX_EXPORT_ATTR_LEN) return undefined
  const trimmed = raw.trim()
  if (name === 'fill' || name === 'stroke') return parseExportPaint(trimmed, true, true, ctx)
  if (name === 'color' || name === 'stop-color') return parseExportPaint(trimmed, false, false, ctx)
  if (name === 'marker-start' || name === 'marker-mid' || name === 'marker-end') {
    return parseExportUrlRef(trimmed, 'marker', ctx)
  }
  if (name === 'clip-path') return parseExportUrlRef(trimmed, 'clipPath', ctx)
  if (MERMAID_OPACITY_ATTRS.has(name)) {
    const alpha = parseExportAlpha(trimmed)
    return alpha === undefined ? undefined : formatExportNumber(alpha)
  }
  if (name === 'fill-rule') return MERMAID_FILL_RULES.has(trimmed) ? trimmed : undefined
  if (name === 'stroke-width') return parseExportLength(trimmed, false, ['px'])
  if (name === 'stroke-linecap') return MERMAID_LINE_CAPS.has(trimmed) ? trimmed : undefined
  if (name === 'stroke-linejoin') return MERMAID_LINE_JOINS.has(trimmed) ? trimmed : undefined
  if (name === 'stroke-miterlimit') {
    const num = parseExportNumber(trimmed)
    return num !== undefined && num >= 1 && num <= 100 ? formatExportNumber(num) : undefined
  }
  if (name === 'stroke-dasharray') return parseExportDashArray(trimmed)
  if (name === 'stroke-dashoffset') return parseExportLength(trimmed, true, ['px'])
  if (name === 'font-family') return sanitizeExportFontFamily(trimmed)
  if (name === 'font-size') return parseExportFontSize(trimmed)
  if (name === 'font-weight') return parseExportFontWeight(trimmed)
  if (name === 'font-style') {
    const lower = trimmed.toLowerCase()
    return MERMAID_FONT_STYLES.has(lower) ? lower : undefined
  }
  if (name === 'text-anchor') return MERMAID_TEXT_ANCHORS.has(trimmed) ? trimmed : undefined
  if (name === 'dominant-baseline') return MERMAID_DOMINANT_BASELINES.has(trimmed) ? trimmed : undefined
  if (name === 'baseline-shift') {
    const lower = trimmed.toLowerCase()
    if (lower === 'baseline' || lower === 'sub' || lower === 'super') return lower
    return parseExportLength(trimmed, true, ['px', 'em', '%'])
  }
  if (name === 'text-decoration') {
    const tokens = trimmed.toLowerCase().split(/\s+/).filter(Boolean)
    if (tokens.length === 0 || tokens.some((token) => !MERMAID_TEXT_DECORATIONS.has(token))) {
      return undefined
    }
    return tokens.join(' ')
  }
  if (name === 'letter-spacing' || name === 'word-spacing') {
    if (trimmed.toLowerCase() === 'normal') return 'normal'
    return parseExportLength(trimmed, true, ['px', 'em', 'rem'])
  }
  if (name === 'direction') {
    const lower = trimmed.toLowerCase()
    return MERMAID_DIRECTIONS.has(lower) ? lower : undefined
  }
  return undefined
}

function parseExportStyleAttr(
  raw: string,
  tag: string,
  isRoot: boolean,
  out: Map<string, string>,
  ctx: MermaidExportContext,
): boolean {
  if (raw.length > MAX_EXPORT_STYLE_LEN) return false
  if (raw.includes('/*') || raw.includes('\\') || raw.includes('{') || raw.includes('}')) return false
  const lower = raw.toLowerCase()
  if (lower.includes('!important') || lower.includes('var(') || lower.includes('calc(')) return false
  if (lower.includes('expression(') || lower.includes('@') || lower.includes('image-set')) return false
  for (const part of raw.split(';')) {
    const trimmed = part.trim()
    if (trimmed === '') continue
    const colon = trimmed.indexOf(':')
    if (colon <= 0) return false
    const prop = trimmed.slice(0, colon).trim().toLowerCase()
    const val = trimmed.slice(colon + 1).trim()
    if (val === '' || val.length > MAX_EXPORT_ATTR_LEN) return false
    if (isRoot && prop === 'max-width' && val === '100%') continue
    if (isRoot && prop === 'height' && val.toLowerCase() === 'auto') continue
    if (prop === 'text-transform' && val.toLowerCase() === 'none') continue
    if (prop === 'font') {
      const match = RE_EXPORT_FONT_SHORTHAND.exec(val)
      if (!match) return false
      const fontStyle = match[1]?.toLowerCase()
      const fontWeight = match[2] ? parseExportFontWeight(match[2]) : undefined
      const fontSize = parseExportFontSize(`${match[3]}${match[4]}`)
      const fontFamily = sanitizeExportFontFamily(match[5]!)
      if (!fontSize || !fontFamily || (match[2] && !fontWeight)) return false
      if (fontStyle) out.set('font-style', fontStyle)
      if (fontWeight) out.set('font-weight', fontWeight)
      out.set('font-size', fontSize)
      out.set('font-family', fontFamily)
      continue
    }
    if ((prop === 'rx' || prop === 'ry') && tag === 'rect') {
      const parsed = parseExportLength(val, false, ['px', '%'])
      if (parsed === undefined) return false
      out.set(prop, parsed)
      continue
    }
    const isStop = tag === 'stop' && MERMAID_STOP_ATTRS.has(prop)
    const isPres = MERMAID_PRESENTATION_HOSTS.has(tag) && MERMAID_PRESENTATION_ATTRS.has(prop)
    if (!isStop && !isPres) return false
    const validated = validateExportPresentationProp(prop, val, ctx)
    if (validated === undefined) return false
    out.set(prop, validated)
  }
  return true
}

function parseExportTransform(raw: string): string | undefined {
  if (raw.length > MAX_EXPORT_ATTR_LEN) return undefined
  const text = raw.trim()
  if (text === '') return ''
  let pos = 0
  let opCount = 0
  const normalized: string[] = []
  while (pos < text.length) {
    if (opCount > 0) {
      RE_EXPORT_TRANSFORM_SEP.lastIndex = pos
      if (!RE_EXPORT_TRANSFORM_SEP.exec(text)) return undefined
      pos = RE_EXPORT_TRANSFORM_SEP.lastIndex
      if (pos >= text.length) return undefined
    }
    RE_EXPORT_TRANSFORM_OP.lastIndex = pos
    const match = RE_EXPORT_TRANSFORM_OP.exec(text)
    if (!match) return undefined
    pos = RE_EXPORT_TRANSFORM_OP.lastIndex
    opCount += 1
    if (opCount > MAX_EXPORT_TRANSFORM_OPS) return undefined
    const fn = match[1]!
    if (!MERMAID_TRANSFORM_FNS.has(fn)) return undefined
    const argStr = match[2]!.trim()
    if (argStr === '' || argStr.startsWith(',') || argStr.endsWith(',') || /,\s*,/.test(argStr)) {
      return undefined
    }
    const args = argStr.split(/(?:\s*,\s*|\s+)/).map(parseExportNumber)
    if (args.some((n) => n === undefined || Math.abs(n) > MAX_EXPORT_COORD)) return undefined
    const nums = args as number[]
    const validCount =
      (fn === 'translate' && (nums.length === 1 || nums.length === 2)) ||
      (fn === 'rotate' && (nums.length === 1 || nums.length === 3)) ||
      (fn === 'scale' && (nums.length === 1 || nums.length === 2)) ||
      ((fn === 'skewX' || fn === 'skewY') && nums.length === 1 && Math.abs(nums[0]!) < 89.9) ||
      (fn === 'matrix' && nums.length === 6)
    if (!validCount) return undefined
    normalized.push(`${fn}(${nums.map(formatExportNumber).join(' ')})`)
  }
  return normalized.join(' ')
}

function skipExportPathSep(d: string, start: number): number {
  let pos = start
  while (pos < d.length && /[\s,]/.test(d[pos]!)) pos += 1
  return pos
}

function readExportPathSegment(
  d: string,
  start: number,
  cmd: string,
  ctx: MermaidExportContext,
): number | undefined {
  const arity = EXPORT_PATH_ARITY[cmd]
  if (arity === undefined) return undefined
  let pos = start
  for (let i = 0; i < arity; i += 1) {
    pos = skipExportPathSep(d, pos)
    if (pos >= d.length) return undefined
    if ((cmd === 'A' || cmd === 'a') && (i === 3 || i === 4)) {
      const ch = d[pos]
      if (ch !== '0' && ch !== '1') return undefined
      pos += 1
    } else {
      RE_EXPORT_PATH_NUMBER.lastIndex = pos
      const match = RE_EXPORT_PATH_NUMBER.exec(d)
      if (!match) return undefined
      const value = Number(match[0])
      if (!Number.isFinite(value) || Math.abs(value) > MAX_EXPORT_COORD) return undefined
      pos = RE_EXPORT_PATH_NUMBER.lastIndex
    }
    ctx.totalPathNumbers += 1
    if (ctx.totalPathNumbers > MAX_EXPORT_PATH_NUMBERS) return undefined
  }
  return pos
}

function validateExportPathData(raw: string, ctx: MermaidExportContext): string | undefined {
  ctx.totalPathBytes += raw.length
  if (ctx.totalPathBytes > MAX_EXPORT_PATH_BYTES) return undefined
  const d = raw.trim()
  if (d === '') return ''
  let pos = 0
  let cmd = ''
  let firstCmd = true
  while (pos < d.length) {
    pos = skipExportPathSep(d, pos)
    if (pos >= d.length) break
    const ch = d[pos]!
    if (Object.prototype.hasOwnProperty.call(EXPORT_PATH_ARITY, ch)) {
      if (firstCmd && ch !== 'M' && ch !== 'm') return undefined
      firstCmd = false
      cmd = ch
      pos += 1
      if (cmd === 'Z' || cmd === 'z') continue
      const nextPos = readExportPathSegment(d, pos, cmd, ctx)
      if (nextPos === undefined) return undefined
      pos = nextPos
      if (cmd === 'M') cmd = 'L'
      if (cmd === 'm') cmd = 'l'
      continue
    }
    if (cmd === '' || cmd === 'Z' || cmd === 'z') return undefined
    const nextPos = readExportPathSegment(d, pos, cmd, ctx)
    if (nextPos === undefined) return undefined
    pos = nextPos
  }
  return d
}

function validateExportPoints(raw: string, ctx: MermaidExportContext): string | undefined {
  ctx.totalPathBytes += raw.length
  if (ctx.totalPathBytes > MAX_EXPORT_PATH_BYTES) return undefined
  const trimmed = raw.trim()
  if (trimmed === '') return ''
  if (trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) return undefined
  const tokens = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (tokens.length % 2 !== 0) return undefined
  ctx.totalPathNumbers += tokens.length
  if (ctx.totalPathNumbers > MAX_EXPORT_PATH_NUMBERS) return undefined
  const out: string[] = []
  for (const token of tokens) {
    const value = parseExportNumber(token)
    if (value === undefined || Math.abs(value) > MAX_EXPORT_COORD) return undefined
    out.push(formatExportNumber(value))
  }
  return out.join(' ')
}

function validateExportSpecificAttr(
  tag: string,
  name: string,
  value: string,
  ctx: MermaidExportContext,
): string | undefined {
  if (name === 'id') {
    const trimmed = value.trim()
    return RE_EXPORT_SAFE_ID.test(trimmed) ? trimmed : undefined
  }
  if (name === 'viewBox') return parseExportViewBox(value)
  if (name === 'preserveAspectRatio') {
    const normalized = value.trim().replace(/\s+/g, ' ')
    return RE_EXPORT_PAR.test(normalized) ? normalized : undefined
  }
  if (name === 'overflow') {
    const lower = value.trim().toLowerCase()
    return MERMAID_OVERFLOWS.has(lower) ? lower : undefined
  }
  if (name === 'transform' || name === 'gradientTransform') return parseExportTransform(value)
  if (name === 'd') return validateExportPathData(value, ctx)
  if (name === 'points') return validateExportPoints(value, ctx)
  if (name === 'offset') {
    const trimmed = value.trim()
    if (trimmed.endsWith('%')) {
      const pct = parseExportNumber(trimmed.slice(0, -1))
      return pct !== undefined && pct >= 0 && pct <= 100 ? `${formatExportNumber(pct)}%` : undefined
    }
    const num = parseExportNumber(trimmed)
    return num !== undefined && num >= 0 && num <= 1 ? formatExportNumber(num) : undefined
  }
  if (name === 'gradientUnits' || name === 'clipPathUnits') {
    const trimmed = value.trim()
    return MERMAID_UNITS.has(trimmed) ? trimmed : undefined
  }
  if (name === 'markerUnits') {
    const trimmed = value.trim()
    return MERMAID_MARKER_UNITS.has(trimmed) ? trimmed : undefined
  }
  if (name === 'spreadMethod') {
    const trimmed = value.trim()
    return MERMAID_SPREAD_METHODS.has(trimmed) ? trimmed : undefined
  }
  if (name === 'orient') {
    const trimmed = value.trim()
    if (trimmed === 'auto' || trimmed === 'auto-start-reverse') return trimmed
    const match = RE_EXPORT_ANGLE.exec(trimmed)
    if (!match) return undefined
    const num = Number(match[1])
    if (!Number.isFinite(num) || Math.abs(num) > MAX_EXPORT_COORD) return undefined
    return `${formatExportNumber(num)}${(match[2] ?? '').toLowerCase()}`
  }
  if (name === 'refX') {
    const trimmed = value.trim()
    if (MERMAID_MARKER_REFX_KEYWORDS.has(trimmed)) return trimmed
    return parseExportLength(trimmed, true, ['px'])
  }
  if (name === 'refY') {
    const trimmed = value.trim()
    if (MERMAID_MARKER_REFY_KEYWORDS.has(trimmed)) return trimmed
    return parseExportLength(trimmed, true, ['px'])
  }
  if (tag === 'text' || tag === 'tspan') {
    if (name === 'x' || name === 'y' || name === 'dx' || name === 'dy') {
      return parseExportCoordList(value, ['px', 'em', 'rem', '%'])
    }
    if (name === 'textLength') return parseExportLength(value, false, ['px', '%'])
  }
  if (MERMAID_NON_NEGATIVE_LENGTHS.has(name)) return parseExportLength(value, false, ['px', '%'])
  if (MERMAID_SIGNED_LENGTHS.has(name)) return parseExportLength(value, true, ['px', '%'])
  return undefined
}

function recordMermaidId(tag: string, id: string, ctx: MermaidExportContext): void {
  if (ctx.seenIds.has(id)) ctx.duplicateIds.add(id)
  ctx.seenIds.add(id)
  if (tag === 'linearGradient' || tag === 'radialGradient') ctx.gradientIds.add(id)
  else if (tag === 'marker') ctx.markerIds.add(id)
  else if (tag === 'clipPath') ctx.clipPathIds.add(id)
}

function validateMermaidElement(
  el: Element,
  isRoot: boolean,
  parentTag: string | undefined,
  depth: number,
  ctx: MermaidExportContext,
): boolean {
  if (depth > MAX_EXPORT_DEPTH) return false
  ctx.elementCount += 1
  if (ctx.elementCount > MAX_EXPORT_ELEMENTS) return false
  const tag = el.tagName
  if (el.prefix !== null || tag.includes(':')) return false
  if (el.namespaceURI !== null && el.namespaceURI !== '' && el.namespaceURI !== SVG_NS) return false
  if (!MERMAID_ALLOWED_ELEMENTS.has(tag)) return false
  if (tag === 'stop' && parentTag !== 'linearGradient' && parentTag !== 'radialGradient') return false

  const resolved = new Map<string, string>()
  let inlineStyle: string | undefined
  const allowedSpecific = MERMAID_ELEMENT_ATTRS[tag]
  const isPresHost = MERMAID_PRESENTATION_HOSTS.has(tag)
  const isStop = tag === 'stop'

  for (const attr of Array.from(el.attributes)) {
    const name = attr.name
    const lower = name.toLowerCase()
    if (name === 'xmlns') {
      if (!isRoot || attr.value !== SVG_NS) return false
      continue
    }
    if (name === 'xml:space') {
      if ((tag !== 'text' && tag !== 'tspan') || !MERMAID_XML_SPACE.has(attr.value)) return false
      resolved.set('xml:space', attr.value)
      continue
    }
    if (name.includes(':') || lower.startsWith('on') || lower === 'href' || lower === 'data-href') {
      return false
    }
    if (MERMAID_DROPPED_METADATA_ATTRS.has(name)) {
      if (attr.value.length > MAX_EXPORT_ATTR_LEN || RE_EXPORT_FORBIDDEN_META.test(attr.value)) return false
      continue
    }
    if (name === 'style') {
      if (!allowedSpecific?.has('style')) return false
      inlineStyle = attr.value
      continue
    }
    if ((isPresHost && MERMAID_PRESENTATION_ATTRS.has(name)) || (isStop && MERMAID_STOP_ATTRS.has(name))) {
      const validated = validateExportPresentationProp(name, attr.value, ctx)
      if (validated === undefined) return false
      resolved.set(name, validated)
      continue
    }
    if (!allowedSpecific?.has(name)) return false
    const checked = validateExportSpecificAttr(tag, name, attr.value, ctx)
    if (checked === undefined) return false
    if (checked !== '') resolved.set(name, checked)
  }

  if (inlineStyle !== undefined && inlineStyle.trim() !== '') {
    if (!parseExportStyleAttr(inlineStyle, tag, isRoot, resolved, ctx)) return false
  }

  const id = resolved.get('id')
  if (id !== undefined) recordMermaidId(tag, id, ctx)
  ctx.resolvedAttrs.set(el, resolved)

  for (const child of Array.from(el.childNodes)) {
    if (child.nodeType === 8) continue
    if (child.nodeType === 3 || child.nodeType === 4) continue
    if (child.nodeType !== 1 || MERMAID_TEXT_ONLY_ELEMENTS.has(tag)) return false
    if (!validateMermaidElement(child as Element, false, tag, depth + 1, ctx)) return false
  }
  return true
}

function hasValidRootDimensions(attrs: Map<string, string>): boolean {
  const w = attrs.get('width')
  const h = attrs.get('height')
  if (w !== undefined && !w.endsWith('%')) {
    const wn = Number(w)
    if (!Number.isFinite(wn) || wn <= 0) return false
  }
  if (h !== undefined && !h.endsWith('%')) {
    const hn = Number(h)
    if (!Number.isFinite(hn) || hn <= 0) return false
  }
  if (attrs.has('viewBox')) return true
  return w !== undefined && h !== undefined && !w.endsWith('%') && !h.endsWith('%')
}

function validateMermaidRefs(ctx: MermaidExportContext): boolean {
  for (const ref of ctx.refs) {
    if (ctx.duplicateIds.has(ref.id)) return false
    if (ref.kind === 'gradient' && !ctx.gradientIds.has(ref.id)) return false
    if (ref.kind === 'marker' && !ctx.markerIds.has(ref.id)) return false
    if (ref.kind === 'clipPath' && !ctx.clipPathIds.has(ref.id)) return false
  }
  return true
}

function rebuildMermaidElement(
  outDoc: XMLDocument,
  sourceEl: Element,
  ctx: MermaidExportContext,
  targetEl?: Element,
): Element {
  const outEl = targetEl ?? outDoc.createElementNS(SVG_NS, sourceEl.tagName)
  const attrs = ctx.resolvedAttrs.get(sourceEl)
  if (attrs) {
    for (const [name, value] of attrs) {
      outEl.setAttribute(name, value)
    }
  }
  for (const child of Array.from(sourceEl.childNodes)) {
    if (child.nodeType === 1) {
      outEl.appendChild(rebuildMermaidElement(outDoc, child as Element, ctx))
    } else if (child.nodeType === 3 || child.nodeType === 4) {
      const text = child.nodeValue ?? ''
      if (text !== '') outEl.appendChild(outDoc.createTextNode(text))
    }
  }
  return outEl
}

export function safeMermaidExport(svg: string): string | undefined {
  if (typeof svg !== 'string' || svg.trim() === '') return undefined
  if (svg.length > MAX_EXPORT_BYTES || EXPORT_UTF8.encode(svg).byteLength > MAX_EXPORT_BYTES) {
    return undefined
  }
  if (svg.includes('\u0000') || hasInvalidExportXmlChars(svg)) return undefined
  const body = stripSafeXmlDeclaration(svg)
  if (body === undefined || !validateExportMarkupSafety(body)) return undefined

  try {
    const doc = new DOMParser().parseFromString(body, 'image/svg+xml')
    if (doc.doctype !== null) return undefined
    if (doc.getElementsByTagName('parsererror').length > 0) return undefined
    if (doc.getElementsByTagNameNS('*', 'parsererror').length > 0) return undefined

    let rootCount = 0
    for (const child of Array.from(doc.childNodes)) {
      if (child.nodeType === 7 || child.nodeType === 10) return undefined
      if (child.nodeType === 1) rootCount += 1
    }
    if (rootCount !== 1) return undefined

    const root = doc.documentElement
    if (!root || root.tagName !== 'svg' || root.localName !== 'svg' || root.prefix !== null) {
      return undefined
    }

    const ctx: MermaidExportContext = {
      elementCount: 0,
      totalPathBytes: 0,
      totalPathNumbers: 0,
      gradientIds: new Set<string>(),
      markerIds: new Set<string>(),
      clipPathIds: new Set<string>(),
      duplicateIds: new Set<string>(),
      seenIds: new Set<string>(),
      refs: [],
      resolvedAttrs: new WeakMap<Element, Map<string, string>>(),
    }

    if (!validateMermaidElement(root, true, undefined, 0, ctx)) return undefined
    const rootAttrs = ctx.resolvedAttrs.get(root)
    if (!rootAttrs || !hasValidRootDimensions(rootAttrs)) return undefined
    if (!validateMermaidRefs(ctx)) return undefined

    const outDoc = document.implementation.createDocument(SVG_NS, 'svg', null)
    const outRoot = outDoc.documentElement ?? outDoc.createElementNS(SVG_NS, 'svg')
    while (outRoot.firstChild) outRoot.removeChild(outRoot.firstChild)
    for (const attr of Array.from(outRoot.attributes)) outRoot.removeAttribute(attr.name)
    rebuildMermaidElement(outDoc, root, ctx, outRoot)

    const serializer = new XMLSerializer()
    let xml = serializer.serializeToString(outRoot)
    const openTagEnd = xml.indexOf('>')
    if (openTagEnd < 0) return undefined
    if (!xml.slice(0, openTagEnd).includes(`xmlns="${SVG_NS}"`)) {
      outRoot.setAttribute('xmlns', SVG_NS)
      xml = serializer.serializeToString(outRoot)
    }
    if (xml.includes('xmlns=""')) return undefined
    if (EXPORT_UTF8.encode(xml).byteLength > MAX_EXPORT_BYTES) return undefined
    return xml
  } catch {
    return undefined
  }
}
