// Top-level safe commit offset detection and link reference scanning for incremental Markdown.

const MAX_INDENT = 3
const MIN_FENCE_LENGTH = 3
const CHAR_SPACE = 0x20
const CHAR_TAB = 0x09
const CHAR_BACKSLASH = 0x5c
const CHAR_DOLLAR = 0x24

const BLANK_LINE_RE = /^[ \t\r]*$/
const LIST_ITEM_RE = /^ {0,3}(?:[-+*]|[0-9]{1,9}[.)])(?:[ \t\r]|$)/
const LINK_REF_DEF_RE = /\[[^\]\n]+\]:/

interface Fence {
  readonly marker: '`' | '~'
  readonly length: number
}

type MathDelimiter = '$$' | '\\]'

function countLeadingSpaces(line: string): number {
  let count = 0
  while (line.charCodeAt(count) === CHAR_SPACE) count++
  return count
}

function countLeadingChar(text: string, ch: string): number {
  let count = 0
  while (text[count] === ch) count++
  return count
}

function parseOpeningFence(line: string): Fence | null {
  const indent = countLeadingSpaces(line)
  if (indent > MAX_INDENT || indent === line.length) return null

  const marker = line.charAt(indent)
  if (marker !== '`' && marker !== '~') return null

  const rest = line.slice(indent)
  const length = countLeadingChar(rest, marker)
  if (length < MIN_FENCE_LENGTH) return null

  const info = rest.slice(length)
  if (marker === '`' && info.includes('`')) return null

  return { marker, length }
}

function closesFence(fence: Fence, line: string): boolean {
  const indent = countLeadingSpaces(line)
  if (indent > MAX_INDENT) return false

  const rest = line.slice(indent)
  const length = countLeadingChar(rest, fence.marker)
  return length >= fence.length && BLANK_LINE_RE.test(rest.slice(length))
}

function isEscapedAt(text: string, index: number): boolean {
  let backslashes = 0
  for (let i = index - 1; i >= 0 && text.charCodeAt(i) === CHAR_BACKSLASH; i--) {
    backslashes++
  }
  return backslashes % 2 === 1
}

function hasSingleLineClose(afterOpen: string, closeDelim: MathDelimiter): boolean {
  for (let i = 0; i < afterOpen.length; i++) {
    const ch = afterOpen.charCodeAt(i)
    if (ch === CHAR_BACKSLASH) {
      if (closeDelim === '\\]' && afterOpen[i + 1] === ']') return true
      i++
      continue
    }
    if (closeDelim === '$$' && ch === CHAR_DOLLAR && afterOpen[i + 1] === '$') {
      return true
    }
  }
  return false
}

function parseOpeningMath(line: string): MathDelimiter | null {
  const indent = countLeadingSpaces(line)
  if (indent > MAX_INDENT) return null

  const afterIndent = line.slice(indent)
  let closeDelim: MathDelimiter | null = null
  if (afterIndent.startsWith('$$')) closeDelim = '$$'
  else if (afterIndent.startsWith('\\[')) closeDelim = '\\]'
  if (!closeDelim) return null

  const afterOpen = afterIndent.slice(closeDelim.length)
  return hasSingleLineClose(afterOpen, closeDelim) ? null : closeDelim
}

function closesMath(closeDelim: MathDelimiter, line: string): boolean {
  const trimmed = line.trimEnd()
  return trimmed.endsWith(closeDelim) && !isEscapedAt(trimmed, trimmed.length - closeDelim.length)
}

function isQuoteLine(line: string): boolean {
  const indent = countLeadingSpaces(line)
  return indent <= MAX_INDENT && line.charAt(indent) === '>'
}

export function findSafeCommitOffset(markdown: string): number {
  let lastCandidateOffset = 0
  let sawBlank = false
  let openFence: Fence | null = null
  let openMath: MathDelimiter | null = null
  let inListBlock = false
  let lastNonBlankWasQuote = false

  let pos = 0
  const length = markdown.length

  while (pos < length) {
    const nl = markdown.indexOf('\n', pos)
    const lineEnd = nl < 0 ? length : nl
    const line = markdown.slice(pos, lineEnd)
    const lineStart = pos
    pos = nl < 0 ? length : nl + 1

    if (openFence) {
      if (closesFence(openFence, line)) {
        openFence = null
        lastNonBlankWasQuote = false
      }
      sawBlank = false
      continue
    }

    if (openMath) {
      if (closesMath(openMath, line)) {
        openMath = null
        lastNonBlankWasQuote = false
      }
      sawBlank = false
      continue
    }

    if (BLANK_LINE_RE.test(line)) {
      sawBlank = true
      continue
    }

    const startsWithTab = line.charCodeAt(0) === CHAR_TAB
    const indent = countLeadingSpaces(line)

    if (sawBlank && !startsWithTab && indent <= MAX_INDENT) {
      const listAllows = !inListBlock || (indent === 0 && !LIST_ITEM_RE.test(line))
      const quoteAllows = !lastNonBlankWasQuote || !isQuoteLine(line)
      if (listAllows && quoteAllows) {
        lastCandidateOffset = lineStart
      }
    }

    const afterBlank = sawBlank
    sawBlank = false

    const fence = parseOpeningFence(line)
    if (fence) {
      openFence = fence
      if (indent === 0) inListBlock = false
      lastNonBlankWasQuote = false
      continue
    }

    const mathDelim = parseOpeningMath(line)
    if (mathDelim) {
      openMath = mathDelim
      if (indent === 0) inListBlock = false
      lastNonBlankWasQuote = false
      continue
    }

    lastNonBlankWasQuote = isQuoteLine(line)
    if (LIST_ITEM_RE.test(line)) {
      inListBlock = true
    } else if (afterBlank && !startsWithTab && indent === 0) {
      inListBlock = false
    }
  }

  return lastCandidateOffset
}

export function hasLinkReferenceDefinition(markdown: string): boolean {
  let openFence: Fence | null = null
  let pos = 0
  const length = markdown.length

  while (pos < length) {
    const nl = markdown.indexOf('\n', pos)
    const lineEnd = nl < 0 ? length : nl
    const line = markdown.slice(pos, lineEnd)
    pos = nl < 0 ? length : nl + 1

    if (openFence) {
      if (closesFence(openFence, line)) openFence = null
      continue
    }

    const fence = parseOpeningFence(line)
    if (fence) {
      openFence = fence
      continue
    }

    if (LINK_REF_DEF_RE.test(line)) return true
  }

  return false
}
