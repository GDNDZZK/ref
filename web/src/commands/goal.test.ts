import { describe, expect, it } from 'vitest'
import {
  applyGoalAction,
  GoalCommandError,
  lastGoalArgToken,
  normalizeNextGoal,
  parseGoalCommand,
  quoteGoalPath,
  resolveRemoveFiles,
  splitGoalPaths,
} from './goal.ts'

describe('goal command helpers', () => {
  it('parses all /goal subcommands including aliases and quoted paths', () => {
    expect(parseGoalCommand('')).toEqual({ kind: 'show' })
    expect(parseGoalCommand('   ')).toEqual({ kind: 'show' })
    expect(parseGoalCommand('show')).toEqual({ kind: 'show' })
    expect(parseGoalCommand('SHOW')).toEqual({ kind: 'show' })
    expect(parseGoalCommand('text Keep tests green')).toEqual({ kind: 'text', text: 'Keep tests green' })
    expect(parseGoalCommand('TEXT  Multi  word goal  ')).toEqual({
      kind: 'text',
      text: 'Multi  word goal',
    })
    expect(parseGoalCommand('add README.md "docs/my spec.md" \'notes/a b.txt\'')).toEqual({
      kind: 'add',
      files: ['README.md', 'docs/my spec.md', 'notes/a b.txt'],
    })
    expect(parseGoalCommand('files src/a.ts src/b.ts')).toEqual({
      kind: 'files',
      files: ['src/a.ts', 'src/b.ts'],
    })
    expect(parseGoalCommand('remove "docs/my spec.md"')).toEqual({
      kind: 'remove',
      files: ['docs/my spec.md'],
    })
    expect(parseGoalCommand('rm a.md')).toEqual({ kind: 'remove', files: ['a.md'] })
    expect(parseGoalCommand('clear')).toEqual({ kind: 'clear', target: 'all' })
    expect(parseGoalCommand('clear text')).toEqual({ kind: 'clear', target: 'text' })
    expect(parseGoalCommand('clear FILES')).toEqual({ kind: 'clear', target: 'files' })
  })

  it('rejects invalid subcommands, missing args, bad clear target, and unclosed quotes', () => {
    expect(() => parseGoalCommand('text   ')).toThrow(GoalCommandError)
    expect(() => parseGoalCommand('add')).toThrow(GoalCommandError)
    expect(() => parseGoalCommand('files   ')).toThrow(GoalCommandError)
    expect(() => parseGoalCommand('remove')).toThrow(GoalCommandError)
    expect(() => parseGoalCommand('clear bogus')).toThrow(GoalCommandError)
    expect(() => parseGoalCommand('show extra')).toThrow(GoalCommandError)
    expect(() => parseGoalCommand('bogus')).toThrow(GoalCommandError)
    expect(() => splitGoalPaths('"unclosed path')).toThrow(GoalCommandError)
  })

  it('tokenizes last arg for completion and quotes paths with spaces', () => {
    expect(lastGoalArgToken('')).toEqual({ startOffset: 0, query: '', quote: null })
    expect(lastGoalArgToken('src/a.ts ')).toEqual({ startOffset: 9, query: '', quote: null })
    expect(lastGoalArgToken('src/a.ts my')).toEqual({ startOffset: 9, query: 'my', quote: null })
    expect(lastGoalArgToken('"docs/my ')).toEqual({ startOffset: 0, query: 'docs/my ', quote: '"' })
    expect(lastGoalArgToken("a.md 'notes/p")).toEqual({ startOffset: 5, query: 'notes/p', quote: "'" })

    expect(quoteGoalPath('README.md')).toBe('README.md')
    expect(quoteGoalPath('docs/my spec.md')).toBe('"docs/my spec.md"')
    expect(quoteGoalPath('a"b.md')).toBe('"a\\"b.md"')
  })

  it('removes files by exact path, normalized suffix, or unique basename and rejects ambiguity/misses', () => {
    const files = ['/repo/src/a.ts', '/repo/docs/spec.md', '/repo/sub/spec.md', 'C:\\work\\note.md']
    expect(resolveRemoveFiles(files, ['/repo/src/a.ts'])).toEqual([
      '/repo/docs/spec.md',
      '/repo/sub/spec.md',
      'C:\\work\\note.md',
    ])
    expect(resolveRemoveFiles(files, ['docs/spec.md'])).toEqual([
      '/repo/src/a.ts',
      '/repo/sub/spec.md',
      'C:\\work\\note.md',
    ])
    expect(resolveRemoveFiles(files, ['note.md'])).toEqual([
      '/repo/src/a.ts',
      '/repo/docs/spec.md',
      '/repo/sub/spec.md',
    ])
    expect(resolveRemoveFiles(files, ['a.ts'])).toEqual([
      '/repo/docs/spec.md',
      '/repo/sub/spec.md',
      'C:\\work\\note.md',
    ])
    expect(() => resolveRemoveFiles(files, ['spec.md'])).toThrow(/ambiguous/)
    expect(() => resolveRemoveFiles(files, ['missing.md'])).toThrow(/not in the current goal/)
  })

  it('normalizes and applies goal actions cleanly', () => {
    expect(normalizeNextGoal('   ', [])).toBeNull()
    expect(normalizeNextGoal('  hi ', ['a.md', 'a.md', 'b.md'])).toEqual({
      text: 'hi',
      files: ['a.md', 'b.md'],
    })

    const initial = { text: 'Initial', files: ['a.md'] }
    expect(applyGoalAction(initial, { kind: 'text', text: 'Updated' })).toEqual({
      text: 'Updated',
      files: ['a.md'],
    })
    expect(applyGoalAction(initial, { kind: 'add', files: ['a.md', 'b.md'] })).toEqual({
      text: 'Initial',
      files: ['a.md', 'b.md'],
    })
    expect(applyGoalAction(initial, { kind: 'files', files: ['c.md'] })).toEqual({
      text: 'Initial',
      files: ['c.md'],
    })
    expect(applyGoalAction(initial, { kind: 'remove', files: ['a.md'] })).toEqual({ text: 'Initial' })
    expect(applyGoalAction(initial, { kind: 'clear', target: 'text' })).toEqual({ files: ['a.md'] })
    expect(applyGoalAction(initial, { kind: 'clear', target: 'files' })).toEqual({ text: 'Initial' })
    expect(applyGoalAction(initial, { kind: 'clear', target: 'all' })).toBeNull()
  })
})
