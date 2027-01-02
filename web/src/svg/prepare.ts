// Static SVG sanitization, normalization, and streaming prefix completion for WebUI preview.

export type SvgPreview =
  | { ok: true; svg: string; width: number; height: number }
  | { ok: false; reason: 'invalid' | 'unsupported' | 'limit' }

type FailReason = 'invalid' | 'unsupported' | 'limit'

const SVG_NS = 'http://www.w3.org/2000/svg'
const XLINK_NS = 'http://www.w3.org/1999/xlink'

const MAX_SOURCE_BYTES = 256 * 1024
const MAX_OUTPUT_BYTES = 512 * 1024
const MAX_ELEMENTS = 2048
const MAX_DEPTH = 32
const MAX_ATTRS_PER_ELEMENT = 64
const MAX_ATTR_VALUE_LENGTH = 4096
const MAX_STYLE_VALUE_LENGTH = 2048
const MAX_CSS_BYTES = 16 * 1024
const MAX_CSS_RULES = 128
const MAX_PATH_BYTES = 64 * 1024
const MAX_PATH_NUMBERS = 16384
const MAX_COORD = 1e6
const MAX_TRANSFORM_OPS = 16
const MAX_TRANSFORM_SCALE = 1024
const MAX_STROKE_WIDTH = 1024
const MIN_FONT_SIZE = 1
const MAX_FONT_SIZE = 1024
const MIN_DIM = 1
const MAX_DIM = 4096
const MAX_AREA = 8_388_608
const MAX_ASPECT_RATIO = 64
const MAX_DASHARRAY_VALUES = 64
const MAX_FONT_FAMILIES = 16

const UTF8_ENCODER = new TextEncoder()

const ALLOWED_ELEMENTS = new Set([
  'svg',
  'g',
  'defs',
  'title',
  'desc',
  'style',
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
])

const VISIBLE_STREAMING_ELEMENTS = new Set([
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'path',
  'text',
])

const BLOCKING_STREAMING_CONTAINERS = new Set(['defs', 'style', 'linearGradient', 'radialGradient'])

const TEXT_ONLY_ELEMENTS = new Set(['style', 'title', 'desc'])

const PRESENTATION_ATTRS = new Set([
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
  'font-family',
  'font-size',
  'font-weight',
  'font-style',
  'text-anchor',
  'dominant-baseline',
])

const STOP_PRESENTATION_ATTRS = new Set(['stop-color', 'stop-opacity'])

const OPACITY_ATTRS = new Set(['fill-opacity', 'stroke-opacity', 'opacity', 'stop-opacity'])

const LINEAR_GRADIENT_ATTRS = new Set([
  'id',
  'x1',
  'y1',
  'x2',
  'y2',
  'gradientUnits',
  'gradientTransform',
  'spreadMethod',
])

const RADIAL_GRADIENT_ATTRS = new Set([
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
])

const ELEMENT_SPECIFIC_ATTRS: Readonly<Record<string, ReadonlySet<string>>> = {
  svg: new Set(['viewBox', 'width', 'height', 'preserveAspectRatio', 'id', 'class', 'style']),
  g: new Set(['id', 'class', 'style', 'transform']),
  defs: new Set(['id']),
  title: new Set(['id']),
  desc: new Set(['id']),
  style: new Set(['id', 'type']),
  rect: new Set(['id', 'class', 'style', 'transform', 'x', 'y', 'width', 'height', 'rx', 'ry']),
  circle: new Set(['id', 'class', 'style', 'transform', 'cx', 'cy', 'r']),
  ellipse: new Set(['id', 'class', 'style', 'transform', 'cx', 'cy', 'rx', 'ry']),
  line: new Set(['id', 'class', 'style', 'transform', 'x1', 'y1', 'x2', 'y2']),
  polyline: new Set(['id', 'class', 'style', 'transform', 'points']),
  polygon: new Set(['id', 'class', 'style', 'transform', 'points']),
  path: new Set(['id', 'class', 'style', 'transform', 'd']),
  text: new Set(['id', 'class', 'style', 'transform', 'x', 'y', 'dx', 'dy', 'textLength']),
  tspan: new Set(['id', 'class', 'style', 'x', 'y', 'dx', 'dy']),
  linearGradient: LINEAR_GRADIENT_ATTRS,
  radialGradient: RADIAL_GRADIENT_ATTRS,
  stop: new Set(['id', 'class', 'style', 'offset']),
}

const PRESENTATION_HOST_ELEMENTS = new Set([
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
])

const GRAPHICS_ELEMENTS = new Set([
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'path',
  'text',
  'tspan',
])

const NAMED_COLORS: Readonly<Record<string, string>> = {
  aliceblue: '#f0f8ff',
  antiquewhite: '#faebd7',
  aqua: '#00ffff',
  aquamarine: '#7fffd4',
  azure: '#f0ffff',
  beige: '#f5f5dc',
  bisque: '#ffe4c4',
  black: '#000000',
  blue: '#0000ff',
  blueviolet: '#8a2be2',
  brown: '#a52a2a',
  burlywood: '#deb887',
  cadetblue: '#5f9ea0',
  chartreuse: '#7fff00',
  chocolate: '#d2691e',
  coral: '#ff7f50',
  cornflowerblue: '#6495ed',
  crimson: '#dc143c',
  cyan: '#00ffff',
  darkblue: '#00008b',
  darkcyan: '#008b8b',
  darkgray: '#a9a9a9',
  darkgreen: '#006400',
  darkgrey: '#a9a9a9',
  darkmagenta: '#8b008b',
  darkorange: '#ff8c00',
  darkred: '#8b0000',
  darkslategray: '#2f4f4f',
  darkslategrey: '#2f4f4f',
  darkviolet: '#9400d3',
  deeppink: '#ff1493',
  deepskyblue: '#00bfff',
  dimgray: '#696969',
  dimgrey: '#696969',
  dodgerblue: '#1e90ff',
  firebrick: '#b22222',
  forestgreen: '#228b22',
  fuchsia: '#ff00ff',
  gainsboro: '#dcdcdc',
  gold: '#ffd700',
  goldenrod: '#daa520',
  gray: '#808080',
  green: '#008000',
  greenyellow: '#adff2f',
  grey: '#808080',
  hotpink: '#ff69b4',
  indianred: '#cd5c5c',
  indigo: '#4b0082',
  ivory: '#fffff0',
  khaki: '#f0e68c',
  lavender: '#e6e6fa',
  lightblue: '#add8e6',
  lightcoral: '#f08080',
  lightcyan: '#e0ffff',
  lightgray: '#d3d3d3',
  lightgreen: '#90ee90',
  lightgrey: '#d3d3d3',
  lightpink: '#ffb6c1',
  lightsalmon: '#ffa07a',
  lightseagreen: '#20b2aa',
  lightskyblue: '#87cefa',
  lightslategray: '#778899',
  lightslategrey: '#778899',
  lightsteelblue: '#b0c4de',
  lime: '#00ff00',
  limegreen: '#32cd32',
  linen: '#faf0e6',
  magenta: '#ff00ff',
  maroon: '#800000',
  mediumblue: '#0000cd',
  mediumorchid: '#ba55d3',
  mediumpurple: '#9370db',
  mediumseagreen: '#3cb371',
  mediumslateblue: '#7b68ee',
  mediumvioletred: '#c71585',
  midnightblue: '#191970',
  navy: '#000080',
  olive: '#808000',
  olivedrab: '#6b8e23',
  orange: '#ffa500',
  orangered: '#ff4500',
  orchid: '#da70d6',
  palegreen: '#98fb98',
  paleturquoise: '#afeeee',
  peru: '#cd853f',
  pink: '#ffc0cb',
  plum: '#dda0dd',
  purple: '#800080',
  rebeccapurple: '#663399',
  red: '#ff0000',
  rosybrown: '#bc8f8f',
  royalblue: '#4169e1',
  saddlebrown: '#8b4513',
  salmon: '#fa8072',
  sandybrown: '#f4a460',
  seagreen: '#2e8b57',
  sienna: '#a0522d',
  silver: '#c0c0c0',
  skyblue: '#87ceeb',
  slateblue: '#6a5acd',
  slategray: '#708090',
  slategrey: '#708090',
  snow: '#fffafa',
  springgreen: '#00ff7f',
  steelblue: '#4682b4',
  tan: '#d2b48c',
  teal: '#008080',
  thistle: '#d8bfd8',
  tomato: '#ff6347',
  turquoise: '#40e0d0',
  violet: '#ee82ee',
  wheat: '#f5deb3',
  white: '#ffffff',
  whitesmoke: '#f5f5f5',
  yellow: '#ffff00',
  yellowgreen: '#9acd32',
}

