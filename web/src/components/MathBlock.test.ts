import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import { preloadMathEngine } from '../markdown/math.ts'
import type { MathBlock as MathBlockModel } from '../model/blocks.ts'
import { useSettingsStore } from '../stores/settings.ts'
import { colors } from '../theme/generated/theme.ts'
import MathBlock from './MathBlock.vue'

const TRIAL_MAX_MS = 2000
const renderMathBlockSpy = vi.hoisted(() => vi.fn())

vi.mock('../markdown/math.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../markdown/math.ts')>()
  return {
    ...actual,
    renderMathBlock: (...args: Parameters<typeof actual.renderMathBlock>) => {
      renderMathBlockSpy(...args)
      return actual.renderMathBlock(...args)
    },
  }
})

const mounted: VueWrapper[] = []

function stubMatchMedia(dark = false): void {
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: dark && query.includes('prefers-color-scheme: dark'),
    addEventListener: () => {},
  }))
}

function makeBlock(overrides: Partial<MathBlockModel> = {}): MathBlockModel {
  return {
    kind: 'math',
    key: 'm1:0',
    messageId: 'm1',
    streaming: false,
    stale: false,
    text: 'E = mc^2',
    ...overrides,
  }
}

function mountMathBlock(block: MathBlockModel, locale: 'en' | 'zh-CN' = 'en') {
  const wrapper = mount(MathBlock, {
    props: { block },
    attachTo: document.body,
    global: {
      plugins: [createPinia(), createAppI18n([locale])],
    },
  })
  mounted.push(wrapper)
  return wrapper
}

beforeAll(async () => {
  await preloadMathEngine()
})

beforeEach(() => {
  localStorage.clear()
  setActivePinia(createPinia())
  stubMatchMedia(false)
  renderMathBlockSpy.mockClear()
})

afterEach(() => {
  mounted.splice(0).forEach((wrapper) => wrapper.unmount())
  vi.useRealTimers()
  vi.unstubAllGlobals()
  document.body.innerHTML = ''
})

