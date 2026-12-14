import { describe, expect, it } from 'vitest'
import type { DiffRow, SourceRow } from '../model/toolContent.ts'
import { MAX_CHARS } from './highlighter.ts'
import { highlightDiffRows, highlightSourceRows } from './rowTokens.ts'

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

    // Boundary: exact MAX_CHARS (text.length + 1) succeeds, MAX_CHARS + 1 returns undefined.
    const exactSource: SourceRow[] = [{ number: 1, text: 'a'.repeat(MAX_CHARS - 1), match: false }]
    expect(await highlightSourceRows(exactSource, 'src/main.rs')).toBeDefined()

    const overByOneSource: SourceRow[] = [{ number: 1, text: 'a'.repeat(MAX_CHARS - 1), match: false }, 'gap']
    expect(await highlightSourceRows(overByOneSource, 'src/main.rs')).toBeUndefined()
  })
})