const RE_STRICT_NUMBER = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/
const RE_POSITIVE_DIM = /^([+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)(px)?$/
const RE_LENGTH_PX_PCT = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)(px|%)?$/
const RE_PATH_NUMBER = /[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?/y
const RE_SAFE_ID = /^[A-Za-z_][A-Za-z0-9_.:-]{0,127}$/
const RE_CSS_IDENT = /^[A-Za-z_-][A-Za-z0-9_-]*$/
const RE_XML_NAME = /^[A-Za-z_][A-Za-z0-9_.:-]*$/
const RE_URL_FRAGMENT = /^url\(\s*#([A-Za-z_][A-Za-z0-9_.:-]{0,127})\s*\)$/
const RE_TRANSFORM_OP = /([a-zA-Z]{1,16})\s*\(([^()]*)\)/y
const RE_TRANSFORM_SEP = /\s*(?:,\s*)?/y
const FONT_SHORTHAND_PARTS = [
  '^(?:(normal|italic|oblique)\\s+)?',
  '(?:(normal|bold|[1-9]00)\\s+)?',
  '(\\d+(?:\\.\\d+)?)px',
  '(?:\\s*/\\s*(?:normal|\\d+(?:\\.\\d+)?(?:px)?))?',
  '\\s+(.+)$',
]
const RE_FONT_SHORTHAND = new RegExp(FONT_SHORTHAND_PARTS.join(''), 'i')
const RE_FORBIDDEN_STREAMING = /<!(?:DOCTYPE|ENTITY)\b|<\?xml-stylesheet\b/i

const FILL_RULES = new Set(['nonzero', 'evenodd'])
const LINE_CAPS = new Set(['butt', 'round', 'square'])
const LINE_JOINS = new Set(['miter', 'round', 'bevel'])
const FONT_STYLES = new Set(['normal', 'italic', 'oblique'])
const TEXT_ANCHORS = new Set(['start', 'middle', 'end'])
const DOMINANT_BASELINES = new Set([
  'auto',
  'middle',
  'central',
  'hanging',
  'alphabetic',
  'ideographic',
  'mathematical',
  'text-before-edge',
  'text-after-edge',
])
const GRADIENT_UNITS = new Set(['userSpaceOnUse', 'objectBoundingBox'])
const SPREAD_METHODS = new Set(['pad', 'reflect', 'repeat'])
const NON_NEGATIVE_LENGTH_ATTRS = new Set(['width', 'height', 'rx', 'ry', 'r', 'fr'])
const SIGNED_LENGTH_ATTRS = new Set(['x', 'y', 'cx', 'cy', 'x1', 'y1', 'x2', 'y2', 'fx', 'fy'])

type PaintColor = { kind: 'color'; hex: string; alpha: number }
type PaintValue = { kind: 'none' } | { kind: 'url'; id: string } | PaintColor

interface StyleRule {
  specificity: 1 | 2 | 3
  order: number
  tag: string | undefined
  className: string | undefined
  declarations: ReadonlyMap<string, string>
}

interface InheritedOpacity {
  fillChannel: number
  fillPaintAlpha: number
  fillEmitted: number
  fillGradientId: string | undefined
  strokeChannel: number
  strokePaintAlpha: number
  strokeEmitted: number
  strokeGradientId: string | undefined
}

interface PaintChannelResult {
  channelOpacity: number
  paintAlpha: number
  emitted: number
  gradientId: string | undefined
}

interface SimpleSelector {
  specificity: 1 | 2 | 3
  tag: string | undefined
  className: string | undefined
}

type Matrix2x2 = readonly [number, number, number, number]

const IDENTITY_MATRIX: Matrix2x2 = [1, 0, 0, 1]

interface SizeResolution {
  width: number
  height: number
  viewBox: string
  viewBoxWidth: number
  viewBoxHeight: number
}

interface ValidationContext {
  failReason: FailReason | undefined
  totalPathBytes: number
  totalPathNumbers: number
  totalCssBytes: number
  totalCssRules: number
  gradientIds: Set<string>
  duplicateGradientIds: Set<string>
  usedGradientIds: Set<string>
  gradientTransforms: Map<string, Matrix2x2>
  rules: StyleRule[]
  resolvedAttrs: WeakMap<Element, Map<string, string>>
  elementTransforms: WeakMap<Element, Matrix2x2>
}

function byteLength(text: string): number {
  return UTF8_ENCODER.encode(text).byteLength
}

function formatNumber(value: number): string {
  const rounded = Math.abs(value) < 1e-9 ? 0 : Number(value.toFixed(4))
  return String(rounded)
}

function parseStrictFinite(raw: string): number | undefined {
  const trimmed = raw.trim()
  if (!RE_STRICT_NUMBER.test(trimmed)) return undefined
  const value = Number(trimmed)
  return Number.isFinite(value) ? value : undefined
}

function isXmlWhitespace(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d
}

function isValidXmlCodePoint(cp: number): boolean {
  if (cp === 0x09 || cp === 0x0a || cp === 0x0d) return true
  if (cp >= 0x20 && cp <= 0xd7ff) return true
  if (cp >= 0xe000 && cp <= 0xfffd) return true
  return cp >= 0x10000 && cp <= 0x10ffff
}

function hasInvalidXmlChars(text: string): boolean {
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
    if (!isValidXmlCodePoint(code)) return true
  }
  return false
}

function parseXmlDeclaration(source: string): { body: string } | { fail: FailReason } {
  const text = source.startsWith('\uFEFF') ? source.slice(1) : source
  let pos = 0
  while (pos < text.length && isXmlWhitespace(text.charCodeAt(pos))) pos += 1
  if (!text.startsWith('<?xml', pos)) {
    return { body: text }
  }
  const afterXml = text.charCodeAt(pos + 5)
  if (pos + 5 >= text.length || (!isXmlWhitespace(afterXml) && text[pos + 5] !== '?')) {
    return { fail: 'invalid' }
  }
  const closeIdx = text.indexOf('?>', pos + 5)
  if (closeIdx < 0) return { fail: 'invalid' }
  const inner = text.slice(pos + 5, closeIdx).trim()
  const attrs = new Map<string, string>()
  let cursor = 0
  while (cursor < inner.length) {
    while (cursor < inner.length && isXmlWhitespace(inner.charCodeAt(cursor))) cursor += 1
    if (cursor >= inner.length) break
    const eqIdx = inner.indexOf('=', cursor)
    if (eqIdx < 0) return { fail: 'invalid' }
    const name = inner.slice(cursor, eqIdx).trim()
    if (!/^[a-z]+$/.test(name) || attrs.has(name)) return { fail: 'invalid' }
    cursor = eqIdx + 1
    while (cursor < inner.length && isXmlWhitespace(inner.charCodeAt(cursor))) cursor += 1
    const quote = inner[cursor]
    if (quote !== '"' && quote !== "'") return { fail: 'invalid' }
    const endQuote = inner.indexOf(quote, cursor + 1)
    if (endQuote < 0) return { fail: 'invalid' }
    attrs.set(name, inner.slice(cursor + 1, endQuote))
    cursor = endQuote + 1
  }
  const version = attrs.get('version')
  if (version !== '1.0' && version !== '1.1') return { fail: 'invalid' }
  for (const [key, value] of attrs) {
    if (key === 'version') continue
    if (key === 'encoding') {
      if (value.toLowerCase() !== 'utf-8') return { fail: 'unsupported' }
      continue
    }
    if (key === 'standalone') {
      if (value !== 'yes' && value !== 'no') return { fail: 'invalid' }
      continue
    }
    return { fail: 'invalid' }
  }
  return { body: text.slice(closeIdx + 2) }
}

function validateEntityRefs(text: string): FailReason | undefined {
  let idx = text.indexOf('&')
  while (idx >= 0) {
    const semi = text.indexOf(';', idx + 1)
    if (semi < 0) return 'invalid'
    const ref = text.slice(idx + 1, semi)
    if (ref === 'amp' || ref === 'lt' || ref === 'gt' || ref === 'quot' || ref === 'apos') {
      idx = text.indexOf('&', semi + 1)
      continue
    }
    if (ref.startsWith('#x') || ref.startsWith('#X')) {
      const hex = ref.slice(2)
      if (!/^[0-9a-fA-F]{1,6}$/.test(hex)) return 'invalid'
      const cp = Number.parseInt(hex, 16)
      if (!isValidXmlCodePoint(cp)) return 'invalid'
      idx = text.indexOf('&', semi + 1)
      continue
    }
    if (ref.startsWith('#')) {
      const dec = ref.slice(1)
      if (!/^[0-9]{1,7}$/.test(dec)) return 'invalid'
      const cp = Number.parseInt(dec, 10)
      if (!isValidXmlCodePoint(cp)) return 'invalid'
      idx = text.indexOf('&', semi + 1)
      continue
    }
    return 'unsupported'
  }
  return undefined
}

function skipXmlWhitespace(xml: string, start: number): number {
  let pos = start
  while (pos < xml.length && isXmlWhitespace(xml.charCodeAt(pos))) pos += 1
  return pos
}

function readXmlName(xml: string, start: number): { name: string; next: number } | undefined {
  let end = start
  while (end < xml.length) {
    const ch = xml[end]!
    const isStop = ch === '>' || ch === '/' || ch === '=' || ch === '<'
    if (isXmlWhitespace(ch.charCodeAt(0)) || isStop) break
    end += 1
  }
  const name = xml.slice(start, end)
  if (!RE_XML_NAME.test(name)) return undefined
  return { name, next: end }
}

type AttrScan = { selfClosing: boolean; next: number } | { fail: FailReason }

function maxAttrValueLength(name: string): number {
  if (name === 'd' || name === 'points') return MAX_PATH_BYTES
  if (name === 'style') return MAX_CSS_BYTES
  return MAX_ATTR_VALUE_LENGTH
}

function scanTagAttributes(xml: string, start: number): AttrScan {
  let pos = start
  let attrCount = 0
  const seen = new Set<string>()
  while (pos < xml.length) {
    pos = skipXmlWhitespace(xml, pos)
    if (pos >= xml.length) return { fail: 'invalid' }
    if (xml[pos] === '>') return { selfClosing: false, next: pos + 1 }
    if (xml.startsWith('/>', pos)) return { selfClosing: true, next: pos + 2 }
    const nameMatch = readXmlName(xml, pos)
    if (!nameMatch) return { fail: 'invalid' }
    attrCount += 1
    if (attrCount > MAX_ATTRS_PER_ELEMENT) return { fail: 'limit' }
    if (seen.has(nameMatch.name)) return { fail: 'invalid' }
    seen.add(nameMatch.name)
    pos = skipXmlWhitespace(xml, nameMatch.next)
    if (xml[pos] !== '=') return { fail: 'invalid' }
    pos = skipXmlWhitespace(xml, pos + 1)
    const quote = xml[pos]
    if (quote !== '"' && quote !== "'") return { fail: 'invalid' }
    const closeQuote = xml.indexOf(quote, pos + 1)
    if (closeQuote < 0) return { fail: 'invalid' }
    const attrValue = xml.slice(pos + 1, closeQuote)
    if (attrValue.length > maxAttrValueLength(nameMatch.name)) return { fail: 'limit' }
    if (attrValue.includes('<')) return { fail: 'invalid' }
    const entityErr = validateEntityRefs(attrValue)
    if (entityErr) return { fail: entityErr }
    pos = closeQuote + 1
    const atTagEnd = pos >= xml.length || xml[pos] === '>' || xml.startsWith('/>', pos)
    if (!atTagEnd && !isXmlWhitespace(xml.charCodeAt(pos))) return { fail: 'invalid' }
  }
  return { fail: 'invalid' }
}

function validateXmlStructure(xml: string): FailReason | undefined {
  const stack: string[] = []
  let elementCount = 0
  let rootCount = 0
  let pos = 0

  while (pos < xml.length) {
    const lt = xml.indexOf('<', pos)
    const textEnd = lt < 0 ? xml.length : lt
    if (textEnd > pos) {
      const chunk = xml.slice(pos, textEnd)
      if (stack.length === 0) {
        if (chunk.trim() !== '') return 'invalid'
      } else {
        if (chunk.includes(']]>')) return 'invalid'
        const entityErr = validateEntityRefs(chunk)
        if (entityErr) return entityErr
      }
    }
    if (lt < 0) break

    if (xml.startsWith('<!--', lt)) {
      const close = xml.indexOf('-->', lt + 4)
      if (close < 0) return 'invalid'
      const body = xml.slice(lt + 4, close)
      if (body.includes('--') || body.endsWith('-')) return 'invalid'
      pos = close + 3
      continue
    }

    if (xml.startsWith('<![CDATA[', lt)) {
      if (stack.length === 0) return 'invalid'
      const close = xml.indexOf(']]>', lt + 9)
      if (close < 0) return 'invalid'
      pos = close + 3
      continue
    }

    if (xml.startsWith('<!', lt) || xml.startsWith('<?', lt)) {
      return 'unsupported'
    }

    if (xml.startsWith('</', lt)) {
      const nameMatch = readXmlName(xml, lt + 2)
      if (!nameMatch) return 'invalid'
      const afterName = skipXmlWhitespace(xml, nameMatch.next)
      if (xml[afterName] !== '>') return 'invalid'
      const expected = stack.pop()
      if (expected !== nameMatch.name) return 'invalid'
      pos = afterName + 1
      continue
    }

    const nameMatch = readXmlName(xml, lt + 1)
    if (!nameMatch) return 'invalid'
    if (stack.length === 0) {
      if (rootCount > 0) return 'invalid'
      rootCount += 1
    }
    elementCount += 1
    if (elementCount > MAX_ELEMENTS) return 'limit'
    if (stack.length + 1 > MAX_DEPTH) return 'limit'

    const attrScan = scanTagAttributes(xml, nameMatch.next)
    if ('fail' in attrScan) return attrScan.fail
    if (!attrScan.selfClosing) stack.push(nameMatch.name)
    pos = attrScan.next
  }

  if (stack.length !== 0 || rootCount !== 1) return 'invalid'
  return undefined
}

function readStaticSvg(source: string): XMLDocument | undefined {
  const parser = new DOMParser()
  const doc = parser.parseFromString(source, 'image/svg+xml')
  if (doc.doctype !== null) return undefined
  if (doc.getElementsByTagName('parsererror').length > 0) return undefined
  if (doc.getElementsByTagNameNS('*', 'parsererror').length > 0) return undefined

  let elementChildren = 0
  for (const child of Array.from(doc.childNodes)) {
    if (child.nodeType === 7 || child.nodeType === 10) return undefined
    if (child.nodeType === 1) elementChildren += 1
  }
  if (elementChildren !== 1) return undefined

  const root = doc.documentElement
  if (!root || root.tagName !== 'svg' || root.localName !== 'svg' || root.prefix !== null) {
    return undefined
  }
  return doc
}

interface ViewBox {
  minX: number
  minY: number
  width: number
  height: number
}

function parseViewBox(raw: string): ViewBox | undefined {
  const trimmed = raw.trim()
  if (trimmed === '' || trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) {
    return undefined
  }
  const parts = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (parts.length !== 4) return undefined
  const nums = parts.map(parseStrictFinite)
  const [minX, minY, width, height] = nums
  if (minX === undefined || minY === undefined || width === undefined || height === undefined) {
    return undefined
  }
  if (Math.abs(minX) > MAX_COORD || Math.abs(minY) > MAX_COORD) return undefined
  if (width <= 0 || height <= 0 || width > MAX_COORD || height > MAX_COORD) return undefined
  return { minX, minY, width, height }
}

type RootDim = { kind: 'missing' } | { kind: 'auto' } | { kind: 'px'; value: number } | { kind: 'invalid' }

function parseRootDim(raw: string | null): RootDim {
  if (raw === null) return { kind: 'missing' }
  const trimmed = raw.trim()
  if (trimmed === '100%') return { kind: 'auto' }
  const match = RE_POSITIVE_DIM.exec(trimmed)
  if (!match) return { kind: 'invalid' }
  const value = Number(match[1])
  if (!Number.isFinite(value) || value <= 0) return { kind: 'invalid' }
  return { kind: 'px', value }
}

function resolveSize(root: Element): SizeResolution | { fail: FailReason } {
  const par = root.getAttribute('preserveAspectRatio')
  if (par !== null) {
    const normalizedPar = par.trim().replace(/\s+/g, ' ')
    if (normalizedPar !== 'xMidYMid meet' && normalizedPar !== 'xMidYMid') {
      return { fail: 'unsupported' }
    }
  }

  const rawViewBox = root.getAttribute('viewBox')
  const viewBox = rawViewBox !== null ? parseViewBox(rawViewBox) : undefined
  if (rawViewBox !== null && !viewBox) return { fail: 'invalid' }

  const widthDim = parseRootDim(root.getAttribute('width'))
  const heightDim = parseRootDim(root.getAttribute('height'))
  if (widthDim.kind === 'invalid' || heightDim.kind === 'invalid') return { fail: 'invalid' }

  let width: number
  let height: number
  let outViewBox: string
  let viewBoxWidth: number
  let viewBoxHeight: number

  if (viewBox) {
    const vbX = formatNumber(viewBox.minX)
    const vbY = formatNumber(viewBox.minY)
    const vbW = formatNumber(viewBox.width)
    const vbH = formatNumber(viewBox.height)
    const formattedVbW = Number(vbW)
    const formattedVbH = Number(vbH)
    if (!Number.isFinite(formattedVbW) || formattedVbW <= 0) return { fail: 'invalid' }
    if (!Number.isFinite(formattedVbH) || formattedVbH <= 0) return { fail: 'invalid' }
    outViewBox = `${vbX} ${vbY} ${vbW} ${vbH}`
    viewBoxWidth = formattedVbW
    viewBoxHeight = formattedVbH
    if (widthDim.kind === 'px' && heightDim.kind === 'px') {
      width = widthDim.value
      height = heightDim.value
    } else if (widthDim.kind === 'px') {
      width = widthDim.value
      height = widthDim.value * (viewBox.height / viewBox.width)
    } else if (heightDim.kind === 'px') {
      height = heightDim.value
      width = heightDim.value * (viewBox.width / viewBox.height)
    } else {
      width = viewBox.width
      height = viewBox.height
    }
  } else {
    if (widthDim.kind !== 'px' || heightDim.kind !== 'px') return { fail: 'invalid' }
    width = widthDim.value
    height = heightDim.value
    const outW = formatNumber(width)
    const outH = formatNumber(height)
    const formattedW = Number(outW)
    const formattedH = Number(outH)
    if (!Number.isFinite(formattedW) || formattedW <= 0) return { fail: 'invalid' }
    if (!Number.isFinite(formattedH) || formattedH <= 0) return { fail: 'invalid' }
    outViewBox = `0 0 ${outW} ${outH}`
    viewBoxWidth = formattedW
    viewBoxHeight = formattedH
  }

  if (!Number.isFinite(width) || !Number.isFinite(height)) return { fail: 'invalid' }
  return { width, height, viewBox: outViewBox, viewBoxWidth, viewBoxHeight }
}

function checkDimensionLimits(size: SizeResolution): boolean {
  const { width, height } = size
  if (width < MIN_DIM || height < MIN_DIM || width > MAX_DIM || height > MAX_DIM) return false
  if (width * height > MAX_AREA) return false
  if (width / height > MAX_ASPECT_RATIO || height / width > MAX_ASPECT_RATIO) return false
  return true
}

function parseRgbChannel(raw: string): number | undefined {
  const trimmed = raw.trim()
  if (trimmed.endsWith('%')) {
    const pct = parseStrictFinite(trimmed.slice(0, -1))
    if (pct === undefined || pct < 0 || pct > 100) return undefined
    return Math.round((pct / 100) * 255)
  }
  const num = parseStrictFinite(trimmed)
  if (num === undefined || num < 0 || num > 255) return undefined
  return Math.round(num)
}

function parseAlpha(raw: string): number | undefined {
  const trimmed = raw.trim()
  if (trimmed.endsWith('%')) {
    const pct = parseStrictFinite(trimmed.slice(0, -1))
    if (pct === undefined || pct < 0 || pct > 100) return undefined
    return pct / 100
  }
  const num = parseStrictFinite(trimmed)
  if (num === undefined || num < 0 || num > 1) return undefined
  return num
}

function toHexByte(n: number): string {
  const clamped = Math.min(255, Math.max(0, Math.round(n)))
  return clamped.toString(16).padStart(2, '0')
}

function parseRgbFunction(trimmed: string): PaintValue | undefined {
  if (!trimmed.endsWith(')')) return undefined
  const lower = trimmed.toLowerCase()
  let isRgba: boolean
  let prefixLen: number
  if (lower.startsWith('rgb(')) {
    isRgba = false
    prefixLen = 4
  } else if (lower.startsWith('rgba(')) {
    isRgba = true
    prefixLen = 5
  } else {
    return undefined
  }
  const inner = trimmed.slice(prefixLen, -1)
  if (inner.includes('(') || inner.includes(')')) return undefined
  const parts = inner.split(',')
  if (parts.length !== (isRgba ? 4 : 3)) return undefined
  const r = parseRgbChannel(parts[0]!)
  const g = parseRgbChannel(parts[1]!)
  const b = parseRgbChannel(parts[2]!)
  if (r === undefined || g === undefined || b === undefined) return undefined
  if (!isRgba) {
    return { kind: 'color', hex: `#${toHexByte(r)}${toHexByte(g)}${toHexByte(b)}`, alpha: 1 }
  }
  const a = parseAlpha(parts[3]!)
  if (a === undefined) return undefined
  return { kind: 'color', hex: `#${toHexByte(r)}${toHexByte(g)}${toHexByte(b)}`, alpha: a }
}

function parsePaint(raw: string, allowNone: boolean, allowUrl: boolean): PaintValue | undefined {
  if (raw.length > MAX_STYLE_VALUE_LENGTH) return undefined
  const trimmed = raw.trim()
  const lower = trimmed.toLowerCase()
  if (lower === 'none') {
    return allowNone ? { kind: 'none' } : undefined
  }
  if (lower === 'transparent') {
    return { kind: 'color', hex: '#000000', alpha: 0 }
  }
  if (trimmed.startsWith('#')) {
    const hex = trimmed.slice(1)
    if (/^[0-9a-fA-F]{3}$/.test(hex)) {
      const expanded = `#${hex[0]}${hex[0]}${hex[1]}${hex[1]}${hex[2]}${hex[2]}`.toLowerCase()
      return { kind: 'color', hex: expanded, alpha: 1 }
    }
    if (/^[0-9a-fA-F]{6}$/.test(hex)) {
      return { kind: 'color', hex: `#${hex.toLowerCase()}`, alpha: 1 }
    }
    return undefined
  }
  const named = NAMED_COLORS[lower]
  if (named) {
    return { kind: 'color', hex: named, alpha: 1 }
  }
  const rgb = parseRgbFunction(trimmed)
  if (rgb) return rgb
  if (allowUrl) {
    const urlMatch = RE_URL_FRAGMENT.exec(trimmed)
    if (urlMatch) {
      return { kind: 'url', id: urlMatch[1]! }
    }
  }
  return undefined
}

function sanitizeFontFamily(raw: string): string | undefined {
  const parts: string[] = []
  let cursor = 0
  const text = raw.trim()
  if (text === '') return undefined

  while (cursor < text.length) {
    while (cursor < text.length && isXmlWhitespace(text.charCodeAt(cursor))) cursor += 1
    if (cursor >= text.length) return undefined
    const quote = text[cursor]
    if (quote === "'" || quote === '"') {
      const end = text.indexOf(quote, cursor + 1)
      if (end < 0) return undefined
      const inner = text.slice(cursor + 1, end).trim()
      if (!/^[A-Za-z0-9 _.-]{1,64}$/.test(inner)) return undefined
      parts.push(`'${inner}'`)
      cursor = end + 1
      while (cursor < text.length && isXmlWhitespace(text.charCodeAt(cursor))) cursor += 1
      if (cursor < text.length) {
        if (text[cursor] !== ',') return undefined
        cursor += 1
      }
      continue
    }
    const comma = text.indexOf(',', cursor)
    const slice = (comma < 0 ? text.slice(cursor) : text.slice(cursor, comma)).trim()
    if (!/^[A-Za-z0-9 _-]{1,64}$/.test(slice)) return undefined
    if (slice.toLowerCase().includes('url')) return undefined
    parts.push(slice.includes(' ') ? `'${slice}'` : slice)
    if (comma < 0) break
    cursor = comma + 1
    if (cursor >= text.length) return undefined
  }

  if (parts.length === 0 || parts.length > MAX_FONT_FAMILIES) return undefined
  return parts.join(', ')
}

function parseFontSize(raw: string): string | undefined {
  const match = RE_POSITIVE_DIM.exec(raw.trim())
  if (!match) return undefined
  const value = Number(match[1])
  if (!Number.isFinite(value) || value < MIN_FONT_SIZE || value > MAX_FONT_SIZE) return undefined
  return `${formatNumber(value)}px`
}

function parseFontWeight(raw: string): string | undefined {
  const trimmed = raw.trim().toLowerCase()
  if (trimmed === 'normal' || trimmed === 'bold') return trimmed
  if (/^[1-9]\d{2}$/.test(trimmed) || trimmed === '1000') {
    const n = Number(trimmed)
    if (n >= 100 && n <= 1000) return String(n)
  }
  return undefined
}

function parseStrokeWidth(raw: string): string | undefined {
  const match = RE_POSITIVE_DIM.exec(raw.trim())
  if (!match) return undefined
  const value = Number(match[1])
  if (!Number.isFinite(value) || value < 0 || value > MAX_STROKE_WIDTH) return undefined
  return formatNumber(value)
}

function parseDashArray(raw: string): string | undefined {
  const trimmed = raw.trim()
  if (trimmed.toLowerCase() === 'none') return 'none'
  if (trimmed === '' || trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) {
    return undefined
  }
  const tokens = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (tokens.length === 0 || tokens.length > MAX_DASHARRAY_VALUES) return undefined
  const out: string[] = []
  for (const token of tokens) {
    const value = parseStrictFinite(token)
    if (value === undefined || value < 0 || value > MAX_COORD) return undefined
    out.push(formatNumber(value))
  }
  return out.join(' ')
}

function validateSimplePresentationProp(name: string, raw: string): string | undefined {
  if (raw.length > MAX_STYLE_VALUE_LENGTH) return undefined
  const trimmed = raw.trim()
  if (OPACITY_ATTRS.has(name)) {
    const alpha = parseAlpha(trimmed)
    return alpha === undefined ? undefined : formatNumber(alpha)
  }
  if (name === 'fill-rule') return FILL_RULES.has(trimmed) ? trimmed : undefined
  if (name === 'stroke-width') return parseStrokeWidth(trimmed)
  if (name === 'stroke-linecap') return LINE_CAPS.has(trimmed) ? trimmed : undefined
  if (name === 'stroke-linejoin') return LINE_JOINS.has(trimmed) ? trimmed : undefined
  if (name === 'stroke-miterlimit') {
    const value = parseStrictFinite(trimmed)
    return value !== undefined && value >= 1 && value <= 100 ? formatNumber(value) : undefined
  }
  if (name === 'stroke-dasharray') return parseDashArray(trimmed)
  if (name === 'stroke-dashoffset') {
    const value = parseStrictFinite(trimmed)
    return value !== undefined && Math.abs(value) <= MAX_COORD ? formatNumber(value) : undefined
  }
  if (name === 'font-family') return sanitizeFontFamily(trimmed)
  if (name === 'font-size') return parseFontSize(trimmed)
  if (name === 'font-weight') return parseFontWeight(trimmed)
  if (name === 'font-style') {
    const lower = trimmed.toLowerCase()
    return FONT_STYLES.has(lower) ? lower : undefined
  }
  if (name === 'text-anchor') return TEXT_ANCHORS.has(trimmed) ? trimmed : undefined
  if (name === 'dominant-baseline') return DOMINANT_BASELINES.has(trimmed) ? trimmed : undefined
  return undefined
}

function parseDeclarationBlock(raw: string, out: Map<string, string>): boolean {
  if (raw.length > MAX_CSS_BYTES) return false
  if (raw.includes('/*') || raw.includes('\\') || raw.includes('{') || raw.includes('}')) {
    return false
  }
  const lower = raw.toLowerCase()
  if (lower.includes('!important') || lower.includes('var(') || lower.includes('calc(')) {
    return false
  }
  for (const part of raw.split(';')) {
    const trimmed = part.trim()
    if (trimmed === '') continue
    const colon = trimmed.indexOf(':')
    if (colon <= 0) return false
    const prop = trimmed.slice(0, colon).trim().toLowerCase()
    const val = trimmed.slice(colon + 1).trim()
    if (val === '' || val.length > MAX_STYLE_VALUE_LENGTH) return false

    if (prop === 'font') {
      const match = RE_FONT_SHORTHAND.exec(val)
      if (!match) return false
      const fontStyle = match[1]?.toLowerCase()
      const fontWeight = match[2] ? parseFontWeight(match[2]) : undefined
      const fontSize = parseFontSize(`${match[3]}px`)
      const fontFamily = sanitizeFontFamily(match[4]!)
      if (!fontSize || !fontFamily || (match[2] && !fontWeight)) return false
      if (fontStyle) out.set('font-style', fontStyle)
      if (fontWeight) out.set('font-weight', fontWeight)
      out.set('font-size', fontSize)
      out.set('font-family', fontFamily)
      continue
    }

    if (prop === 'fill' || prop === 'stroke') {
      if (!parsePaint(val, true, true)) return false
      out.set(prop, val)
      continue
    }

    if (prop === 'stop-color') {
      if (!parsePaint(val, false, false)) return false
      out.set(prop, val)
      continue
    }

    if (!PRESENTATION_ATTRS.has(prop) && !STOP_PRESENTATION_ATTRS.has(prop)) {
      return false
    }
    const validated = validateSimplePresentationProp(prop, val)
    if (validated === undefined) return false
    out.set(prop, validated)
  }
  return true
}

function parseStyleSheet(css: string, ctx: ValidationContext): boolean {
  ctx.totalCssBytes += byteLength(css)
  if (ctx.totalCssBytes > MAX_CSS_BYTES) {
    ctx.failReason = 'limit'
    return false
  }
  if (css.includes('/*') || css.includes('\\') || css.includes('@')) {
    ctx.failReason = 'unsupported'
    return false
  }

  let cursor = 0
  while (cursor < css.length) {
    while (cursor < css.length && isXmlWhitespace(css.charCodeAt(cursor))) cursor += 1
    if (cursor >= css.length) break

    const openBrace = css.indexOf('{', cursor)
    if (openBrace < 0) {
      ctx.failReason = 'invalid'
      return false
    }
    const selectorList = css.slice(cursor, openBrace).trim()
    const closeBrace = css.indexOf('}', openBrace + 1)
    if (closeBrace < 0 || selectorList === '') {
      ctx.failReason = 'invalid'
      return false
    }
    const body = css.slice(openBrace + 1, closeBrace)
    const declarations = new Map<string, string>()
    if (!parseDeclarationBlock(body, declarations)) {
      ctx.failReason = 'unsupported'
      return false
    }

    for (const rawSel of selectorList.split(',')) {
      const sel = rawSel.trim()
      if (sel === '') {
        ctx.failReason = 'invalid'
        return false
      }
      ctx.totalCssRules += 1
      if (ctx.totalCssRules > MAX_CSS_RULES) {
        ctx.failReason = 'limit'
        return false
      }
      const parsed = parseSimpleSelector(sel)
      if (!parsed) {
        ctx.failReason = 'unsupported'
        return false
      }
      ctx.rules.push({
        specificity: parsed.specificity,
        order: ctx.rules.length,
        tag: parsed.tag,
        className: parsed.className,
        declarations,
      })
    }

    cursor = closeBrace + 1
  }
  return true
}

function parseSimpleSelector(sel: string): SimpleSelector | undefined {
  if (sel.startsWith('.')) {
    const className = sel.slice(1)
    if (!RE_CSS_IDENT.test(className)) return undefined
    return { specificity: 2, tag: undefined, className }
  }
  const dot = sel.indexOf('.')
  if (dot < 0) {
    if (!ALLOWED_ELEMENTS.has(sel) || sel === 'style') return undefined
    return { specificity: 1, tag: sel, className: undefined }
  }
  const tag = sel.slice(0, dot)
  const className = sel.slice(dot + 1)
  if (!ALLOWED_ELEMENTS.has(tag) || tag === 'style' || !RE_CSS_IDENT.test(className)) return undefined
  return { specificity: 3, tag, className }
}

function parseLength(raw: string, allowNegative: boolean, allowPercent: boolean): string | undefined {
  const match = RE_LENGTH_PX_PCT.exec(raw.trim())
  if (!match) return undefined
  const value = Number(match[1])
  const unit = match[2] ?? ''
  if (!Number.isFinite(value) || Math.abs(value) > MAX_COORD) return undefined
  if (!allowNegative && value < 0) return undefined
  if (unit === '%' && !allowPercent) return undefined
  return unit === '%' ? `${formatNumber(value)}%` : formatNumber(value)
}

function parseCoordList(raw: string): string | undefined {
  const trimmed = raw.trim()
  if (trimmed === '' || trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) {
    return undefined
  }
  const tokens = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (tokens.length > 64) return undefined
  const out: string[] = []
  for (const token of tokens) {
    const parsed = parseLength(token, true, false)
    if (parsed === undefined) return undefined
    out.push(parsed)
  }
  return out.join(' ')
}

function parseStopOffset(raw: string): string | undefined {
  const trimmed = raw.trim()
  if (trimmed.endsWith('%')) {
    const pct = parseStrictFinite(trimmed.slice(0, -1))
    if (pct === undefined || pct < 0 || pct > 100) return undefined
    return `${formatNumber(pct)}%`
  }
  const value = parseStrictFinite(trimmed)
  if (value === undefined || value < 0 || value > 1) return undefined
  return formatNumber(value)
}

interface TransformResult {
  value: string
  matrix: Matrix2x2
}

function multiplyMatrix(m1: Matrix2x2, m2: Matrix2x2): Matrix2x2 {
  const [a1, b1, c1, d1] = m1
  const [a2, b2, c2, d2] = m2
  return [a1 * a2 + c1 * b2, b1 * a2 + d1 * b2, a1 * c2 + c1 * d2, b1 * c2 + d1 * d2]
}

function matrixMaxScale(matrix: Matrix2x2): number {
  const [a, b, c, d] = matrix
  return (Math.hypot(a + d, b - c) + Math.hypot(a - d, b + c)) / 2
}

function parseTransform(
  raw: string,
  parentMatrix: Matrix2x2,
  ctx: ValidationContext,
): TransformResult | undefined {
  if (raw.length > MAX_ATTR_VALUE_LENGTH) {
    ctx.failReason = 'limit'
    return undefined
  }
  const text = raw.trim()
  if (text === '') return { value: '', matrix: parentMatrix }
  let pos = 0
  let opCount = 0
  let localMatrix: Matrix2x2 = IDENTITY_MATRIX
  let currentMatrix: Matrix2x2 = parentMatrix
  const normalized: string[] = []

  while (pos < text.length) {
    if (opCount > 0) {
      RE_TRANSFORM_SEP.lastIndex = pos
      const sepMatch = RE_TRANSFORM_SEP.exec(text)
      if (!sepMatch) return undefined
      pos = RE_TRANSFORM_SEP.lastIndex
      if (pos >= text.length) return undefined
    }

    RE_TRANSFORM_OP.lastIndex = pos
    const match = RE_TRANSFORM_OP.exec(text)
    if (!match) return undefined
    pos = RE_TRANSFORM_OP.lastIndex

    opCount += 1
    if (opCount > MAX_TRANSFORM_OPS) {
      ctx.failReason = 'limit'
      return undefined
    }
    const fn = match[1]!
    const argStr = match[2]!.trim()
    if (argStr === '' || argStr.startsWith(',') || argStr.endsWith(',') || /,\s*,/.test(argStr)) {
      return undefined
    }
    const args = argStr.split(/(?:\s*,\s*|\s+)/).map(parseStrictFinite)
    if (args.some((n) => n === undefined)) return undefined
    const nums = args as number[]
    if (nums.some((n) => Math.abs(n) > MAX_COORD)) {
      ctx.failReason = 'limit'
      return undefined
    }

    const formattedArgs = nums.map(formatNumber)
    const emittedNums = formattedArgs.map(Number)
    if (emittedNums.some((n) => !Number.isFinite(n))) return undefined
    if (emittedNums.some((n) => Math.abs(n) > MAX_COORD)) {
      ctx.failReason = 'limit'
      return undefined
    }

    const opMatrix = validateTransformOp(fn, emittedNums)
    if (!opMatrix) return undefined
    const opScale = matrixMaxScale(opMatrix)
    localMatrix = multiplyMatrix(localMatrix, opMatrix)
    currentMatrix = multiplyMatrix(currentMatrix, opMatrix)
    const localScale = matrixMaxScale(localMatrix)
    const totalScale = matrixMaxScale(currentMatrix)
    if (
      !opMatrix.every(Number.isFinite) ||
      !localMatrix.every(Number.isFinite) ||
      !currentMatrix.every(Number.isFinite) ||
      !Number.isFinite(opScale) ||
      !Number.isFinite(localScale) ||
      !Number.isFinite(totalScale) ||
      opScale > MAX_TRANSFORM_SCALE ||
      localScale > MAX_TRANSFORM_SCALE ||
      totalScale > MAX_TRANSFORM_SCALE
    ) {
      ctx.failReason = 'limit'
      return undefined
    }
    normalized.push(`${fn}(${formattedArgs.join(' ')})`)
  }

  return { value: normalized.join(' '), matrix: currentMatrix }
}

function validateTransformOp(fn: string, nums: number[]): Matrix2x2 | undefined {
  if (fn === 'translate') {
    return nums.length === 1 || nums.length === 2 ? IDENTITY_MATRIX : undefined
  }
  if (fn === 'rotate') {
    if (nums.length !== 1 && nums.length !== 3) return undefined
    const rad = (nums[0]! * Math.PI) / 180
    const cos = Math.cos(rad)
    const sin = Math.sin(rad)
    return [cos, sin, -sin, cos]
  }
  if (fn === 'skewX') {
    if (nums.length !== 1 || Math.abs(nums[0]!) >= 89.9) return undefined
    const rad = (nums[0]! * Math.PI) / 180
    return [1, 0, Math.tan(rad), 1]
  }
  if (fn === 'skewY') {
    if (nums.length !== 1 || Math.abs(nums[0]!) >= 89.9) return undefined
    const rad = (nums[0]! * Math.PI) / 180
    return [1, Math.tan(rad), 0, 1]
  }
  if (fn === 'scale') {
    if (nums.length !== 1 && nums.length !== 2) return undefined
    const sx = nums[0]!
    const sy = nums[1] ?? sx
    return [sx, 0, 0, sy]
  }
  if (fn === 'matrix') {
    if (nums.length !== 6) return undefined
    return [nums[0]!, nums[1]!, nums[2]!, nums[3]!]
  }
  return undefined
}

function validatePoints(raw: string, ctx: ValidationContext): string | undefined {
  ctx.totalPathBytes += raw.length
  if (ctx.totalPathBytes > MAX_PATH_BYTES) {
    ctx.failReason = 'limit'
    return undefined
  }
  const trimmed = raw.trim()
  if (trimmed === '') return ''
  if (trimmed.startsWith(',') || trimmed.endsWith(',') || /,\s*,/.test(trimmed)) return undefined
  const tokens = trimmed.split(/(?:\s*,\s*|\s+)/)
  if (tokens.length % 2 !== 0) return undefined
  ctx.totalPathNumbers += tokens.length
  if (ctx.totalPathNumbers > MAX_PATH_NUMBERS) {
    ctx.failReason = 'limit'
    return undefined
  }
  const out: string[] = []
  for (const token of tokens) {
    const value = parseStrictFinite(token)
    if (value === undefined || Math.abs(value) > MAX_COORD) {
      ctx.failReason = value === undefined ? 'invalid' : 'limit'
      return undefined
    }
    out.push(formatNumber(value))
  }
  return out.join(' ')
}

function readPathNumber(d: string, start: number): { value: number; next: number } | undefined {
  let pos = start
  while (pos < d.length && (isXmlWhitespace(d.charCodeAt(pos)) || d[pos] === ',')) pos += 1
  if (pos >= d.length) return undefined
  RE_PATH_NUMBER.lastIndex = pos
  const match = RE_PATH_NUMBER.exec(d)
  if (!match) return undefined
  const value = Number(match[0])
  if (!Number.isFinite(value)) return undefined
  return { value, next: RE_PATH_NUMBER.lastIndex }
}

function readPathFlag(d: string, start: number): { value: number; next: number } | undefined {
  let pos = start
  while (pos < d.length && (isXmlWhitespace(d.charCodeAt(pos)) || d[pos] === ',')) pos += 1
  const ch = d[pos]
  if (ch !== '0' && ch !== '1') return undefined
  return { value: ch === '1' ? 1 : 0, next: pos + 1 }
}

function skipPathSep(d: string, start: number): number {
  let pos = start
  while (pos < d.length && (isXmlWhitespace(d.charCodeAt(pos)) || d[pos] === ',')) pos += 1
  return pos
}

const PATH_ARITY: Readonly<Record<string, number>> = {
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

function validatePathData(raw: string, ctx: ValidationContext): string | undefined {
  ctx.totalPathBytes += raw.length
  if (ctx.totalPathBytes > MAX_PATH_BYTES) {
    ctx.failReason = 'limit'
    return undefined
  }
  const d = raw.trim()
  if (d === '') return ''

  let pos = 0
  let cmd = ''
  let firstCmd = true

  while (pos < d.length) {
    pos = skipPathSep(d, pos)
    if (pos >= d.length) break
    const ch = d[pos]!
    if (Object.prototype.hasOwnProperty.call(PATH_ARITY, ch)) {
      if (firstCmd && ch !== 'M' && ch !== 'm') return undefined
      firstCmd = false
      cmd = ch
      pos += 1
      if (cmd === 'Z' || cmd === 'z') continue
      const firstArgs = readPathSegment(d, pos, cmd, ctx)
      if (firstArgs === undefined) return undefined
      pos = firstArgs
      if (cmd === 'M') cmd = 'L'
      if (cmd === 'm') cmd = 'l'
      continue
    }
    if (cmd === '' || cmd === 'Z' || cmd === 'z') return undefined
    const nextPos = readPathSegment(d, pos, cmd, ctx)
    if (nextPos === undefined) return undefined
    pos = nextPos
  }
  return d
}

function readPathSegment(d: string, start: number, cmd: string, ctx: ValidationContext): number | undefined {
  const arity = PATH_ARITY[cmd]
  if (arity === undefined) return undefined
  let pos = start
  for (let i = 0; i < arity; i += 1) {
    const isArcFlag = (cmd === 'A' || cmd === 'a') && (i === 3 || i === 4)
    const parsed = isArcFlag ? readPathFlag(d, pos) : readPathNumber(d, pos)
    if (!parsed) return undefined
    if (Math.abs(parsed.value) > MAX_COORD) {
      ctx.failReason = 'limit'
      return undefined
    }
    ctx.totalPathNumbers += 1
    if (ctx.totalPathNumbers > MAX_PATH_NUMBERS) {
      ctx.failReason = 'limit'
      return undefined
    }
    pos = parsed.next
  }
  return pos
}

function isAllowedAttrForTag(tag: string, name: string): boolean {
  if (ELEMENT_SPECIFIC_ATTRS[tag]?.has(name)) return true
  if (PRESENTATION_HOST_ELEMENTS.has(tag) && PRESENTATION_ATTRS.has(name)) return true
  if (tag === 'stop' && STOP_PRESENTATION_ATTRS.has(name)) return true
  return false
}

interface SpecificAttrResult {
  normalized: string
  nextMatrix?: Matrix2x2
  gradientMatrix?: Matrix2x2
}

function validateElementSpecificAttr(
  tag: string,
  name: string,
  value: string,
  parentMatrix: Matrix2x2,
  ctx: ValidationContext,
): SpecificAttrResult | undefined {
  if (name === 'id') {
    const trimmed = value.trim()
    return RE_SAFE_ID.test(trimmed) ? { normalized: trimmed } : undefined
  }
  if (name === 'class') {
    const classes = value.trim().split(/\s+/).filter(Boolean)
    if (classes.some((c) => !RE_CSS_IDENT.test(c))) return undefined
    return { normalized: classes.join(' ') }
  }
  if (name === 'type' && tag === 'style') {
    return value.trim().toLowerCase() === 'text/css' ? { normalized: 'text/css' } : undefined
  }
  if (name === 'preserveAspectRatio') {
    const normalizedPar = value.trim().replace(/\s+/g, ' ')
    if (normalizedPar !== 'xMidYMid meet' && normalizedPar !== 'xMidYMid') {
      ctx.failReason = 'unsupported'
      return undefined
    }
    return { normalized: normalizedPar }
  }
  if (name === 'style' || name === 'viewBox') {
    return { normalized: value }
  }
  if ((name === 'width' || name === 'height') && tag === 'svg') {
    return { normalized: value }
  }
  if (name === 'transform') {
    const parsed = parseTransform(value, parentMatrix, ctx)
    if (!parsed) return undefined
    return { normalized: parsed.value, nextMatrix: parsed.matrix }
  }
  if (name === 'gradientTransform') {
    const parsed = parseTransform(value, IDENTITY_MATRIX, ctx)
    if (!parsed) return undefined
    return { normalized: parsed.value, gradientMatrix: parsed.matrix }
  }
  if (name === 'd') {
    const parsed = validatePathData(value, ctx)
    return parsed === undefined ? undefined : { normalized: parsed }
  }
  if (name === 'points') {
    const parsed = validatePoints(value, ctx)
    return parsed === undefined ? undefined : { normalized: parsed }
  }
  if (name === 'offset') {
    const parsed = parseStopOffset(value)
    return parsed === undefined ? undefined : { normalized: parsed }
  }
  if (name === 'gradientUnits') {
    return GRADIENT_UNITS.has(value.trim()) ? { normalized: value.trim() } : undefined
  }
  if (name === 'spreadMethod') {
    return SPREAD_METHODS.has(value.trim()) ? { normalized: value.trim() } : undefined
  }
  if (tag === 'text' || tag === 'tspan') {
    if (name === 'x' || name === 'y' || name === 'dx' || name === 'dy') {
      const parsed = parseCoordList(value)
      return parsed === undefined ? undefined : { normalized: parsed }
    }
    if (name === 'textLength') {
      const parsed = parseLength(value, false, false)
      return parsed === undefined ? undefined : { normalized: parsed }
    }
  }
  if (NON_NEGATIVE_LENGTH_ATTRS.has(name)) {
    const parsed = parseLength(value, false, true)
    return parsed === undefined ? undefined : { normalized: parsed }
  }
  if (SIGNED_LENGTH_ATTRS.has(name)) {
    const parsed = parseLength(value, true, true)
    return parsed === undefined ? undefined : { normalized: parsed }
  }
  return undefined
}

function scanAndValidateTree(
  el: Element,
  isRoot: boolean,
  parentTag: string | undefined,
  parentMatrix: Matrix2x2,
  ctx: ValidationContext,
): boolean {
  const tag = el.tagName
  if (el.prefix !== null || tag.includes(':')) {
    ctx.failReason = 'unsupported'
    return false
  }
  if (!ALLOWED_ELEMENTS.has(tag)) {
    ctx.failReason = 'unsupported'
    return false
  }
  if (!isRoot && tag === 'svg') {
    ctx.failReason = 'unsupported'
    return false
  }
  if (tag === 'stop' && parentTag !== 'linearGradient' && parentTag !== 'radialGradient') {
    ctx.failReason = 'unsupported'
    return false
  }

  const normalizedAttrs = new Map<string, string>()
  let currentMatrix = parentMatrix
  let gradientMatrix: Matrix2x2 = IDENTITY_MATRIX

  for (const attr of Array.from(el.attributes)) {
    const name = attr.name
    const lowerName = name.toLowerCase()
    if (name === 'xmlns') {
      if (!isRoot || attr.value !== SVG_NS) {
        ctx.failReason = 'unsupported'
        return false
      }
      continue
    }
    if (name === 'xmlns:xlink') {
      if (!isRoot || attr.value !== XLINK_NS) {
        ctx.failReason = 'unsupported'
        return false
      }
      continue
    }
    const isNamespacedAttr = name.startsWith('xmlns:') || name.includes(':')
    const isUnsafeAttr = lowerName.startsWith('on') || lowerName === 'href'
    if (isNamespacedAttr || isUnsafeAttr) {
      ctx.failReason = 'unsupported'
      return false
    }
    if (!isAllowedAttrForTag(tag, name)) {
      ctx.failReason = 'unsupported'
      return false
    }
    if (PRESENTATION_ATTRS.has(name) || STOP_PRESENTATION_ATTRS.has(name)) {
      continue
    }
    const checked = validateElementSpecificAttr(tag, name, attr.value, currentMatrix, ctx)
    if (!checked) {
      if (!ctx.failReason) ctx.failReason = 'invalid'
      return false
    }
    if (checked.nextMatrix !== undefined) currentMatrix = checked.nextMatrix
    if (checked.gradientMatrix !== undefined) gradientMatrix = checked.gradientMatrix
    const isRootDim = tag === 'svg' && (name === 'width' || name === 'height')
    if (name !== 'class' && name !== 'style' && name !== 'viewBox' && !isRootDim) {
      if (checked.normalized !== '') normalizedAttrs.set(name, checked.normalized)
    }
  }

  if (isRoot && el.namespaceURI !== null && el.namespaceURI !== '' && el.namespaceURI !== SVG_NS) {
    ctx.failReason = 'unsupported'
    return false
  }

  if (tag === 'linearGradient' || tag === 'radialGradient') {
    const id = normalizedAttrs.get('id')
    if (id) {
      if (ctx.gradientIds.has(id)) ctx.duplicateGradientIds.add(id)
      ctx.gradientIds.add(id)
      ctx.gradientTransforms.set(id, gradientMatrix)
    }
  }

  ctx.resolvedAttrs.set(el, normalizedAttrs)
  ctx.elementTransforms.set(el, currentMatrix)

  if (tag === 'style') {
    let cssText = ''
    for (const child of Array.from(el.childNodes)) {
      if (child.nodeType === 1) {
        ctx.failReason = 'invalid'
        return false
      }
      if (child.nodeType === 3 || child.nodeType === 4) {
        cssText += child.nodeValue ?? ''
      }
    }
    return parseStyleSheet(cssText, ctx)
  }

  for (const child of Array.from(el.childNodes)) {
    if (child.nodeType === 8) continue
    if (child.nodeType === 3 || child.nodeType === 4) continue
    if (child.nodeType !== 1) {
      ctx.failReason = 'unsupported'
      return false
    }
    if (TEXT_ONLY_ELEMENTS.has(tag)) {
      ctx.failReason = 'unsupported'
      return false
    }
    if (!scanAndValidateTree(child as Element, false, tag, currentMatrix, ctx)) return false
  }

  return true
}

function resolveElementPresentation(el: Element, ctx: ValidationContext): Map<string, string> | undefined {
  const tag = el.tagName
  const isStop = tag === 'stop'
  const isHost = PRESENTATION_HOST_ELEMENTS.has(tag)
  if (!isStop && !isHost) return new Map<string, string>()

  const result = new Map<string, string>()

  // 1. Presentation attributes (specificity 0)
  for (const attr of Array.from(el.attributes)) {
    const name = attr.name
    if (isStop && STOP_PRESENTATION_ATTRS.has(name)) {
      if (name === 'stop-color') {
        if (!parsePaint(attr.value, false, false)) return undefined
        result.set(name, attr.value)
      } else {
        const val = validateSimplePresentationProp(name, attr.value)
        if (val === undefined) return undefined
        result.set(name, val)
      }
      continue
    }
    if (isHost && PRESENTATION_ATTRS.has(name)) {
      if (name === 'fill' || name === 'stroke') {
        if (!parsePaint(attr.value, true, true)) return undefined
        result.set(name, attr.value)
      } else {
        const val = validateSimplePresentationProp(name, attr.value)
        if (val === undefined) return undefined
        result.set(name, val)
      }
    }
  }

  // 2. Matching <style> rules sorted by (specificity, order)
  const rawClass = el.getAttribute('class') ?? ''
  const classList = new Set(rawClass.trim().split(/\s+/).filter(Boolean))
  const matched = ctx.rules.filter((rule) => {
    if (rule.tag !== undefined && rule.tag !== tag) return false
    if (rule.className !== undefined && !classList.has(rule.className)) return false
    return true
  })
  matched.sort((a, b) => a.specificity - b.specificity || a.order - b.order)

  for (const rule of matched) {
    for (const [prop, val] of rule.declarations) {
      if (isStop && STOP_PRESENTATION_ATTRS.has(prop)) {
        result.set(prop, val)
      } else if (isHost && PRESENTATION_ATTRS.has(prop)) {
        result.set(prop, val)
      }
    }
  }

  // 3. Inline style="..." (specificity 4)
  const inlineStyle = el.getAttribute('style')
  if (inlineStyle !== null && inlineStyle.trim() !== '') {
    const inlineMap = new Map<string, string>()
    if (!parseDeclarationBlock(inlineStyle, inlineMap)) return undefined
    for (const [prop, val] of inlineMap) {
      if (isStop && STOP_PRESENTATION_ATTRS.has(prop)) {
        result.set(prop, val)
      } else if (isHost && PRESENTATION_ATTRS.has(prop)) {
        result.set(prop, val)
      } else {
        return undefined
      }
    }
  }

  return result
}

function checkGradientRef(gradId: string, nodeMatrix: Matrix2x2, ctx: ValidationContext): boolean {
  if (!ctx.gradientIds.has(gradId) || ctx.duplicateGradientIds.has(gradId)) {
    ctx.failReason = 'unsupported'
    return false
  }
  const gradMatrix = ctx.gradientTransforms.get(gradId) ?? IDENTITY_MATRIX
  const combined = multiplyMatrix(nodeMatrix, gradMatrix)
  const scale = matrixMaxScale(combined)
  if (!combined.every(Number.isFinite) || !Number.isFinite(scale) || scale > MAX_TRANSFORM_SCALE) {
    ctx.failReason = 'limit'
    return false
  }
  return true
}

function applyPaintChannel(
  channel: 'fill' | 'stroke',
  pres: Map<string, string>,
  out: Map<string, string>,
  nodeMatrix: Matrix2x2,
  isGraphics: boolean,
  inheritedChannel: number,
  inheritedPaintAlpha: number,
  inheritedEmitted: number,
  inheritedGradientId: string | undefined,
  ctx: ValidationContext,
): PaintChannelResult | undefined {
  const opacityProp = channel === 'fill' ? 'fill-opacity' : 'stroke-opacity'
  const rawPaint = pres.get(channel)
  const rawOpacity = pres.get(opacityProp)

  let paintAlpha = inheritedPaintAlpha
  let gradientId = inheritedGradientId
  if (rawPaint !== undefined) {
    const parsed = parsePaint(rawPaint, true, true)
    if (!parsed) return undefined
    if (parsed.kind === 'none') {
      out.set(channel, 'none')
      paintAlpha = 1
      gradientId = undefined
    } else if (parsed.kind === 'url') {
      if (!checkGradientRef(parsed.id, nodeMatrix, ctx)) return undefined
      out.set(channel, `url(#${parsed.id})`)
      ctx.usedGradientIds.add(parsed.id)
      paintAlpha = 1
      gradientId = parsed.id
    } else {
      out.set(channel, parsed.hex)
      paintAlpha = parsed.alpha
      gradientId = undefined
    }
  } else if (isGraphics && gradientId !== undefined) {
    if (!checkGradientRef(gradientId, nodeMatrix, ctx)) return undefined
  }

  const channelOpacity = rawOpacity !== undefined ? Number(rawOpacity) : inheritedChannel
  const desiredOpacity = channelOpacity * paintAlpha
  const shouldEmitOpacity = rawOpacity !== undefined || Math.abs(desiredOpacity - inheritedEmitted) > 1e-6

  if (shouldEmitOpacity) {
    out.set(opacityProp, formatNumber(desiredOpacity))
  }
  return {
    channelOpacity,
    paintAlpha,
    emitted: shouldEmitOpacity ? desiredOpacity : inheritedEmitted,
    gradientId,
  }
}

function applyStylesRecursive(el: Element, inherited: InheritedOpacity, ctx: ValidationContext): boolean {
  const tag = el.tagName
  if (tag === 'style') return true

  const pres = resolveElementPresentation(el, ctx)
  if (!pres) {
    ctx.failReason = 'unsupported'
    return false
  }

  const out = ctx.resolvedAttrs.get(el)
  if (!out) return false

  let nextInherited = inherited

  if (tag === 'stop') {
    const rawColor = pres.get('stop-color')
    const rawOpacity = pres.get('stop-opacity')
    let stopAlpha = 1
    if (rawColor !== undefined) {
      const parsed = parsePaint(rawColor, false, false)
      if (!parsed || parsed.kind !== 'color') {
        ctx.failReason = 'unsupported'
        return false
      }
      out.set('stop-color', parsed.hex)
      stopAlpha = parsed.alpha
    }
    const channelOp = rawOpacity !== undefined ? Number(rawOpacity) : 1
    const combined = channelOp * stopAlpha
    if (rawOpacity !== undefined || stopAlpha < 1) {
      out.set('stop-opacity', formatNumber(combined))
    }
  } else if (PRESENTATION_HOST_ELEMENTS.has(tag)) {
    const nodeMatrix = ctx.elementTransforms.get(el) ?? IDENTITY_MATRIX
    const isGraphics = GRAPHICS_ELEMENTS.has(tag)
    const fillNext = applyPaintChannel(
      'fill',
      pres,
      out,
      nodeMatrix,
      isGraphics,
      inherited.fillChannel,
      inherited.fillPaintAlpha,
      inherited.fillEmitted,
      inherited.fillGradientId,
      ctx,
    )
    if (!fillNext) {
      if (!ctx.failReason) ctx.failReason = 'unsupported'
      return false
    }
    const strokeNext = applyPaintChannel(
      'stroke',
      pres,
      out,
      nodeMatrix,
      isGraphics,
      inherited.strokeChannel,
      inherited.strokePaintAlpha,
      inherited.strokeEmitted,
      inherited.strokeGradientId,
      ctx,
    )
    if (!strokeNext) {
      if (!ctx.failReason) ctx.failReason = 'unsupported'
      return false
    }
    for (const [prop, val] of pres) {
      if (prop === 'fill' || prop === 'fill-opacity' || prop === 'stroke' || prop === 'stroke-opacity') {
        continue
      }
      out.set(prop, val)
    }
    nextInherited = {
      fillChannel: fillNext.channelOpacity,
      fillPaintAlpha: fillNext.paintAlpha,
      fillEmitted: fillNext.emitted,
      fillGradientId: fillNext.gradientId,
      strokeChannel: strokeNext.channelOpacity,
      strokePaintAlpha: strokeNext.paintAlpha,
      strokeEmitted: strokeNext.emitted,
      strokeGradientId: strokeNext.gradientId,
    }
  }

  for (const child of Array.from(el.children)) {
    if (!applyStylesRecursive(child, nextInherited, ctx)) return false
  }
  return true
}

function applyStaticStyles(root: Element, ctx: ValidationContext): boolean {
  const initial: InheritedOpacity = {
    fillChannel: 1,
    fillPaintAlpha: 1,
    fillEmitted: 1,
    fillGradientId: undefined,
    strokeChannel: 1,
    strokePaintAlpha: 1,
    strokeEmitted: 1,
    strokeGradientId: undefined,
  }
  if (!applyStylesRecursive(root, initial, ctx)) return false

  for (const id of ctx.usedGradientIds) {
    if (!ctx.gradientIds.has(id) || ctx.duplicateGradientIds.has(id)) {
      ctx.failReason = 'unsupported'
      return false
    }
  }
  return true
}

function rebuildElement(
  outDoc: XMLDocument,
  sourceEl: Element,
  ctx: ValidationContext,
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
      const childEl = child as Element
      if (childEl.tagName === 'style') continue
      outEl.appendChild(rebuildElement(outDoc, childEl, ctx))
    } else if (child.nodeType === 3 || child.nodeType === 4) {
      const text = child.nodeValue ?? ''
      if (text !== '') outEl.appendChild(outDoc.createTextNode(text))
    }
  }
  return outEl
}

