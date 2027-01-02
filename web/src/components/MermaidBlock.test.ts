import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import type { ExportImage, ImageAction } from '../composables/imageExport.ts'
import { createAppI18n } from '../i18n/index.ts'
import { mermaidCache } from '../mermaid/render.ts'
import type { CodeBlock } from '../model/blocks.ts'
import { useSettingsStore } from '../stores/settings.ts'
import { colors } from '../theme/generated/theme.ts'
import MermaidBlock from './MermaidBlock.vue'

const TRIAL_MAX_MS = 2000
const renderMermaidSvgSpy = vi.hoisted(() => vi.fn())
const exportImageSpy = vi.hoisted(() => vi.fn())

vi.mock('../composables/imageExport.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../composables/imageExport.ts')>()
  return {
    ...actual,
    exportImage: (image: ExportImage, action: ImageAction, signal: AbortSignal) =>
      exportImageSpy(image, action, signal),
  }
})

vi.mock('../mermaid/render.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../mermaid/render.ts')>()
  return {
    ...actual,
    renderMermaidSvg: (...args: Parameters<typeof actual.renderMermaidSvg>) => {
      renderMermaidSvgSpy(...args)
      return actual.renderMermaidSvg(...args)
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

function makeBlock(overrides: Partial<CodeBlock> = {}): CodeBlock {
  return {
    kind: 'code',
    key: 'm1:0',
    messageId: 'm1',
    streaming: false,
    stale: false,
    language: 'mermaid',
    text: 'flowchart TD\n  A[Start] --> B[End]',
    ...overrides,
  }
}

function mountMermaidBlock(block: CodeBlock) {
  const wrapper = mount(MermaidBlock, {
    props: { block },
    attachTo: document.body,
    global: {
      plugins: [createPinia(), createAppI18n(['en'])],
    },
  })
  mounted.push(wrapper)
  return wrapper
}

async function expectSourceAndCopy(wrapper: VueWrapper, text: string): Promise<void> {
  expect(wrapper.get('pre.source').element.textContent).toBe(text)
  const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined)
  vi.stubGlobal('navigator', { clipboard: { writeText } })
  await wrapper.get('.actions button:not(.view-toggle)').trigger('click')
  expect(writeText).toHaveBeenCalledWith(text)
}

beforeEach(() => {
  localStorage.clear()
  mermaidCache.clear()
  renderMermaidSvgSpy.mockClear()
  exportImageSpy.mockReset()
  exportImageSpy.mockResolvedValue(undefined)
  setActivePinia(createPinia())
  stubMatchMedia(false)
})

afterEach(() => {
  mounted.splice(0).forEach((wrapper) => wrapper.unmount())
  vi.useRealTimers()
  vi.unstubAllGlobals()
  document.body.innerHTML = ''
})

describe('MermaidBlock', () => {
  it('renders a data:image/svg+xml diagram image when not streaming', () => {
    const wrapper = mountMermaidBlock(makeBlock())

    const img = wrapper.find('img.diagram')
    expect(img.exists()).toBe(true)
    expect(img.attributes('src')?.startsWith('data:image/svg+xml;charset=utf-8,')).toBe(true)
    expect(Number(img.attributes('width'))).toBeGreaterThan(0)
    expect(Number(img.attributes('height'))).toBeGreaterThan(0)
    expect(wrapper.find('pre.source').exists()).toBe(false)
    expect(wrapper.find('button.view-toggle').text()).toBe('Source')
  })

  it('shows source while streaming and automatically renders diagram once streaming finishes', async () => {
    const wrapper = mountMermaidBlock(makeBlock({ streaming: true }))

    expect(wrapper.find('pre.source').exists()).toBe(true)
    expect(wrapper.find('pre.source').text()).toContain('A[Start] --> B[End]')
    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.find('button.view-toggle').exists()).toBe(false)

    await wrapper.setProps({ block: makeBlock({ streaming: false }) })
    await nextTick()

    expect(wrapper.find('img.diagram').exists()).toBe(true)
    expect(wrapper.find('pre.source').exists()).toBe(false)
  })

  it('toggles between rendered diagram and source code on click', async (): Promise<void> => {
    const text = `flowchart TD\n  A[Start] --> B[${'x'.repeat(96)}]\n\n\tB --> C[End]`
    const wrapper = mountMermaidBlock(makeBlock({ text }))

    expect(wrapper.find('img.diagram').exists()).toBe(true)

    await wrapper.get('button.view-toggle').trigger('click')
    await expectSourceAndCopy(wrapper, text)
    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.get('button.view-toggle').text()).toBe('Diagram')

    await wrapper.get('button.view-toggle').trigger('click')
    expect(wrapper.find('img.diagram').exists()).toBe(true)
    expect(wrapper.find('pre.source').exists()).toBe(false)
    expect(wrapper.get('button.view-toggle').text()).toBe('Source')
  })

  it('opens ImageLightbox with image-like button and hover affordance on click', async () => {
    const wrapper = mountMermaidBlock(makeBlock())
    const btn = wrapper.find('button.diagram-button')
    expect(btn.exists()).toBe(true)
    expect(btn.find('.hover').exists()).toBe(true)
    const src = wrapper.get('img.diagram').attributes('src')

    await btn.trigger('click')
    await nextTick()

    const lightboxImg = document.body.querySelector('.scrim img.picture') as HTMLImageElement | null
    expect(lightboxImg).not.toBeNull()
    expect(lightboxImg?.getAttribute('src')).toBe(src)

    const stage = document.body.querySelector('.scrim .stage') as HTMLElement
    stage.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 41,
        pointerType: 'touch',
        clientX: 50,
        clientY: 50,
        bubbles: true,
      }),
    )
    stage.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 42,
        pointerType: 'touch',
        clientX: 150,
        clientY: 50,
        bubbles: true,
      }),
    )
    stage.dispatchEvent(
      new PointerEvent('pointermove', {
        pointerId: 42,
        pointerType: 'touch',
        clientX: 250,
        clientY: 50,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(document.body.querySelector('.scrim .zoom-reset')?.textContent?.trim()).toBe('200%')
    ;(document.body.querySelector('.scrim button.close') as HTMLButtonElement).click()
    await nextTick()
    expect(document.body.querySelector('.scrim')).toBeNull()
  })

  it('falls back to source with an error notice on invalid Mermaid syntax', async (): Promise<void> => {
    const text = `invalid mermaid syntax %%%%\n\n  \t${'x'.repeat(96)}`
    const wrapper = mountMermaidBlock(makeBlock({ text }))

    expect(wrapper.find('img.diagram').exists()).toBe(false)
    await expectSourceAndCopy(wrapper, text)
    expect(wrapper.find('.error-banner').exists()).toBe(true)
    expect(wrapper.find('.error-banner').text()).toContain('Failed to render diagram')
  })

  it('re-renders diagram with updated colors when theme switches', async () => {
    const wrapper = mountMermaidBlock(makeBlock())
    const lightSrc = wrapper.get('img.diagram').attributes('src') ?? ''

    const settings = useSettingsStore()
    settings.update((draft) => {
      draft.theme = 'dark'
    })
    await nextTick()

    const darkSrc = wrapper.get('img.diagram').attributes('src') ?? ''
    expect(darkSrc).not.toBe(lightSrc)
    expect(decodeURIComponent(darkSrc)).toContain('#16171a')
  })

  it('progressively renders diagram while streaming and toggles source/diagram', async () => {
    vi.useFakeTimers()
    const wrapper = mountMermaidBlock(
      makeBlock({ streaming: true, text: 'flowchart TD\n  A[Start] --> B[End]\n  B --> ' }),
    )

    expect(wrapper.find('pre.source').exists()).toBe(true)
    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.find('button.view-toggle').exists()).toBe(false)
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()

    expect(renderMermaidSvgSpy).toHaveBeenCalledWith(
      'flowchart TD\n  A[Start] --> B[End]',
      expect.any(Object),
      { cache: false },
    )
    expect(wrapper.find('img.diagram').exists()).toBe(true)
    expect(wrapper.find('pre.source').exists()).toBe(false)
    expect(wrapper.get('button.view-toggle').text()).toBe('Source')

    await wrapper.get('button.view-toggle').trigger('click')
    expect(wrapper.find('pre.source').exists()).toBe(true)
    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.get('button.view-toggle').text()).toBe('Diagram')

    await wrapper.get('button.view-toggle').trigger('click')
    expect(wrapper.find('img.diagram').exists()).toBe(true)
    expect(wrapper.find('pre.source').exists()).toBe(false)
    expect(wrapper.get('button.view-toggle').text()).toBe('Source')
  })

  it('keeps last valid diagram on mid-stream error, updates on fix, and errors at end', async () => {
    vi.useFakeTimers()
    const wrapper = mountMermaidBlock(
      makeBlock({ streaming: true, text: 'flowchart TD\n  A[Start] --> B[End]\n  B --> ' }),
    )
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    const firstSrc = wrapper.get('img.diagram').attributes('src') ?? ''
    expect(firstSrc.length).toBeGreaterThan(0)

    await wrapper.setProps({
      block: makeBlock({ streaming: true, text: 'flowchart TD\n  A[Start] --> B[End]\n  B -->\n  C' }),
    })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(wrapper.get('img.diagram').attributes('src')).toBe(firstSrc)
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    await wrapper.setProps({
      block: makeBlock({
        streaming: true,
        text: 'flowchart TD\n  A[Start] --> B[End]\n  B --> C[Done]\n  C',
      }),
    })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    const updatedSrc = wrapper.get('img.diagram').attributes('src') ?? ''
    expect(updatedSrc).not.toBe(firstSrc)
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    await wrapper.setProps({
      block: makeBlock({ streaming: false, text: 'flowchart TD\n  A[Start] --> B[End]\n  B -->' }),
    })
    await nextTick()
    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.find('pre.source').exists()).toBe(true)
    expect(wrapper.find('button.view-toggle').exists()).toBe(false)
    expect(wrapper.find('.error-banner').exists()).toBe(true)
  })

  it('resets streaming state cleanly when block.key changes', async () => {
    vi.useFakeTimers()
    const wrapper = mountMermaidBlock(
      makeBlock({ key: 'm1:0', streaming: true, text: 'flowchart TD\n  A[Start] --> B[End]\n  B --> ' }),
    )
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(wrapper.find('img.diagram').exists()).toBe(true)
    await wrapper.get('button.view-toggle').trigger('click')
    expect(wrapper.find('pre.source').exists()).toBe(true)

    await wrapper.setProps({
      block: makeBlock({ key: 'm2:0', streaming: true, text: 'flowchart TD\n  X[One] --> Y[Two]\n  Y --> ' }),
    })
    await nextTick()
    expect(wrapper.find('pre.source').exists()).toBe(true)
    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.find('button.view-toggle').exists()).toBe(false)

    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(wrapper.find('img.diagram').exists()).toBe(true)
    expect(decodeURIComponent(wrapper.get('img.diagram').attributes('src') ?? '')).toContain('One')
  })

  it('skips trial render without complete statement prefix and throttles instead of debouncing', async () => {
    vi.useFakeTimers()
    const wrapper = mountMermaidBlock(makeBlock({ streaming: true, text: 'flowchart TD' }))
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(renderMermaidSvgSpy).not.toHaveBeenCalled()

    await wrapper.setProps({
      block: makeBlock({ streaming: true, text: 'flowchart TD\n  A[Start] --> B[End]' }),
    })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(renderMermaidSvgSpy).not.toHaveBeenCalled()

    await wrapper.setProps({
      block: makeBlock({ streaming: true, text: 'flowchart TD\n  A[Start] --> B[End]\n  C' }),
    })
    vi.advanceTimersByTime(150)
    await wrapper.setProps({
      block: makeBlock({
        streaming: true,
        text: 'flowchart TD\n  A[Start] --> B[End]\n  B --> D[Next]\n  D',
      }),
    })
    vi.advanceTimersByTime(150)
    await nextTick()
    expect(renderMermaidSvgSpy).toHaveBeenCalledTimes(1)
    expect(renderMermaidSvgSpy).toHaveBeenCalledWith(
      'flowchart TD\n  A[Start] --> B[End]\n  B --> D[Next]',
      expect.any(Object),
      { cache: false },
    )
  })

  it('exports Mermaid diagrams from card and lightbox using the rendered frame background', async () => {
    vi.useFakeTimers()
    const wrapper = mountMermaidBlock(
      makeBlock({ streaming: true, text: 'flowchart TD\n  A[Start] --> B[End]\n  B --> ' }),
    )
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()

    const img = wrapper.get('img.diagram')
    await img.trigger('load')

    // Switching theme before the next trial succeeds must keep the light background of the displayed frame.
    const settings = useSettingsStore()
    settings.update((draft) => {
      draft.theme = 'dark'
    })
    await nextTick()

    const btn = wrapper.get('button.diagram-button').element
    const onPadding = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
    btn.dispatchEvent(onPadding)
    await nextTick()
    expect(onPadding.defaultPrevented).toBe(false)
    expect(document.body.querySelector('.menu')).toBeNull()

    const ctx = new MouseEvent('contextmenu', { clientX: 50, clientY: 60, bubbles: true, cancelable: true })
    img.element.dispatchEvent(ctx)
    await nextTick()
    expect(ctx.defaultPrevented).toBe(true)
    const items = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(items).toHaveLength(3)
    items[2]!.click()
    await nextTick()
    expect(exportImageSpy).toHaveBeenCalledWith(
      expect.objectContaining({ kind: 'mermaid', background: colors.light.background }),
      'svg',
      expect.any(AbortSignal),
    )

    // Opening lightbox passes the same diagram export descriptor.
    exportImageSpy.mockClear()
    await wrapper.get('button.diagram-button').trigger('click')
    await nextTick()
    const lbPic = document.body.querySelector('.scrim img.picture') as HTMLImageElement
    lbPic.dispatchEvent(new Event('load'))
    lbPic.dispatchEvent(
      new MouseEvent('contextmenu', { clientX: 90, clientY: 100, bubbles: true, cancelable: true }),
    )
    await nextTick()
    const lbItems = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(lbItems).toHaveLength(3)
    lbItems[1]!.click()
    await nextTick()
    expect(exportImageSpy).toHaveBeenCalledWith(
      expect.objectContaining({ kind: 'mermaid', background: colors.light.background }),
      'png',
      expect.any(AbortSignal),
    )
  })
})
