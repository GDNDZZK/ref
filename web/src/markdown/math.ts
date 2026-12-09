// LaTeX math plugin for markdown-it using KaTeX MathML-only output (zero inline styles).

import katex from 'katex'
import type { MarkdownIt, StateBlock, StateInline } from 'markdown-it'

type RuleBlock = (state: StateBlock, startLine: number, endLine: number, silent: boolean) => boolean
type RuleInline = (state: StateInline, silent: boolean) => boolean

const BLOCK_MAX_INDENT = 4
const CHAR_DOLLAR = 0x24
const CHAR_BACKSLASH = 0x5c
const CHAR_OPEN_PAREN = 0x28
const CHAR_CLOSE_PAREN = 0x29
const CHAR_DIGIT_0 = 0x30
const CHAR_DIGIT_9 = 0x39
const CHAR_UPPER_A = 0x41
const CHAR_UPPER_Z = 0x5a
const CHAR_LOWER_A = 0x61
const CHAR_LOWER_Z = 0x7a

const KATEX_OPTIONS = {
  output: 'mathml' as const,
  strict: 'ignore' as const,
  throwOnError: true,
  trust: false,
  maxExpand: 1000,
  maxSize: 10,
}

const MATH_CACHE_MAX = 256
const mathCache = new Map<string, string | null>()

const SAFE_URL_SCHEME = /^(https?|mailto):/i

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

function sanitizeKatexMarkup(markup: string): string {
  return markup.replace(/<([a-zA-Z][\w:-]*)([^>]*)>/g, (_full, tag: string, attrs: string) => {
    if (!attrs) return `<${tag}>`
    const cleaned = attrs
      .replace(/\s+style\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, '')
      .replace(/\s+on[a-z]+\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, '')
      .replace(
        /\s+(href|src|xlink:href)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/gi,
        (
          attrMatch,
          _name: string,
          dq: string | undefined,
          sq: string | undefined,
          bare: string | undefined,
        ) => {
          const url = (dq ?? sq ?? bare ?? '').trim()
          return SAFE_URL_SCHEME.test(url) ? attrMatch : ''
        },
      )
    return `<${tag}${cleaned}>`
  })
}

function setCachedMath(key: string, value: string | null): void {
  if (mathCache.size >= MATH_CACHE_MAX) {
    const oldest = mathCache.keys().next().value
    if (oldest !== undefined) mathCache.delete(oldest)
  }
  mathCache.set(key, value)
}

function renderMath(md: MarkdownIt, tex: string, raw: string, displayMode: boolean): string {
  const key = `${displayMode ? '1' : '0'}:${tex}`
  const cached = mathCache.get(key)
  if (cached !== undefined) {
    return cached ?? md.utils.escapeHtml(raw)
  }
  try {
    const rendered = sanitizeKatexMarkup(katex.renderToString(tex, { ...KATEX_OPTIONS, displayMode }))
    setCachedMath(key, rendered)
    return rendered
  } catch {
    setCachedMath(key, null)
    return md.utils.escapeHtml(raw)
  }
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

  let nextLine = startLine + 1
  let closingLineTrimmed: string | undefined
  while (nextLine < endLine) {
    if (state.sCount[nextLine]! < state.blkIndent) break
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
    parts.push(state.getLines(startLine + 1, nextLine, state.blkIndent, false))
  }
  const lastBody = closingLineTrimmed.slice(0, -closeDelim.length)
  if (lastBody.trim() !== '') parts.push(lastBody)

  const tex = parts.join('\n').trim()
  const raw = state.getLines(startLine, nextLine + 1, state.blkIndent, false).trimEnd()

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

export function mathPlugin(md: MarkdownIt): void {
  md.block.ruler.after('fence', 'math_block', mathBlock, {
    alt: ['paragraph', 'reference', 'blockquote', 'list'],
  })
  md.inline.ruler.before('escape', 'math_inline', mathInline)

  md.renderer.rules.math_block = (tokens, idx) => {
    const token = tokens[idx]!
    const raw = typeof token.meta?.raw === 'string' ? token.meta.raw : `$$${token.content}$$`
    return `<div class="math-block">${renderMath(md, token.content, raw, true)}</div>\n`
  }

  md.renderer.rules.math_inline = (tokens, idx) => {
    const token = tokens[idx]!
    const raw = typeof token.meta?.raw === 'string' ? token.meta.raw : `$${token.content}$`
    return `<span class="math-inline">${renderMath(md, token.content, raw, false)}</span>`
  }
}