function serializeSvg(root: Element, size: SizeResolution, ctx: ValidationContext): string | undefined {
  const outDoc = document.implementation.createDocument(SVG_NS, 'svg', null)
  const outRoot = outDoc.documentElement ?? outDoc.createElementNS(SVG_NS, 'svg')
  while (outRoot.firstChild) outRoot.removeChild(outRoot.firstChild)
  for (const attr of Array.from(outRoot.attributes)) outRoot.removeAttribute(attr.name)

  rebuildElement(outDoc, root, ctx, outRoot)
  outRoot.setAttribute('viewBox', size.viewBox)
  outRoot.setAttribute('width', formatNumber(size.width))
  outRoot.setAttribute('height', formatNumber(size.height))

  const serializer = new XMLSerializer()
  let xml = serializer.serializeToString(outRoot)
  const openTagEnd = xml.indexOf('>')
  if (openTagEnd < 0) return undefined
  if (!xml.slice(0, openTagEnd).includes(`xmlns="${SVG_NS}"`)) {
    outRoot.setAttribute('xmlns', SVG_NS)
    xml = serializer.serializeToString(outRoot)
  }
  if (xml.includes('xmlns=""')) return undefined
  return xml
}

export function prepareSvgPreview(source: string): SvgPreview {
  if (source.length > MAX_SOURCE_BYTES) return { ok: false, reason: 'limit' }
  if (byteLength(source) > MAX_SOURCE_BYTES) return { ok: false, reason: 'limit' }
  if (source.includes('\u0000') || hasInvalidXmlChars(source)) return { ok: false, reason: 'invalid' }

  const decl = parseXmlDeclaration(source)
  if ('fail' in decl) return { ok: false, reason: decl.fail }

  const structureErr = validateXmlStructure(decl.body)
  if (structureErr) return { ok: false, reason: structureErr }

  try {
    const doc = readStaticSvg(decl.body)
    if (!doc) return { ok: false, reason: 'invalid' }
    const root = doc.documentElement

    const ctx: ValidationContext = {
      failReason: undefined,
      totalPathBytes: 0,
      totalPathNumbers: 0,
      totalCssBytes: 0,
      totalCssRules: 0,
      gradientIds: new Set<string>(),
      duplicateGradientIds: new Set<string>(),
      usedGradientIds: new Set<string>(),
      gradientTransforms: new Map<string, Matrix2x2>(),
      rules: [],
      resolvedAttrs: new WeakMap<Element, Map<string, string>>(),
      elementTransforms: new WeakMap<Element, Matrix2x2>(),
    }

    const size = resolveSize(root)
    if ('fail' in size) return { ok: false, reason: size.fail }
    if (!checkDimensionLimits(size)) return { ok: false, reason: 'limit' }

    const emittedW = Number(formatNumber(size.width))
    const emittedH = Number(formatNumber(size.height))
    const scaleX = emittedW / size.viewBoxWidth
    const scaleY = emittedH / size.viewBoxHeight
    if (!Number.isFinite(scaleX) || !Number.isFinite(scaleY)) return { ok: false, reason: 'limit' }
    const rootScale = Math.min(scaleX, scaleY)
    if (rootScale > MAX_TRANSFORM_SCALE) return { ok: false, reason: 'limit' }
    const rootMatrix: Matrix2x2 = [rootScale, 0, 0, rootScale]

    if (!scanAndValidateTree(root, true, undefined, rootMatrix, ctx)) {
      return { ok: false, reason: ctx.failReason ?? 'unsupported' }
    }

    if (!applyStaticStyles(root, ctx)) {
      return { ok: false, reason: ctx.failReason ?? 'unsupported' }
    }

    const svg = serializeSvg(root, size, ctx)
    if (!svg) return { ok: false, reason: 'invalid' }
    if (byteLength(svg) > MAX_OUTPUT_BYTES) return { ok: false, reason: 'limit' }

    return { ok: true, svg, width: size.width, height: size.height }
  } catch {
    return { ok: false, reason: 'invalid' }
  }
}

