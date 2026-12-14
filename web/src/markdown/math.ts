// LaTeX math plugin for markdown-it using lazy-loaded MathJax SVG images (zero inline styles).

import { ref } from 'vue'
import type { MarkdownIt, StateBlock, StateInline } from 'markdown-it'
import { colors, metrics } from '../theme/generated/theme.ts'

type RuleBlock = (state: StateBlock, startLine: number, endLine: number, silent: boolean) => boolean
type RuleInline = (state: StateInline, silent: boolean) => boolean

interface MathEngine {
  renderMathSvg(
    tex: string,
    fgColor: string,
    fontSizePx: number,
    display: boolean,
  ): { svg: string; width: number; height: number } | null
}

const BLOCK_MAX_INDENT = 4
const CHAR_DOLLAR = 0x24
const CHAR_BACKSLASH = 0x5c
const CHAR_OPEN_PAREN = 0x28
const CHAR_CLOSE_PAREN = 0x29
const CHAR_OPEN_BRACE = 0x7b
const CHAR_CLOSE_BRACE = 0x7d
const CHAR_DIGIT_0 = 0x30
const CHAR_DIGIT_9 = 0x39
const CHAR_UPPER_A = 0x41
const CHAR_UPPER_Z = 0x5a
const CHAR_LOWER_A = 0x61
const CHAR_LOWER_Z = 0x7a

const INLINE_FONT_SIZE_PX = metrics.fontSize
const BLOCK_FONT_SIZE_PX = 16
const DEFAULT_MATH_COLOR = colors.light.text
const HEX_COLOR_RE = /^#[0-9a-fA-F]{6}$/

interface CachedSvg {
  src: string
  width: number
  height: number
}

export type MathBlockRenderResult =
  | { status: 'loading' }
  | { status: 'ready'; src: string; width: number; height: number }
  | { status: 'error' }

export interface RenderMathOptions {
  readonly cache?: boolean
}

const MATH_CACHE_MAX = 256
const mathCache = new Map<string, CachedSvg | null>()

export const mathEngineVersion = ref(0)
let engine: MathEngine | null = null
let loadingPromise: Promise<void> | null = null
let engineLoadFailed = false

export function ensureMathEngine(): Promise<void> {
  if (engine || engineLoadFailed) return Promise.resolve()
  if (!loadingPromise) {
    loadingPromise = import('./mathEngine.ts')
      .then((mod) => {
        engine = mod
        mathEngineVersion.value++
      })
      .catch((error: unknown) => {
        engineLoadFailed = true
        loadingPromise = null
        console.warn('Failed to load math engine:', error)
      })
  }
  return loadingPromise
}

export async function preloadMathEngine(): Promise<void> {
  await ensureMathEngine()
}
function isWhitespaceCode(code: number): boolean {
  return (
    code === 0x20 ||
    code === 0x09 ||
    code === 0x0a ||
    code === 0x0d ||
    code === 0x0b ||
    code === 0x0c ||
    code === 0xa0 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x1680 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000
  )
}

function isAsciiAlphaNumCode(code: number): boolean {
  return (
    (code >= CHAR_DIGIT_0 && code <= CHAR_DIGIT_9) ||
    (code >= CHAR_UPPER_A && code <= CHAR_UPPER_Z) ||
    (code >= CHAR_LOWER_A && code <= CHAR_LOWER_Z)
  )
}

function isEscapedAt(text: string, index: number): boolean {
  let backslashes = 0
  for (let i = index - 1; i >= 0 && text.charCodeAt(i) === CHAR_BACKSLASH; i--) {
    backslashes++
  }
  return backslashes % 2 === 1
}

function findSingleLineClose(afterOpen: string, closeDelim: '$$' | '\\]'): number {
  for (let i = 0; i < afterOpen.length; i++) {
    const ch = afterOpen.charCodeAt(i)
    if (ch === CHAR_BACKSLASH) {
      if (closeDelim === '\\]' && afterOpen[i + 1] === ']') return i
      i++
      continue
    }
    if (closeDelim === '$$' && ch === CHAR_DOLLAR && afterOpen[i + 1] === '$') {
      return i
    }
  }
  return -1
}

function setCachedMath(key: string, value: CachedSvg | null): void {
  if (mathCache.size >= MATH_CACHE_MAX) {
    const oldest = mathCache.keys().next().value
    if (oldest !== undefined) mathCache.delete(oldest)
  }
  mathCache.set(key, value)
}

