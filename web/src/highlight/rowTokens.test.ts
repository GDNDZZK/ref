import { afterEach, describe, expect, it, vi } from 'vitest'
import type { LanguageInput } from 'shiki/core'
import type { DiffRow, SourceRow } from '../model/toolContent.ts'
import type { HighlightToken } from './highlighter.ts'
import { MAX_CHARS } from './highlighter.ts'
import type { LanguageId } from './languages.ts'
import { MAX_DIFF_SIDE_CHARS, highlightDiffRows, highlightSourceRows } from './rowTokens.ts'

type HighlightLinesFn = (
  lines: readonly string[],
  languageName: string,
  signal?: AbortSignal,
) => Promise<HighlightToken[][] | undefined>

type HighlightLinesOverride = (
  actual: HighlightLinesFn,
  lines: readonly string[],
  languageName: string,
  signal?: AbortSignal,
) => Promise<HighlightToken[][] | undefined>

const mocks = vi.hoisted(() => ({
  loadLanguageOverride: undefined as ((id: LanguageId) => Promise<LanguageInput>) | undefined,
  highlightLinesOverride: undefined as HighlightLinesOverride | undefined,
  highlightLinesCalls: 0,
  loadLanguageCalls: 0,
}))

vi.mock('./languages.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./languages.ts')>()
  return {
    ...actual,
    loadLanguage: (id: LanguageId) => {
      mocks.loadLanguageCalls++
      if (mocks.loadLanguageOverride) return mocks.loadLanguageOverride(id)
      return actual.loadLanguage(id)
    },
  }
})

vi.mock('./highlighter.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./highlighter.ts')>()
  return {
    ...actual,
    highlightLines: (lines: readonly string[], languageName: string, signal?: AbortSignal) => {
      mocks.highlightLinesCalls++
      if (mocks.highlightLinesOverride) {
        return mocks.highlightLinesOverride(actual.highlightLines, lines, languageName, signal)
      }
      return actual.highlightLines(lines, languageName, signal)
    },
  }
})

afterEach(() => {
  mocks.loadLanguageOverride = undefined
  mocks.highlightLinesOverride = undefined
  mocks.highlightLinesCalls = 0
  mocks.loadLanguageCalls = 0
  vi.useRealTimers()
})

