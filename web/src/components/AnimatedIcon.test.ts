import { mount } from '@vue/test-utils'
import { readdirSync, readFileSync } from 'node:fs'
import { join, relative, resolve } from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, nextTick, ref } from 'vue'
import AnimatedIcon, { type AnimatedIconName } from './AnimatedIcon.vue'
import animatedIconSource from './AnimatedIcon.vue?raw'
import ImageLightbox from './ImageLightbox.vue'
import { createAppI18n } from '../i18n/index.ts'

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
  afterEach(() => {
    vi.restoreAllMocks()
    vi.useRealTimers()
    document.body.innerHTML = ''
  })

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
    bell.unmount()

    const stash = mount(AnimatedIcon, { props: { name: 'stash', count: 3 } })
    expect(stash.find('.stash-count').text()).toBe('3')
    stash.unmount()
  })

  it('morphs bell and bell-off in a single SVG and rings on host click and unmute', async () => {
    vi.useFakeTimers()
    const iconName = ref<AnimatedIconName>('bell')
    const Host = defineComponent({
      components: { AnimatedIcon },
      setup: () => ({ iconName }),
      template: '<button type="button"><AnimatedIcon :name="iconName" /></button>',
    })
    const wrapper = mount(Host, { attachTo: document.body })
    const btn = wrapper.find('button').element as HTMLButtonElement
    const svgBefore = wrapper.find('svg').element

    // Clicking the outer host button triggers ringing on bell.
    btn.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await nextTick()
    expect(wrapper.find('.animated-icon').classes()).toContain('is-ringing')
    vi.advanceTimersByTime(120)
    await nextTick()
    const wavesStyle = wrapper.find('.bell-waves').attributes('style') ?? ''
    expect(wavesStyle).not.toContain('opacity: 0;')
    expect(wrapper.find('.bell-dome').attributes('transform')).toContain('rotate(')

    // Toggle to bell-off: same SVG DOM element is preserved, mask & slash appear.
    iconName.value = 'bell-off'
    await nextTick()
    vi.advanceTimersByTime(100)
    await nextTick()
    const slashX2Mid = Number(wrapper.find('.bell-slash').attributes('x2'))
    expect(slashX2Mid).toBeGreaterThan(3.6)
    expect(slashX2Mid).toBeLessThan(16.4)

    vi.advanceTimersByTime(220)
    await nextTick()
    expect(wrapper.find('svg').element).toBe(svgBefore)
    expect(wrapper.find('.bell-slash').exists()).toBe(true)
    expect(wrapper.find('mask line').exists()).toBe(true)
    const slashX2Rest = Number(wrapper.find('.bell-slash').attributes('x2'))

    // Hover while muted retracts the slash by ~18%.
    btn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }))
    vi.advanceTimersByTime(400)
    await nextTick()
    const slashX2Hover = Number(wrapper.find('.bell-slash').attributes('x2'))
    expect(slashX2Hover).toBeLessThan(slashX2Rest)

    // Unmuting (bell-off -> bell) restarts ringing immediately while keeping the same SVG.
    iconName.value = 'bell'
    await nextTick()
    expect(wrapper.find('svg').element).toBe(svgBefore)
    expect(wrapper.find('.animated-icon').classes()).toContain('is-ringing')

    wrapper.unmount()
  })

  it('applies justUnpinned hysteresis on pin and updates slot/tilt across hover states', async () => {
    vi.useFakeTimers()
    const active = ref(true)
    const Host = defineComponent({
      components: { AnimatedIcon },
      setup: () => ({ active }),
      template: '<button type="button"><AnimatedIcon name="pin" :size="16" :active="active" /></button>',
    })
    const wrapper = mount(Host, { attachTo: document.body })
    const btn = wrapper.find('button').element as HTMLButtonElement

    expect(wrapper.find('.pin-slot').attributes('d')).toBe('M5.000 14.15H11.000')
    expect(wrapper.find('.pin-body').attributes('transform')).toContain('rotate(-45.000 8 8)')

    // Hover then unpin -> justUnpinned prevents snapping back to -45deg aim pose while still hovered.
    btn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }))
    active.value = false
    await nextTick()
    vi.advanceTimersByTime(600)
    await nextTick()
    expect(wrapper.find('.pin-body').attributes('transform')).toContain('rotate(0.000 8 8)')

    // Leave and re-enter -> now unpinned hover aims upright (-45deg).
    btn.dispatchEvent(new PointerEvent('pointerleave', { bubbles: false }))
    vi.advanceTimersByTime(100)
    btn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }))
    vi.advanceTimersByTime(700)
    await nextTick()
    expect(wrapper.find('.pin-body').attributes('transform')).toContain('rotate(-45.000 8 8)')

    wrapper.unmount()
  })

  it('renders folder 3-layer sandwich with clipPath and perspective flap', async () => {
    vi.useFakeTimers()
    const Host = defineComponent({
      components: { AnimatedIcon },
      template: '<button type="button"><AnimatedIcon name="folder" /></button>',
    })
    const wrapper = mount(Host, { attachTo: document.body })
    const btn = wrapper.find('button').element as HTMLButtonElement

    expect(wrapper.find('clipPath rect').attributes('height')).toBe('20.4')
    expect(wrapper.find('.folder-sheet').exists()).toBe(false)

    btn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }))
    vi.advanceTimersByTime(700)
    await nextTick()

    expect(wrapper.find('.folder-sheet').exists()).toBe(true)
    expect(wrapper.find('.folder-flap').exists()).toBe(true)
    expect(wrapper.find('.folder-flap').attributes('d')).toContain('A1.5 1.5')

    wrapper.unmount()
  })

  it('renders arrow-down chevron with landing bar expanding on hover and press', async () => {
    vi.useFakeTimers()
    const Host = defineComponent({
      components: { AnimatedIcon },
      template: '<button type="button"><AnimatedIcon name="arrow-down" :size="20" /></button>',
    })
    const wrapper = mount(Host, { attachTo: document.body })
    const btn = wrapper.find('button').element as HTMLButtonElement

    expect(wrapper.find('.arrow-down-glyph').attributes('d')).toBe('M5.2 7.6L10 12.4L14.8 7.6')
    expect(Number(wrapper.find('.arrow-down-landing').attributes('width'))).toBe(2)

    btn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }))
    vi.advanceTimersByTime(320)
    await nextTick()
    expect(Number(wrapper.find('.arrow-down-landing').attributes('width'))).toBeCloseTo(11, 1)

    btn.dispatchEvent(new PointerEvent('pointerdown', { button: 0, pointerType: 'mouse', bubbles: false }))
    vi.advanceTimersByTime(320)
    await nextTick()
    expect(Number(wrapper.find('.arrow-down-landing').attributes('width'))).toBeCloseTo(13, 1)

    wrapper.unmount()
  })

  it('rotates retry +360deg when clicking the host button edge', async () => {
    const Host = defineComponent({
      components: { AnimatedIcon },
      template: '<button type="button"><AnimatedIcon name="retry" /></button>',
    })
    const wrapper = mount(Host, { attachTo: document.body })
    const btn = wrapper.find('button').element as HTMLButtonElement

    btn.dispatchEvent(new MouseEvent('click', { bubbles: false }))
    await nextTick()
    expect(wrapper.find('.animated-icon').attributes('style')).toContain('--retry-turns: 360deg')

    btn.dispatchEvent(new MouseEvent('click', { bubbles: false }))
    await nextTick()
    expect(wrapper.find('.animated-icon').attributes('style')).toContain('--retry-turns: 720deg')

    wrapper.unmount()
  })

  it('supports minus icon and uses AnimatedIcon for minus/plus in ImageLightbox', () => {
    const minus = mount(AnimatedIcon, { props: { name: 'minus', size: 16 } })
    expect(minus.attributes('data-icon')).toBe('minus-16')
    expect(minus.find('.minus-glyph').exists()).toBe(true)
    minus.unmount()

    const lightbox = mount(ImageLightbox, {
      props: { url: 'https://example.invalid/pic.png', caption: 'pic' },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    expect(document.body.querySelector('.zoom-out .animated-icon[data-icon="minus-16"]')).not.toBeNull()
    expect(document.body.querySelector('.zoom-in .animated-icon[data-icon="plus-16"]')).not.toBeNull()
    lightbox.unmount()
  })

  it('skips rAF loops under prefers-reduced-motion and cleans up rAF and listeners on unmount', async () => {
    const rafSpy = vi.spyOn(globalThis, 'requestAnimationFrame').mockImplementation(() => 42)
    const cancelSpy = vi.spyOn(globalThis, 'cancelAnimationFrame').mockImplementation(() => {})
    const matchMediaSpy = vi.spyOn(window, 'matchMedia').mockImplementation(
      (query: string) =>
        ({
          matches: query === '(prefers-reduced-motion: reduce)',
          media: query,
          onchange: null,
          addListener: () => {},
          removeListener: () => {},
          addEventListener: () => {},
          removeEventListener: () => {},
          dispatchEvent: () => false,
        }) as MediaQueryList,
    )

    const Host = defineComponent({
      components: { AnimatedIcon },
      template: '<button type="button"><AnimatedIcon name="arrow-down" /></button>',
    })
    const reducedWrapper = mount(Host, { attachTo: document.body })
    const reducedBtn = reducedWrapper.find('button').element as HTMLButtonElement
    reducedBtn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }))
    await nextTick()
    expect(rafSpy).not.toHaveBeenCalled()
    expect(Number(reducedWrapper.find('.arrow-down-landing').attributes('width'))).toBe(11)
    reducedWrapper.unmount()

    // Now restore normal motion and verify rAF + listener cleanup on unmount.
    matchMediaSpy.mockRestore()
    const activeWrapper = mount(Host, { attachTo: document.body })
    const activeBtn = activeWrapper.find('button').element as HTMLButtonElement
    const removeSpy = vi.spyOn(activeBtn, 'removeEventListener')
    activeBtn.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }))
    expect(rafSpy).toHaveBeenCalledTimes(1)
    activeWrapper.unmount()
    expect(cancelSpy).toHaveBeenCalledWith(42)
    expect(removeSpy).toHaveBeenCalled()
  })
})
