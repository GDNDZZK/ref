// Attribute-free inline tags: <b> <strong> <i> <em> <u> <ins> <s> <del> <sup> <sub> <code> <kbd> <mark>
// (exactly "<name>" / "</name>", any letter case) format their content when they open and close in the
// same container (block and Markdown span); <br>, <br/>, <br /> break the line. Anything else stays text.
// `html` stays off: only these exact tags are recognized, rendered as tokens without attributes, so
// nothing reaches the page as raw HTML.

import type { MarkdownIt, StateInline, Token } from 'markdown-it'

const LESS_THAN = 0x3c
const BARE_BREAK_TAG = /^<br[ \t]*\/?>/i
const INLINE_TAG = /^<(\/?)([a-z]+)>/i
const PENDING_TAG = 'inline_tag'

// Source tag name -> the element it renders as. Using Map avoids matching Object prototype keys.
const RENDERED_TAG = new Map<string, string>([
  ['b', 'strong'],
  ['strong', 'strong'],
  ['i', 'em'],
  ['em', 'em'],
  ['u', 'u'],
  ['ins', 'u'],
  ['s', 's'],
  ['del', 's'],
  ['sup', 'sup'],
  ['sub', 'sub'],
  ['code', 'code'],
  ['kbd', 'kbd'],
  ['mark', 'mark'],
])

interface PendingTagMeta {
  name: string
  rendered: string
  closing: boolean
}

interface PendingTagEntry {
  name: string
  token: Token
  rendered: string
}

export function startsWithInlineTag(source: string): boolean {
  if (BARE_BREAK_TAG.test(source)) return true
  const name = INLINE_TAG.exec(source)?.[2]?.toLowerCase()
  return !!name && RENDERED_TAG.has(name)
}

function inlineTag(state: StateInline, silent: boolean): boolean {
  if (state.src.charCodeAt(state.pos) !== LESS_THAN) return false

  const rest = state.src.slice(state.pos, state.posMax)
  const breakMatch = BARE_BREAK_TAG.exec(rest)
  if (breakMatch) {
    if (!silent) state.push('hardbreak', 'br', 0)
    state.pos += breakMatch[0].length
    return true
  }

  const tagMatch = INLINE_TAG.exec(rest)
  if (!tagMatch) return false

  const name = tagMatch[2]?.toLowerCase()
  if (!name) return false
  const rendered = RENDERED_TAG.get(name)
  if (!rendered) return false

  if (!silent) {
    const token = state.push(PENDING_TAG, '', 0)
    token.content = tagMatch[0]
    token.meta = { name, rendered, closing: tagMatch[1] === '/' } satisfies PendingTagMeta
  }
  state.pos += tagMatch[0].length
  return true
}

function findMatchingOpener(frame: PendingTagEntry[], name: string): number {
  for (let i = frame.length - 1; i >= 0; i--) {
    if (frame[i]?.name === name) return i
  }
  return -1
}

function pairInlineTags(state: StateInline): boolean {
  const { tokens } = state
  const frames: PendingTagEntry[][] = [[]]

  for (const token of tokens) {
    if (token.nesting === 1) {
      frames.push([])
      continue
    }
    if (token.nesting === -1) {
      frames.pop()
      continue
    }
    if (token.type !== PENDING_TAG) continue

    const meta = token.meta as unknown as PendingTagMeta
    const frame = frames[frames.length - 1]!

    if (!meta.closing) {
      frame.push({ name: meta.name, token, rendered: meta.rendered })
      continue
    }

    const matchIndex = findMatchingOpener(frame, meta.name)
    if (matchIndex < 0) continue

    const opener = frame[matchIndex]!
    opener.token.type = 'inline_tag_open'
    opener.token.tag = opener.rendered
    opener.token.nesting = 1

    token.type = 'inline_tag_close'
    token.tag = opener.rendered
    token.nesting = -1

    frame.length = matchIndex
  }

  for (const token of tokens) {
    if (token.type === PENDING_TAG) token.type = 'text'
  }
  return true
}

export function inlineTagsPlugin(md: MarkdownIt): void {
  md.inline.ruler.before('html_inline', 'inline-tag', inlineTag)
  md.inline.ruler2.push('inline-tag-pairs', pairInlineTags)
}
