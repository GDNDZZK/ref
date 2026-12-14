import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { hasBalancedMathBraces, preloadMathEngine, renderMathBlock } from './math.ts'

const renderMathSvgSpy = vi.hoisted(() => vi.fn())

vi.mock('./mathEngine.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./mathEngine.ts')>()
  return {
    ...actual,
    renderMathSvg: (...args: Parameters<typeof actual.renderMathSvg>) => {
      renderMathSvgSpy(...args)
      return actual.renderMathSvg(...args)
    },
  }
})

describe('hasBalancedMathBraces', () => {
  const vectors: ReadonlyArray<readonly [string, string, boolean]> = [
    ['balanced braces', '\\frac{a}{b}', true],
    ['single escaped brace ignored', '\\{', true],
    ['double backslash escapes itself before unclosed brace', '\\\\{', false],
    ['negative depth mid-expression', '}{', false],
    ['non-zero depth at end', '{', false],
    ['empty string is balanced', '', true],
  ]

  it.each(vectors)('%s', (_name, input, expected) => {
    expect(hasBalancedMathBraces(input)).toBe(expected)
  })
})

describe('renderMathBlock cache option', () => {
  beforeAll(async () => {
    await preloadMathEngine()
  })

  beforeEach(() => {
    renderMathSvgSpy.mockClear()
  })

  it('does not write success or error entries when cache is false, but reads existing cache hits', () => {
    const tex = 'a_{nocache} = 42'
    const first = renderMathBlock(tex, false, { cache: false })
    expect(first.status).toBe('ready')
    expect(renderMathSvgSpy).toHaveBeenCalledTimes(1)

    const second = renderMathBlock(tex, false, { cache: false })
    expect(second.status).toBe('ready')
    expect(renderMathSvgSpy).toHaveBeenCalledTimes(2)

    const cachedWrite = renderMathBlock(tex, false)
    expect(cachedWrite.status).toBe('ready')
    expect(renderMathSvgSpy).toHaveBeenCalledTimes(3)

    const readFromExistingCache = renderMathBlock(tex, false, { cache: false })
    expect(readFromExistingCache).toEqual(cachedWrite)
    expect(renderMathSvgSpy).toHaveBeenCalledTimes(3)

    const badTex = '\\frac{42}{'
    expect(renderMathBlock(badTex, false, { cache: false })).toEqual({ status: 'error' })
    expect(renderMathSvgSpy).toHaveBeenCalledTimes(4)

    expect(renderMathBlock(badTex, false)).toEqual({ status: 'error' })
    expect(renderMathSvgSpy).toHaveBeenCalledTimes(5)
  })
})