function renderMathCached(
  tex: string,
  displayMode: boolean,
  fgColor: string,
  cache = true,
): MathBlockRenderResult {
  if (!engine) {
    if (engineLoadFailed) return { status: 'error' }
    void ensureMathEngine()
    return { status: 'loading' }
  }
  const color = HEX_COLOR_RE.test(fgColor) ? fgColor : DEFAULT_MATH_COLOR
  const key = `${displayMode ? '1' : '0'}:${color}:${tex}`
  const cached = mathCache.get(key)
  if (cached !== undefined) {
    if (cached !== null) {
      mathCache.delete(key)
      mathCache.set(key, cached)
      return { status: 'ready', ...cached }
    }
    return { status: 'error' }
  }
  const fontSizePx = displayMode ? BLOCK_FONT_SIZE_PX : INLINE_FONT_SIZE_PX
  const rendered = engine.renderMathSvg(tex, color, fontSizePx, displayMode)
  if (!rendered) {
    if (cache) setCachedMath(key, null)
    return { status: 'error' }
  }
  const entry: CachedSvg = {
    src: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(rendered.svg)}`,
    width: Math.max(1, Math.ceil(rendered.width)),
    height: Math.max(1, Math.ceil(rendered.height)),
  }
  if (cache) setCachedMath(key, entry)
  return { status: 'ready', ...entry }
}

export function renderMathBlock(
  tex: string,
  dark = false,
  options: RenderMathOptions = {},
): MathBlockRenderResult {
  void mathEngineVersion.value
  const fgColor = dark ? colors.dark.text : colors.light.text
  return renderMathCached(tex, true, fgColor, options.cache !== false)
}

export function hasBalancedMathBraces(tex: string): boolean {
  let depth = 0
  for (let i = 0; i < tex.length; i++) {
    const code = tex.charCodeAt(i)
    if (code === CHAR_BACKSLASH) {
      i++
      continue
    }
    if (code === CHAR_OPEN_BRACE) {
      depth++
    } else if (code === CHAR_CLOSE_BRACE) {
      depth--
      if (depth < 0) return false
    }
  }
  return depth === 0
}

function renderMath(md: MarkdownIt, tex: string, raw: string, displayMode: boolean, fgColor: string): string {
  const result = renderMathCached(tex, displayMode, fgColor)
  if (result.status !== 'ready') return md.utils.escapeHtml(raw)
  const alt = md.utils.escapeHtml(tex)
  const cls = displayMode ? 'math-block-svg' : 'math-inline-svg'
  return `<img class="${cls}" src="${result.src}" width="${result.width}" height="${result.height}" alt="${alt}">`
}

const mathBlock: RuleBlock = (state, startLine, endLine, silent) => {
  if (state.sCount[startLine]! - state.blkIndent >= BLOCK_MAX_INDENT) return false

  const startPos = state.bMarks[startLine]! + state.tShift[startLine]!
  const maxPos = state.eMarks[startLine]!
  const firstLine = state.src.slice(startPos, maxPos)

  let openDelim: '$$' | '\\['
  let closeDelim: '$$' | '\\]'
  if (firstLine.startsWith('$$')) {
    openDelim = '$$'
    closeDelim = '$$'
  } else if (firstLine.startsWith('\\[')) {
    openDelim = '\\['
    closeDelim = '\\]'
  } else {
    return false
  }

  const firstTrimmed = firstLine.trimEnd()
  const afterOpen = firstTrimmed.slice(openDelim.length)
  const singleCloseIdx = findSingleLineClose(afterOpen, closeDelim)
  if (singleCloseIdx >= 0) {
    if (openDelim.length + singleCloseIdx + closeDelim.length !== firstTrimmed.length) return false
    if (singleCloseIdx === 0 && openDelim === '$$') return false
    const tex = afterOpen.slice(0, singleCloseIdx).trim()
    if (tex === '') return false
    if (silent) return true

    state.line = startLine + 1
    const token = state.push('math_block', 'div', 0)
    token.block = true
    token.content = tex
    token.markup = openDelim
    token.meta = { raw: firstTrimmed }
    token.map = [startLine, state.line]
    return true
  }

  const minIndent = Math.min(state.sCount[startLine]!, state.blkIndent)
  let nextLine = startLine + 1
  let closingLineTrimmed: string | undefined
  while (nextLine < endLine) {
    if (state.sCount[nextLine]! < minIndent) break
    const lineStart = state.bMarks[nextLine]! + state.tShift[nextLine]!
    const lineEnd = state.eMarks[nextLine]!
    const trimmed = state.src.slice(lineStart, lineEnd).trimEnd()
    if (trimmed.endsWith(closeDelim) && !isEscapedAt(trimmed, trimmed.length - closeDelim.length)) {
      closingLineTrimmed = trimmed
      break
    }
    nextLine++
  }

  if (closingLineTrimmed === undefined) return false
  if (silent) return true

  const parts: string[] = []
  const firstBody = firstLine.slice(openDelim.length)
  if (firstBody.trim() !== '') parts.push(firstBody)
  if (nextLine > startLine + 1) {
    parts.push(state.getLines(startLine + 1, nextLine, minIndent, false))
  }
  const lastBody = closingLineTrimmed.slice(0, -closeDelim.length)
  if (lastBody.trim() !== '') parts.push(lastBody)

  const tex = parts.join('\n').trim()
  const raw = state.getLines(startLine, nextLine + 1, minIndent, false).trimEnd()

  state.line = nextLine + 1
  const token = state.push('math_block', 'div', 0)
  token.block = true
  token.content = tex
  token.markup = openDelim
  token.meta = { raw }
  token.map = [startLine, state.line]
  return true
}

function parseParenInline(state: StateInline, silent: boolean): boolean {
  const start = state.pos
  const max = state.posMax
  const src = state.src
  if (start + 3 >= max || src.charCodeAt(start + 1) !== CHAR_OPEN_PAREN) return false
  if (isEscapedAt(src, start)) return false

  let pos = start + 2
  let closePos = -1
  while (pos < max) {
    if (src.charCodeAt(pos) === CHAR_BACKSLASH) {
      if (pos + 1 < max && src.charCodeAt(pos + 1) === CHAR_CLOSE_PAREN) {
        closePos = pos
        break
      }
      pos += 2
      continue
    }
    pos++
  }

  if (closePos < 0) return false
  const tex = src.slice(start + 2, closePos)
  if (tex.trim() === '') return false
  if (!silent) {
    const token = state.push('math_inline', 'span', 0)
    token.content = tex
    token.markup = '\\('
    token.meta = { raw: src.slice(start, closePos + 2) }
  }
  state.pos = closePos + 2
  return true
}

function parseDollarInline(state: StateInline, silent: boolean): boolean {
  const start = state.pos
  const max = state.posMax
  const src = state.src
  if (start + 2 >= max || isEscapedAt(src, start)) return false

  const nextCode = src.charCodeAt(start + 1)
  if (nextCode === CHAR_DOLLAR || isWhitespaceCode(nextCode)) return false

  let pos = start + 1
  let closePos = -1
  while (pos < max) {
    const code = src.charCodeAt(pos)
    if (code === CHAR_BACKSLASH) {
      pos += 2
      continue
    }
    if (code === CHAR_DOLLAR) {
      const prevCode = src.charCodeAt(pos - 1)
      const afterCode = pos + 1 < max ? src.charCodeAt(pos + 1) : -1
      if (
        isWhitespaceCode(prevCode) ||
        afterCode === CHAR_DOLLAR ||
        (afterCode >= 0 && isAsciiAlphaNumCode(afterCode))
      ) {
        return false
      }
      closePos = pos
      break
    }
    pos++
  }

  if (closePos < 0) return false
  const tex = src.slice(start + 1, closePos)
  if (!silent) {
    const token = state.push('math_inline', 'span', 0)
    token.content = tex
    token.markup = '$'
    token.meta = { raw: src.slice(start, closePos + 1) }
  }
  state.pos = closePos + 1
  return true
}

const mathInline: RuleInline = (state, silent) => {
  const firstCode = state.src.charCodeAt(state.pos)
  if (firstCode === CHAR_BACKSLASH) return parseParenInline(state, silent)
  if (firstCode === CHAR_DOLLAR) return parseDollarInline(state, silent)
  return false
}

function mathColorFromEnv(env: unknown): string {
  if (typeof env === 'object' && env !== null && 'mathColor' in env) {
    const color = (env as { mathColor?: unknown }).mathColor
    if (typeof color === 'string' && HEX_COLOR_RE.test(color)) {
      return color
    }
  }
  return DEFAULT_MATH_COLOR
}

export function mathPlugin(md: MarkdownIt): void {
  md.block.ruler.after('fence', 'math_block', mathBlock, {
    alt: ['paragraph', 'reference', 'blockquote', 'list'],
  })
  md.inline.ruler.before('escape', 'math_inline', mathInline)

  md.renderer.rules.math_block = (tokens, idx, _options, env) => {
    const token = tokens[idx]!
    const raw = typeof token.meta?.raw === 'string' ? token.meta.raw : `$$${token.content}$$`
    return `<div class="math-block">${renderMath(md, token.content, raw, true, mathColorFromEnv(env))}</div>\n`
  }

  md.renderer.rules.math_inline = (tokens, idx, _options, env) => {
    const token = tokens[idx]!
    const raw = typeof token.meta?.raw === 'string' ? token.meta.raw : `$${token.content}$`
    return `<span class="math-inline">${renderMath(md, token.content, raw, false, mathColorFromEnv(env))}</span>`
  }
}