describe('rowTokens', () => {
  it('diffSidesIsolated', async () => {
    const rows: DiffRow[] = [
      { kind: 'hunk', sign: '', text: '@@ -1,3 +1,3 @@' },
      { kind: 'removed', sign: '-', text: '/* old' },
      { kind: 'added', sign: '+', text: 'const x = 1;' },
      { kind: 'context', sign: '', text: 'const y = 2;' },
    ]
    const tokens = await highlightDiffRows(rows, 'src/example.ts')
    expect(tokens).toBeDefined()
    expect(tokens?.[0]).toBeUndefined()

    const addedNum = tokens?.[2]?.find((t) => t.content === '1')
    expect(addedNum?.style['--shiki-light']?.toLowerCase()).toBe('#b08000')
    expect(addedNum?.style['--shiki-dark']?.toLowerCase()).toBe('#f67400')

    const contextText = tokens?.[3]?.map((t) => t.content).join('')
    expect(contextText).toBe('const y = 2;')
    const contextNum = tokens?.[3]?.find((t) => t.content.includes('2'))
    expect(contextNum?.style['--shiki-light']?.toLowerCase()).toBe('#898887')
    expect(contextNum?.style['--shiki-dark']?.toLowerCase()).toBe('#7a7c7d')
  })

  it('gapResets', async () => {
    const rows: SourceRow[] = [
      { number: 1, text: '/* unclosed', match: false },
      'gap',
      { number: 10, text: 'const x = 1;', match: false },
    ]
    const tokens = await highlightSourceRows(rows, 'src/example.ts')
    expect(tokens).toBeDefined()
    expect(tokens?.[1]).toBeUndefined()

    const num = tokens?.[2]?.find((t) => t.content === '1')
    expect(num?.style['--shiki-light']?.toLowerCase()).toBe('#b08000')
    expect(num?.style['--shiki-dark']?.toLowerCase()).toBe('#f67400')
  })

  it('hunkResets', async () => {
    const rows: DiffRow[] = [
      { kind: 'file', sign: '', text: '+++ b/src/example.ts' },
      { kind: 'hunk', sign: '', text: '@@ -1,1 +1,1 @@' },
      { kind: 'context', sign: '', text: '/* unclosed' },
      { kind: 'hunk', sign: '', text: '@@ -10,1 +10,1 @@' },
      { kind: 'added', sign: '+', text: 'const x = 1;' },
    ]
    const tokens = await highlightDiffRows(rows, 'src/example.ts')
    expect(tokens).toBeDefined()
    expect(tokens?.[0]).toBeUndefined()
    expect(tokens?.[1]).toBeUndefined()
    expect(tokens?.[3]).toBeUndefined()

    const num = tokens?.[4]?.find((t) => t.content === '1')
    expect(num?.style['--shiki-light']?.toLowerCase()).toBe('#b08000')
    expect(num?.style['--shiki-dark']?.toLowerCase()).toBe('#f67400')
  })

  it('stripsDefaultForeground', async () => {
    const sourceRows: SourceRow[] = [{ number: 1, text: 'let foo = "hi";', match: false }]
    const sourceTokens = await highlightSourceRows(sourceRows, 'C:\\repo\\main.rs')
    const sourceIdent = sourceTokens?.[0]?.find((t) => t.content.trim() === 'foo')
    expect(sourceIdent).toBeDefined()
    expect(sourceIdent?.style['--shiki-light']).toBeUndefined()
    expect(sourceIdent?.style['--shiki-dark']).toBeUndefined()

    const sourceStr = sourceTokens?.[0]?.find((t) => t.content.includes('"hi"'))
    expect(sourceStr?.style['--shiki-light']?.toLowerCase()).toBe('#bf0303')
    expect(sourceStr?.style['--shiki-dark']?.toLowerCase()).toBe('#f44f4f')

    const diffRows: DiffRow[] = [{ kind: 'added', sign: '+', text: 'let foo = "hi";' }]
    const diffTokens = await highlightDiffRows(diffRows, 'src/main.rs')
    const diffIdent = diffTokens?.[0]?.find((t) => t.content.trim() === 'foo')
    expect(diffIdent).toBeDefined()
    expect(diffIdent?.style['--shiki-light']).toBeUndefined()
    expect(diffIdent?.style['--shiki-dark']).toBeUndefined()
  })

  it('oversizedTotalReturnsUndefined', async () => {
    const half = 'a'.repeat(110_000)
    const sourceRows: SourceRow[] = [
      { number: 1, text: half, match: false },
      'gap',
      { number: 2, text: half, match: false },
    ]
    expect(await highlightSourceRows(sourceRows, 'src/main.rs')).toBeUndefined()

    const diffRows: DiffRow[] = [
      { kind: 'hunk', sign: '', text: '@@ -1,1 +1,1 @@' },
      { kind: 'added', sign: '+', text: half },
      { kind: 'hunk', sign: '', text: '@@ -2,1 +2,1 @@' },
      { kind: 'added', sign: '+', text: half },
    ]
    expect(await highlightDiffRows(diffRows, 'src/main.rs')).toBeUndefined()

    // Boundary: exact MAX_CHARS succeeds, MAX_CHARS + 1 returns undefined.
    const exactGaps: SourceRow[] = Array.from({ length: MAX_CHARS }, () => 'gap')
    expect(await highlightSourceRows(exactGaps, 'src/main.rs')).toHaveLength(MAX_CHARS)

    const overByOneGaps: SourceRow[] = Array.from({ length: MAX_CHARS + 1 }, () => 'gap')
    expect(await highlightSourceRows(overByOneGaps, 'src/main.rs')).toBeUndefined()
  })

  it('abortsWhileWaitingForLanguage', async () => {
    let resolveLang: ((lang: LanguageInput) => void) | undefined
    const langPromise = new Promise<LanguageInput>((resolve) => {
      resolveLang = resolve
    })
    mocks.loadLanguageOverride = () => langPromise
    const rows: DiffRow[] = [
      { kind: 'hunk', sign: '', text: '@@ -1,1 +1,1 @@' },
      { kind: 'removed', sign: '-', text: 'old_value = 1' },
      { kind: 'added', sign: '+', text: 'new_value = 2' },
    ]
    const controller = new AbortController()
    const pending = highlightDiffRows(rows, 'src/example.py', controller.signal)

    await vi.waitFor(() => expect(mocks.loadLanguageCalls).toBe(1), { timeout: 5000 })
    controller.abort()
    expect(await pending).toBeUndefined()
    expect(mocks.highlightLinesCalls).toBe(1)

    resolveLang?.({ default: [] } as unknown as LanguageInput)
    await Promise.resolve()
    expect(mocks.highlightLinesCalls).toBe(1)
  })

  it('abortsBetweenDiffSides', async () => {
    const rows: DiffRow[] = [
      { kind: 'hunk', sign: '', text: '@@ -1,1 +1,1 @@' },
      { kind: 'removed', sign: '-', text: 'const oldVal = 1;' },
      { kind: 'added', sign: '+', text: 'const newVal = 2;' },
    ]
    const controller = new AbortController()
    mocks.highlightLinesOverride = async (actual, lines, languageName, signal) => {
      const res = await actual(lines, languageName, signal)
      controller.abort()
      return res
    }

    const result = await highlightDiffRows(rows, 'src/example.ts', controller.signal)
    expect(result).toBeUndefined()
    expect(mocks.highlightLinesCalls).toBe(1)
  })

  it('abortsDuringMacrotaskYields', async () => {
    vi.useFakeTimers()
    const singleHunk: DiffRow[] = [
      { kind: 'hunk', sign: '', text: '@@ -1,1 +1,1 @@' },
      { kind: 'removed', sign: '-', text: 'const a = 1;' },
      { kind: 'added', sign: '+', text: 'const b = 2;' },
    ]
    const controller1 = new AbortController()
    const pending1 = highlightDiffRows(singleHunk, 'src/example.ts', controller1.signal)
    expect(vi.getTimerCount()).toBe(1)
    controller1.abort()
    expect(vi.getTimerCount()).toBe(0)
    expect(await pending1).toBeUndefined()
    expect(mocks.highlightLinesCalls).toBe(0)

    const manyHunks: DiffRow[] = []
    for (let i = 0; i < 6; i++) {
      manyHunks.push(
        { kind: 'hunk', sign: '', text: `@@ -${i + 1},1 +${i + 1},1 @@` },
        { kind: 'removed', sign: '-', text: `const old${i} = ${i};` },
        { kind: 'added', sign: '+', text: `const next${i} = ${i};` },
      )
    }
    mocks.highlightLinesOverride = async (_actual, lines) =>
      lines.map((line) => [{ content: line, style: {} }])
    const controller2 = new AbortController()
    const pending2 = highlightDiffRows(manyHunks, 'src/example.ts', controller2.signal)
    expect(vi.getTimerCount()).toBe(1)
    await vi.advanceTimersToNextTimerAsync()
    expect(mocks.highlightLinesCalls).toBe(8)
    expect(vi.getTimerCount()).toBe(1)
    controller2.abort()
    expect(vi.getTimerCount()).toBe(0)
    expect(await pending2).toBeUndefined()
    await vi.runAllTimersAsync()
    expect(mocks.highlightLinesCalls).toBe(8)
  })

  it('skipsOversizedDiffSideWhileHighlightingOtherSides', async () => {
    const seenLengths: number[] = []
    mocks.highlightLinesOverride = (actual, lines, languageName, signal) => {
      seenLengths.push(lines.join('\n').length)
      return actual(lines, languageName, signal)
    }
    const rows: DiffRow[] = [
      { kind: 'hunk', sign: '', text: '@@ -1,1 +1,1 @@' },
      { kind: 'added', sign: '+', text: 'const a = 1;' },
      { kind: 'hunk', sign: '', text: '@@ -10,1 +10,1 @@' },
      { kind: 'removed', sign: '-', text: 'const oldVal = 2;' },
      { kind: 'added', sign: '+', text: `const huge = "${'x'.repeat(MAX_DIFF_SIDE_CHARS)}";` },
      { kind: 'hunk', sign: '', text: '@@ -20,1 +20,1 @@' },
      { kind: 'added', sign: '+', text: 'const b = 3;' },
    ]
    const tokens = await highlightDiffRows(rows, 'src/example.ts')
    expect(tokens).toBeDefined()
    expect(tokens?.[1]?.find((t) => t.content === '1')).toBeDefined()
    expect(tokens?.[3]?.find((t) => t.content === '2')).toBeDefined()
    expect(tokens?.[4]).toBeUndefined()
    expect(tokens?.[6]?.find((t) => t.content === '3')).toBeDefined()
    expect(seenLengths.length).toBeGreaterThan(0)
    expect(seenLengths.every((len) => len <= MAX_DIFF_SIDE_CHARS)).toBe(true)
  })
})
