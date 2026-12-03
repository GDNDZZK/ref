import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import { mermaidCache } from '../mermaid/render.ts'
import type { CodeBlock } from '../model/blocks.ts'
import { useSettingsStore } from '../stores/settings.ts'
import MermaidBlock from './MermaidBlock.vue'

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

beforeEach(() => {
  localStorage.clear()
  mermaidCache.clear()
  setActivePinia(createPinia())
  stubMatchMedia(false)
})

afterEach(() => {
  mounted.splice(0).forEach((wrapper) => wrapper.unmount())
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
    expect(wrapper.find('button.view-toggle').text()).toBe('Diagram')

    await wrapper.setProps({ block: makeBlock({ streaming: false }) })
    await nextTick()

    expect(wrapper.find('img.diagram').exists()).toBe(true)
    expect(wrapper.find('pre.source').exists()).toBe(false)
  })

  it('toggles between rendered diagram and source code on click', async () => {
    const wrapper = mountMermaidBlock(makeBlock())

    expect(wrapper.find('img.diagram').exists()).toBe(true)

    await wrapper.get('button.view-toggle').trigger('click')
    expect(wrapper.find('pre.source').exists()).toBe(true)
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

  it('falls back to source with an error notice on invalid Mermaid syntax', () => {
    const wrapper = mountMermaidBlock(makeBlock({ text: 'invalid mermaid syntax %%%%' }))

    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.find('pre.source').exists()).toBe(true)
    expect(wrapper.find('pre.source').text()).toBe('invalid mermaid syntax %%%%')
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
})