function findStreamingSvgStart(source: string): number {
  let pos = source.startsWith('\uFEFF') ? 1 : 0
  pos = skipXmlWhitespace(source, pos)
  if (source.startsWith('<?xml', pos)) {
    const close = source.indexOf('?>', pos + 5)
    if (close < 0) return -1
    pos = skipXmlWhitespace(source, close + 2)
  }
  if (!source.startsWith('<svg', pos)) return -1
  const nextChar = source[pos + 4]
  if (nextChar === undefined) return -1
  if (!isXmlWhitespace(nextChar.charCodeAt(0)) && nextChar !== '>' && nextChar !== '/') return -1
  return pos
}

interface TagEnd {
  end: number
  selfClosing: boolean
}

function findTagEndOutsideQuotes(source: string, start: number): TagEnd | undefined {
  let pos = start
  let quote: string | undefined
  while (pos < source.length) {
    const ch = source[pos]!
    if (quote !== undefined) {
      if (ch === quote) quote = undefined
      pos += 1
      continue
    }
    if (ch === '"' || ch === "'") {
      quote = ch
      pos += 1
      continue
    }
    if (ch === '>') {
      return { end: pos + 1, selfClosing: pos > start && source[pos - 1] === '/' }
    }
    pos += 1
  }
  return undefined
}

