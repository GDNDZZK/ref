// Lazy-loaded MathJax TeX -> SVG renderer for WebUI prose (zero inline styles, CSP-safe).

import { liteAdaptor } from 'mathjax-full/js/adaptors/liteAdaptor.js'
import { RegisterHTMLHandler } from 'mathjax-full/js/handlers/html.js'
import { TeX } from 'mathjax-full/js/input/tex.js'
import { AllPackages } from 'mathjax-full/js/input/tex/AllPackages.js'
import { mathjax } from 'mathjax-full/js/mathjax.js'
import { SVG } from 'mathjax-full/js/output/svg.js'

export interface MathSvgResult {
  svg: string
  width: number
  height: number
}

const DEFAULT_FG_COLOR = '#1d1d1f'
const DEFAULT_FONT_SIZE_PX = 16
const MATHJAX_UNITS_PER_EM = 1000
const INLINE_MATH_AXIS_Y = -250
const SVG_NAMESPACE = 'http://www.w3.org/2000/svg'
const XLINK_NAMESPACE = 'http://www.w3.org/1999/xlink'

const HEX_COLOR_RE = /^#[0-9a-fA-F]{6}$/
const SCRIPT_ELEMENT_RE = /<script\b[^>]*>[\s\S]*?<\/script>|<script\b[^>]*\/>/gi
const FOREIGN_OBJECT_RE = /<foreignObject\b[^>]*>[\s\S]*?<\/foreignObject>|<foreignObject\b[^>]*\/>/gi
const SVG_OPEN_RE = /<svg\b([^>]*?)(\s*\/?)>/i
const TAG_RE = /<([a-zA-Z][\w:-]*)(\s+[^>]*?)?(\s*\/?)>/g
const ATTR_RE = /([a-zA-Z_:][a-zA-Z0-9_.:-]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/g
const EVENT_ATTR_RE = /^on[a-z]+$/i
const INTERNAL_REF_RE = /^#[A-Za-z0-9_.:-]+$/
const JAVASCRIPT_URL_RE = /javascript:/i
const CURRENT_COLOR_RE = /\bcurrentColor\b/gi

// Exclude `action` and `html` packages so `\href`, `\style`, `\class`, `\toggle` stay disabled.
const SAFE_PACKAGES = AllPackages.filter((pkg) => pkg !== 'action' && pkg !== 'html')

const adaptor = liteAdaptor()
RegisterHTMLHandler(adaptor)

const texJax = new TeX({
  packages: SAFE_PACKAGES,
  formatError: (_jax: unknown, err: unknown) => {
    throw err
  },
})

const svgJax = new SVG({
  fontCache: 'local',
})

const mathDocument = mathjax.document('', {
  InputJax: texJax,
  OutputJax: svgJax,
})

interface SvgAttr {
  name: string
  value: string
}

function escapeXmlAttr(value: string): string {
  return value.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
}

function formatNumber(value: number): string {
  return Number(value.toFixed(4)).toString()
}

function formatPx(value: number): string {
  return `${Number(value.toFixed(3))}px`
}

function parseAttributes(rawAttrs: string): SvgAttr[] {
  const attrs: SvgAttr[] = []
  ATTR_RE.lastIndex = 0
  let match: RegExpExecArray | null
  while ((match = ATTR_RE.exec(rawAttrs)) !== null) {
    const name = match[1]
    if (!name) continue
    const value = match[2] ?? match[3] ?? match[4] ?? ''
    attrs.push({ name, value })
  }
  return attrs
}

function sanitizeAttribute(name: string, value: string, fgColor: string): string | null {
  const lower = name.toLowerCase()
  if (lower === 'style' || lower === 'role' || lower === 'focusable' || EVENT_ATTR_RE.test(name)) {
    return null
  }
  if (JAVASCRIPT_URL_RE.test(value)) {
    return null
  }
  if (lower === 'href' || lower === 'xlink:href' || lower === 'src') {
    const trimmed = value.trim()
    if ((lower === 'href' || lower === 'xlink:href') && INTERNAL_REF_RE.test(trimmed)) {
      return trimmed
    }
    return null
  }
  return value.replace(CURRENT_COLOR_RE, fgColor)
}

function serializeAttributes(attrs: readonly SvgAttr[]): string {
  let out = ''
  for (const attr of attrs) {
    out += ` ${attr.name}="${escapeXmlAttr(attr.value)}"`
  }
  return out
}

function findAttrIndex(attrs: readonly SvgAttr[], name: string): number {
  const target = name.toLowerCase()
  return attrs.findIndex((attr) => attr.name.toLowerCase() === target)
}

function setAttr(attrs: SvgAttr[], name: string, value: string): void {
  const index = findAttrIndex(attrs, name)
  if (index >= 0) {
    attrs[index] = { name: attrs[index]!.name, value }
    return
  }
  attrs.push({ name, value })
}

function removeAttr(attrs: SvgAttr[], name: string): void {
  const target = name.toLowerCase()
  for (let i = attrs.length - 1; i >= 0; i--) {
    if (attrs[i]!.name.toLowerCase() === target) {
      attrs.splice(i, 1)
    }
  }
}

function parseViewBox(raw: string): [number, number, number, number] | null {
  const parts = raw.trim().split(/\s+/)
  if (parts.length !== 4) return null
  const minX = Number(parts[0])
  const minY = Number(parts[1])
  const width = Number(parts[2])
  const height = Number(parts[3])
  const valid =
    Number.isFinite(minX) &&
    Number.isFinite(minY) &&
    Number.isFinite(width) &&
    Number.isFinite(height) &&
    width > 0 &&
    height > 0
  return valid ? [minX, minY, width, height] : null
}

function sanitizeSvgTags(rawSvg: string, fgColor: string): string {
  const withoutDangerous = rawSvg.replace(SCRIPT_ELEMENT_RE, '').replace(FOREIGN_OBJECT_RE, '')
  return withoutDangerous.replace(
    TAG_RE,
    (_full, tag: string, rawAttrs: string | undefined, closing: string) => {
      if (!rawAttrs) return `<${tag}${closing}>`
      const cleaned: SvgAttr[] = []
      for (const attr of parseAttributes(rawAttrs)) {
        const sanitized = sanitizeAttribute(attr.name, attr.value, fgColor)
        if (sanitized !== null) {
          cleaned.push({ name: attr.name, value: sanitized })
        }
      }
      return `<${tag}${serializeAttributes(cleaned)}${closing}>`
    },
  )
}

function postProcessMathSvg(
  rawSvg: string,
  fgColor: string,
  fontSizePx: number,
  display: boolean,
): MathSvgResult | null {
  const effectiveFg = HEX_COLOR_RE.test(fgColor) ? fgColor : DEFAULT_FG_COLOR
  const effectiveFontSize = Number.isFinite(fontSizePx) && fontSizePx > 0 ? fontSizePx : DEFAULT_FONT_SIZE_PX

  const sanitized = sanitizeSvgTags(rawSvg, effectiveFg)
  const svgMatch = SVG_OPEN_RE.exec(sanitized)
  if (!svgMatch) return null

  const attrs = parseAttributes(svgMatch[1] ?? '')
  const viewBoxIndex = findAttrIndex(attrs, 'viewBox')
  if (viewBoxIndex < 0) return null

  const parsedViewBox = parseViewBox(attrs[viewBoxIndex]!.value)
  if (!parsedViewBox) return null

  const minX = parsedViewBox[0]
  let minY = parsedViewBox[1]
  const vbWidth = parsedViewBox[2]
  let vbHeight = parsedViewBox[3]

  if (!display) {
    // Pad inline viewBox symmetrically around MathJax's math axis (-250) so CSS
    // `vertical-align: middle` aligns the formula axis with prose without inline styles.
    const halfHeight = Math.max(INLINE_MATH_AXIS_Y - minY, minY + vbHeight - INLINE_MATH_AXIS_Y)
    if (halfHeight > 0) {
      minY = INLINE_MATH_AXIS_Y - halfHeight
      vbHeight = 2 * halfHeight
    }
  }

  const width = (vbWidth / MATHJAX_UNITS_PER_EM) * effectiveFontSize
  const height = (vbHeight / MATHJAX_UNITS_PER_EM) * effectiveFontSize
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return null
  }

  removeAttr(attrs, 'width')
  removeAttr(attrs, 'height')
  setAttr(attrs, 'xmlns', SVG_NAMESPACE)
  setAttr(attrs, 'xmlns:xlink', XLINK_NAMESPACE)
  setAttr(
    attrs,
    'viewBox',
    `${formatNumber(minX)} ${formatNumber(minY)} ${formatNumber(vbWidth)} ${formatNumber(vbHeight)}`,
  )
  setAttr(attrs, 'width', formatPx(width))
  setAttr(attrs, 'height', formatPx(height))

  const closing = (svgMatch[2] ?? '').includes('/') ? ' /' : ''
  const openTag = `<svg${serializeAttributes(attrs)}${closing}>`
  const svg =
    sanitized.slice(0, svgMatch.index) + openTag + sanitized.slice(svgMatch.index + svgMatch[0].length)

  return { svg, width, height }
}

export function renderMathSvg(
  tex: string,
  fgColor: string,
  fontSizePx: number,
  display: boolean,
): MathSvgResult | null {
  if (tex.trim() === '') return null
  try {
    const node = mathDocument.convert(tex, { display })
    const rawSvg = adaptor.innerHTML(node)
    if (!rawSvg || !rawSvg.includes('<svg')) return null
    return postProcessMathSvg(rawSvg, fgColor, fontSizePx, display)
  } catch {
    return null
  }
}
