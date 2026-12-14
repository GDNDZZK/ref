import { describe, expect, it } from 'vitest'
import { findSafeCommitOffset, hasLinkReferenceDefinition } from './streamCommit.ts'

describe('findSafeCommitOffset', () => {
  const vectors: ReadonlyArray<readonly [string, string, number]> = [
    ['basic paragraph break', 'a\n\nb', 3],
    ['no line after blank line', 'a\n\n', 0],
    ['multiple paragraphs return last safe boundary', 'a\n\nb\n\nc', 6],
    ['blank line inside fence ignored, after close accepted', '```\nx\n\ny\n```\n\nz', 14],
    ['unclosed fence never commits', '```\nx\n\ny', 0],
    ['shorter closing fence does not close', '~~~~\nx\n~~~\n\ny', 0],
    ['loose unordered list stays together', '- a\n\n- b', 0],
    ['col-0 non-list paragraph after list commits', '- a\n\nb', 5],
    ['indented continuation after list stays together', '- a\n\n  b', 0],
    ['tab-indented continuation after list stays together', '- a\n\n\tb\n\n- c', 0],
    ['list context continues across indented continuations', '- a\n\n  b\n\n  c', 0],
    ['loose ordered list stays together, col-0 paragraph after commits', '1. a\n\n2. b\n\nc', 12],
    ['adjacent blockquotes stay together', '> q\n\n> r', 0],
    ['non-quote paragraph after blockquote commits', '> q\n\nr', 5],
    ['indented code block (4 spaces) does not commit', 'p\n\n    code', 0],
    ['tab-indented code block does not commit', 'p\n\n\tcode', 0],
    ['multiple consecutive blank lines skipped', 'p\n\n\n\nq', 5],
    ['blank line inside multiline $$ math ignored, after close commits', '$$\na\n\nb\n$$\n\nc', 12],
    ['unclosed $$ multiline math never commits', '$$\na\n\nb', 0],
    ['unclosed \\[ multiline math never commits', '\\[\na\n\nb', 0],
    ['single-line closed $$ math followed by blank line commits', '$$x$$\n\ny', 7],
    ['CRLF line endings supported', 'p\r\n\r\nq', 5],
  ]

  it.each(vectors)('%s', (_name, input, expected) => {
    expect(findSafeCommitOffset(input)).toBe(expected)
  })
})

describe('hasLinkReferenceDefinition', () => {
  const vectors: ReadonlyArray<readonly [string, string, boolean]> = [
    ['top-level link reference definition', '[a]: http://x', true],
    ['list-indented link reference definition', '- [a]: x', true],
    ['link reference inside fenced code block ignored', '```\n[a]: x\n```', false],
    ['inline references without definition', 'see [a] and [b]', false],
  ]

  it.each(vectors)('%s', (_name, input, expected) => {
    expect(hasLinkReferenceDefinition(input)).toBe(expected)
  })
})
