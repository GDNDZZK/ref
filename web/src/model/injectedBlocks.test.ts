// @vitest-environment node
import { describe, expect, it } from 'vitest'
import {
  omittedMessageKey,
  parseGoalInjection,
  parseInstructionsInjection,
  shortInstructionPath,
  summarizeInstructionPaths,
} from './injectedBlocks.ts'

describe('parseGoalInjection', () => {
  it('parses text and file entries including omitted metadata and XML escapes', () => {
    const raw = [
      '<session_goal>',
      '<text>',
      'Keep **parser** pure and test `edge & cases`.',
      '</text>',
      '<file path="/repo/docs/a &amp; &quot;b&quot;.md">',
      '# Heading',
      '',
      '- item 1',
      '- item 2',
      '</file>',
      '<file path="/repo/big.log" omitted="too_large" bytes="131072">',
      'File is too large to inline.',
      '</file>',
      '<file path="/repo/pic.png" type="image" mime="image/png" bytes="4096">',
      'Attached as image #1 below.',
      '</file>',
      '</session_goal>',
    ].join('\n')

    expect(parseGoalInjection(raw)).toEqual({
      text: 'Keep **parser** pure and test `edge & cases`.',
      files: [
        {
          path: '/repo/docs/a & "b".md',
          body: '# Heading\n\n- item 1\n- item 2',
        },
        {
          path: '/repo/big.log',
          omitted: 'too_large',
          bytes: 131072,
          body: 'File is too large to inline.',
        },
        {
          path: '/repo/pic.png',
          bytes: 4096,
          body: 'Attached as image #1 below.',
        },
      ],
    })
  })

  it('does not double-unescape entities in attribute values', () => {
    const raw = '<session_goal>\n<file path="/tmp/&amp;lt;tag&amp;gt;.md">\nbody\n</file>\n</session_goal>'
    const parsed = parseGoalInjection(raw)
    expect(parsed.files[0]?.path).toBe('/tmp/&lt;tag&gt;.md')
  })

  it('supports shorthand session_goal blocks without inner text tags', () => {
    expect(parseGoalInjection('<session_goal>next</session_goal>')).toEqual({
      text: 'next',
      files: [],
    })
  })

  it('falls back to a plain text section when not wrapped in session_goal', () => {
    expect(parseGoalInjection('Plain **goal** text')).toEqual({
      text: 'Plain **goal** text',
      files: [],
    })
  })
})

describe('parseInstructionsInjection', () => {
  it('parses multiple instructions entries with omitted metadata', () => {
    const raw = [
      'Loaded directory instructions for files read in this turn:',
      '<instructions path="/home/user/project/src/AGENTS.md">',
      '## Rules',
      '',
      '```ts',
      '  const kept = true',
      '```',
      '</instructions>',
      '',
      '<instructions path="/home/user/project/a &amp; b/CLAUDE.md" omitted="budget_exceeded" bytes="8192">',
      'Epoch dynamic instruction budget exceeded.',
      '</instructions>',
    ].join('\n')

    expect(parseInstructionsInjection(raw)).toEqual({
      entries: [
        {
          path: '/home/user/project/src/AGENTS.md',
          body: '## Rules\n\n```ts\n  const kept = true\n```',
        },
        {
          path: '/home/user/project/a & b/CLAUDE.md',
          omitted: 'budget_exceeded',
          bytes: 8192,
          body: 'Epoch dynamic instruction budget exceeded.',
        },
      ],
    })
  })

  it('falls back to a single untagged entry when no instructions tags are present', () => {
    expect(parseInstructionsInjection('Fallback **markdown** rules')).toEqual({
      entries: [{ path: '', body: 'Fallback **markdown** rules' }],
    })
  })
})

describe('instruction path summaries', () => {
  it('shortens unix and windows paths to their last two segments', () => {
    expect(shortInstructionPath('/home/user/project/src/AGENTS.md')).toBe('src/AGENTS.md')
    expect(shortInstructionPath('C:\\repo\\web\\AGENTS.md')).toBe('web/AGENTS.md')
    expect(shortInstructionPath('AGENTS.md')).toBe('AGENTS.md')
    expect(shortInstructionPath('/AGENTS.md')).toBe('AGENTS.md')
  })

  it('summarizes single, multiple, and empty path lists', () => {
    expect(summarizeInstructionPaths([])).toBe('')
    expect(summarizeInstructionPaths(['/repo/src/AGENTS.md'])).toBe('src/AGENTS.md')
    expect(
      summarizeInstructionPaths(['/repo/src/AGENTS.md', '/repo/web/AGENTS.md', '/repo/a/CLAUDE.md']),
    ).toBe('src/AGENTS.md +2')
  })
})

describe('omittedMessageKey', () => {
  it('maps known omission reasons including unreadable and falls back cleanly', () => {
    expect(omittedMessageKey('too_large')).toBe('injected.omittedTooLarge')
    expect(omittedMessageKey('budget_exceeded')).toBe('injected.omittedBudget')
    expect(omittedMessageKey('unreadable')).toBe('injected.omittedUnreadable')
    expect(omittedMessageKey('something_else')).toBe('injected.omittedFallback')
  })
})