export function completeSvgStreamingPrefix(source: string): string | undefined {
  if (source === '' || source.length > MAX_SOURCE_BYTES) return undefined
  if (byteLength(source) > MAX_SOURCE_BYTES) return undefined
  if (source.includes('\u0000') || RE_FORBIDDEN_STREAMING.test(source)) return undefined

  const svgStart = findStreamingSvgStart(source)
  if (svgStart < 0) return undefined

  const stack: string[] = []
  let hasVisible = false
  let lastCompleteEnd = -1
  let committedStack: string[] = []
  let committedHasVisible = false
  let pos = svgStart

  while (pos < source.length) {
    const lt = source.indexOf('<', pos)
    if (lt < 0) break

    if (source.startsWith('<!--', lt)) {
      const close = source.indexOf('-->', lt + 4)
      if (close < 0) break
      pos = close + 3
      continue
    }

    if (source.startsWith('<![CDATA[', lt)) {
      const close = source.indexOf(']]>', lt + 9)
      if (close < 0) break
      pos = close + 3
      continue
    }

    if (source.startsWith('<!', lt) || source.startsWith('<?', lt)) {
      return undefined
    }

    if (source.startsWith('</', lt)) {
      const close = source.indexOf('>', lt + 2)
      if (close < 0) break
      const tagName = source.slice(lt + 2, close).trim()
      if (!RE_XML_NAME.test(tagName)) return undefined
      const top = stack.pop()
      if (top !== tagName) return undefined
      const inHidden = stack.some((t) => BLOCKING_STREAMING_CONTAINERS.has(t))
      if (!inHidden && VISIBLE_STREAMING_ELEMENTS.has(tagName)) hasVisible = true
      lastCompleteEnd = close + 1
      committedStack = [...stack]
      committedHasVisible = hasVisible
      pos = close + 1
      if (stack.length === 0) {
        if (source.slice(pos).trim() !== '') return undefined
        break
      }
      continue
    }

    const nameMatch = readXmlName(source, lt + 1)
    if (!nameMatch) break
    const tagEnd = findTagEndOutsideQuotes(source, nameMatch.next)
    if (!tagEnd) break

    const tagName = nameMatch.name
    const inHidden = stack.some((t) => BLOCKING_STREAMING_CONTAINERS.has(t))
    if (tagEnd.selfClosing) {
      if (!inHidden && VISIBLE_STREAMING_ELEMENTS.has(tagName)) hasVisible = true
    } else {
      if (stack.length >= MAX_DEPTH) return undefined
      stack.push(tagName)
    }

    lastCompleteEnd = tagEnd.end
    committedStack = [...stack]
    committedHasVisible = hasVisible
    pos = tagEnd.end
    if (stack.length === 0) {
      if (source.slice(pos).trim() !== '') return undefined
      break
    }
  }

  if (lastCompleteEnd <= svgStart || !committedHasVisible) return undefined
  if (committedStack.some((t) => BLOCKING_STREAMING_CONTAINERS.has(t))) return undefined

  const prefix = source.slice(0, lastCompleteEnd)
  if (committedStack.length === 0) return prefix

  let suffix = ''
  for (let i = committedStack.length - 1; i >= 0; i -= 1) {
    suffix += `</${committedStack[i]}>`
  }
  return prefix + suffix
}
