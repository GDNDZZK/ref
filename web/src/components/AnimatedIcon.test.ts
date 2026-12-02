import { mount } from '@vue/test-utils'
import { readdirSync, readFileSync } from 'node:fs'
import { join, relative, resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import AnimatedIcon from './AnimatedIcon.vue'
import animatedIconSource from './AnimatedIcon.vue?raw'

function collectVueFiles(dir: string): string[] {
  const files: string[] = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name)
    if (entry.isDirectory()) {
      files.push(...collectVueFiles(full))
    } else if (entry.isFile() && entry.name.endsWith('.vue')) {
      files.push(full)
    }
  }
  return files
}

function scopedStyleBlocks(source: string): string[] {
  const blocks: string[] = []
  const pattern = /<style\b([^>]*)>([\s\S]*?)<\/style>/gi
  for (const match of source.matchAll(pattern)) {
    const attrs = match[1] ?? ''
    if (/\bscoped\b/i.test(attrs)) blocks.push(match[2] ?? '')
  }
  return blocks
}

function unscopedStyleBlocks(source: string): string[] {
  const blocks: string[] = []
  const pattern = /<style\b([^>]*)>([\s\S]*?)<\/style>/gi
  for (const match of source.matchAll(pattern)) {
    const attrs = match[1] ?? ''
    if (!/\bscoped\b/i.test(attrs)) blocks.push(match[2] ?? '')
  }
  return blocks
}

function matchingParenEnd(text: string, openIndex: number): number {
  let depth = 0
  for (let i = openIndex; i < text.length; i++) {
    const ch = text[i]
    if (ch === '(') depth++
    else if (ch === ')') {
      depth--
      if (depth === 0) return i
    }
  }
  return -1
}

function findGlobalWithTrailingSelector(css: string): string[] {
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')
  const violations: string[] = []
  let searchFrom = 0
  while (searchFrom < stripped.length) {
    const index = stripped.indexOf(':global(', searchFrom)
    if (index < 0) break
    const closeIndex = matchingParenEnd(stripped, index + ':global'.length)
    if (closeIndex < 0) break
    let tailEnd = closeIndex + 1
    while (tailEnd < stripped.length && !',{}'.includes(stripped[tailEnd]!)) tailEnd++
    const trailing = stripped.slice(closeIndex + 1, tailEnd).trim()
    if (trailing !== '') violations.push(stripped.slice(index, tailEnd).trim())
    searchFrom = closeIndex + 1
  }
  return violations
}

function addSelectorParts(selectors: string[], header: string): void {
  for (const part of header.split(',')) {
    const trimmed = part.trim()
    if (trimmed !== '') selectors.push(trimmed)
  }
}

function topLevelSelectors(css: string): string[] {
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')
  const selectors: string[] = []
  const stack: ('media' | 'other' | 'rule')[] = []
  let start = 0
  for (let i = 0; i < stripped.length; i++) {
    const ch = stripped[i]
    if (ch === '}') {
      stack.pop()
      start = i + 1
      continue
    }
    if (ch !== '{') continue
    const header = stripped.slice(start, i).trim()
    start = i + 1
    if (header.startsWith('@media')) {
      stack.push('media')
    } else if (header.startsWith('@')) {
      stack.push('other')
    } else {
      const insideRuleOrKeyframes = stack.some((kind) => kind === 'other' || kind === 'rule')
      if (!insideRuleOrKeyframes) addSelectorParts(selectors, header)
      stack.push('rule')
    }
  }
  return selectors
}

describe('AnimatedIcon', () => {
  it('never places :global(...) before trailing selectors in any scoped Vue style block', () => {
    const srcRoot = resolve(process.cwd(), 'src')
    const vueFiles = collectVueFiles(srcRoot)
    expect(vueFiles.length).toBeGreaterThan(0)

    const offenses: string[] = []
    for (const file of vueFiles) {
      const source = readFileSync(file, 'utf8')
      for (const block of scopedStyleBlocks(source)) {
        for (const hit of findGlobalWithTrailingSelector(block)) {
          offenses.push(`${relative(srcRoot, file)}: ${hit}`)
        }
      }
    }
    expect(offenses).toEqual([])
  })

  it('scopes all unscoped hover and reduced-motion rules under .animated-icon', () => {
    const scoped = scopedStyleBlocks(animatedIconSource)
    expect(scoped).toHaveLength(1)
    expect(scoped[0]).not.toContain(':global(')

    const unscoped = unscopedStyleBlocks(animatedIconSource)
    expect(unscoped).toHaveLength(1)
    const selectors = topLevelSelectors(unscoped[0]!)
    expect(selectors.length).toBeGreaterThan(0)
    for (const selector of selectors) {
      expect(selector).toMatch(/\.animated-icon\b/)
    }
  })

  it('renders bell and stash count parts inside .animated-icon', () => {
    const bell = mount(AnimatedIcon, { props: { name: 'bell' } })
    expect(bell.classes()).toContain('animated-icon')
    expect(bell.find('.bell-dome').exists()).toBe(true)
    expect(bell.find('.bell-clapper').exists()).toBe(true)
    expect(bell.find('.bell-waves').exists()).toBe(true)

    const stash = mount(AnimatedIcon, { props: { name: 'stash', count: 3 } })
    expect(stash.find('.stash-count').text()).toBe('3')
  })
})