describe('MathBlock', () => {
  it('renders a borderless centered SVG formula by default with hover Source/Copy toolbar', () => {
    const wrapper = mountMathBlock(makeBlock())

    const formula = wrapper.get('.math-block.formula')
    expect(wrapper.find('.source-card').exists()).toBe(false)
    const img = formula.get('.formula-scroll img.math-block-svg')
    expect(img.attributes('src')?.startsWith('data:image/svg+xml;charset=utf-8,')).toBe(true)
    expect(Number(img.attributes('width'))).toBeGreaterThan(0)
    expect(Number(img.attributes('height'))).toBeGreaterThan(0)
    expect(img.attributes('alt')).toBe('E = mc^2')

    const toolbar = formula.get('.floating-actions')
    expect(formula.find('.formula-scroll .floating-actions').exists()).toBe(false)
    expect(toolbar.get('button.view-toggle').text()).toBe('Source')
    expect(toolbar.get('button.copy-button').text()).toBe('Copy')
  })

  it('toggles between borderless formula and bordered LaTeX source card and localizes labels', async () => {
    const wrapper = mountMathBlock(makeBlock(), 'zh-CN')

    expect(wrapper.get('.floating-actions button.view-toggle').text()).toBe('源码')
    expect(wrapper.get('.floating-actions button.copy-button').text()).toBe('复制')

    await wrapper.get('.floating-actions button.view-toggle').trigger('click')

    expect(wrapper.find('.source-card').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(false)
    expect(wrapper.get('.source-card .language').text()).toBe('LaTeX')
    expect(wrapper.get('.source-card pre.source').text()).toBe('E = mc^2')
    expect(wrapper.get('.source-card button.view-toggle').text()).toBe('公式')
    expect(wrapper.get('.source-card button.copy-button').text()).toBe('复制')

    await wrapper.get('.source-card button.view-toggle').trigger('click')
    expect(wrapper.find('.math-block.formula').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(true)
  })

  it('copies raw LaTeX source and shows Copied feedback in both formula and source states', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    const originalClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    try {
      const wrapper = mountMathBlock(makeBlock({ text: '\\int_0^1 x^2 \\, dx' }))
      await wrapper.get('.floating-actions button.copy-button').trigger('click')
      await nextTick()
      expect(writeText).toHaveBeenCalledWith('\\int_0^1 x^2 \\, dx')
      expect(wrapper.get('.floating-actions button.copy-button').text()).toBe('Copied')

      await wrapper.get('.floating-actions button.view-toggle').trigger('click')
      await wrapper.get('.source-card button.copy-button').trigger('click')
      await nextTick()
      expect(writeText).toHaveBeenCalledTimes(2)
      expect(wrapper.get('.source-card button.copy-button').text()).toBe('Copied')
    } finally {
      if (originalClipboard) {
        Object.defineProperty(navigator, 'clipboard', originalClipboard)
      } else {
        Reflect.deleteProperty(navigator, 'clipboard')
      }
    }
  })

  it('shows LaTeX source while streaming and automatically switches to formula when streaming finishes', async () => {
    const wrapper = mountMathBlock(makeBlock({ streaming: true, text: 'a = 1' }))

    expect(wrapper.find('.source-card').exists()).toBe(true)
    expect(wrapper.find('.source-card button.view-toggle').exists()).toBe(false)
    expect(wrapper.find('.error-banner').exists()).toBe(false)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(false)

    await wrapper.setProps({ block: makeBlock({ streaming: false, text: 'a = 1' }) })
    await nextTick()

    expect(wrapper.find('.math-block.formula').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(true)
  })

  it('falls back to source card with an error banner on invalid LaTeX', () => {
    const wrapper = mountMathBlock(makeBlock({ text: '\\frac{1}{' }))

    expect(wrapper.find('.source-card').exists()).toBe(true)
    expect(wrapper.find('.source-card button.view-toggle').exists()).toBe(false)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(false)
    expect(wrapper.get('.source-card pre.source').text()).toBe('\\frac{1}{')
    expect(wrapper.get('.error-banner').text()).toBe('Failed to render formula')
  })

  it('re-renders SVG with updated colors when theme switches', async () => {
    const wrapper = mountMathBlock(makeBlock())
    const lightSrc = wrapper.get('img.math-block-svg').attributes('src') ?? ''
    expect(decodeURIComponent(lightSrc)).toContain(colors.light.text)

    const settings = useSettingsStore()
    settings.update((draft) => {
      draft.theme = 'dark'
    })
    await nextTick()

    const darkSrc = wrapper.get('img.math-block-svg').attributes('src') ?? ''
    expect(darkSrc).not.toBe(lightSrc)
    expect(decodeURIComponent(darkSrc)).toContain(colors.dark.text)
  })

  it('progressively renders formula while streaming and toggles source/formula', async () => {
    vi.useFakeTimers()
    const wrapper = mountMathBlock(makeBlock({ streaming: true, text: 'a = 1' }))

    expect(wrapper.find('.source-card').exists()).toBe(true)
    expect(wrapper.find('.source-card button.view-toggle').exists()).toBe(false)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(false)
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()

    expect(renderMathBlockSpy).toHaveBeenCalledWith('a = 1', false, { cache: false })
    expect(wrapper.find('.math-block.formula').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(true)

    await wrapper.get('.floating-actions button.view-toggle').trigger('click')
    expect(wrapper.find('.source-card').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(false)
    expect(wrapper.get('.source-card button.view-toggle').text()).toBe('Formula')

    await wrapper.get('.source-card button.view-toggle').trigger('click')
    expect(wrapper.find('.math-block.formula').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(true)
  })

  it('keeps last valid formula on mid-stream error, updates on fix, and errors at end', async () => {
    vi.useFakeTimers()
    const wrapper = mountMathBlock(makeBlock({ streaming: true, text: 'a = 1' }))
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    const firstSrc = wrapper.get('img.math-block-svg').attributes('src') ?? ''
    expect(firstSrc.length).toBeGreaterThan(0)

    await wrapper.setProps({ block: makeBlock({ streaming: true, text: 'a = 1 + b^2^3' }) })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(wrapper.get('img.math-block-svg').attributes('src')).toBe(firstSrc)
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    await wrapper.setProps({ block: makeBlock({ streaming: true, text: 'a = 1 + b' }) })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    const updatedSrc = wrapper.get('img.math-block-svg').attributes('src') ?? ''
    expect(updatedSrc).not.toBe(firstSrc)
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    await wrapper.setProps({ block: makeBlock({ streaming: false, text: '\\frac{1}{' }) })
    await nextTick()
    expect(wrapper.find('img.math-block-svg').exists()).toBe(false)
    expect(wrapper.find('.source-card').exists()).toBe(true)
    expect(wrapper.find('.source-card button.view-toggle').exists()).toBe(false)
    expect(wrapper.get('.error-banner').text()).toBe('Failed to render formula')
  })

  it('resets streaming state cleanly when block.key changes', async () => {
    vi.useFakeTimers()
    const wrapper = mountMathBlock(makeBlock({ key: 'm1:0', streaming: true, text: 'a = 1' }))
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(wrapper.find('img.math-block-svg').exists()).toBe(true)
    await wrapper.get('.floating-actions button.view-toggle').trigger('click')
    expect(wrapper.find('.source-card').exists()).toBe(true)

    await wrapper.setProps({ block: makeBlock({ key: 'm2:0', streaming: true, text: 'b = 2' }) })
    await nextTick()
    expect(wrapper.find('.source-card').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(false)
    expect(wrapper.find('.source-card button.view-toggle').exists()).toBe(false)

    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(wrapper.find('.math-block.formula').exists()).toBe(true)
    expect(wrapper.get('img.math-block-svg').attributes('alt')).toBe('b = 2')
  })

  it('skips trial render on unbalanced braces and throttles instead of debouncing', async () => {
    vi.useFakeTimers()
    const wrapper = mountMathBlock(makeBlock({ streaming: true, text: '\\frac{1}{' }))
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(renderMathBlockSpy).not.toHaveBeenCalled()

    await wrapper.setProps({ block: makeBlock({ streaming: true, text: 'x = 1' }) })
    vi.advanceTimersByTime(100)
    await wrapper.setProps({ block: makeBlock({ streaming: true, text: 'x = 2' }) })
    vi.advanceTimersByTime(100)
    await nextTick()
    expect(renderMathBlockSpy).toHaveBeenCalledTimes(1)
    expect(renderMathBlockSpy).toHaveBeenCalledWith('x = 2', false, { cache: false })
  })
})
