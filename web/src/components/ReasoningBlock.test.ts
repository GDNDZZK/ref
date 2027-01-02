import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick, ref, shallowReactive } from 'vue'
import { chatScrollKey } from '../composables/chatScroll.ts'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { ReasoningBlock as ReasoningBlockModel } from '../model/blocks.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { useSettingsStore } from '../stores/settings.ts'
import ReasoningBlock from './ReasoningBlock.vue'

const renderMarkdownSpy = vi.hoisted(() => vi.fn())

vi.mock('../markdown/markdown.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../markdown/markdown.ts')>()
  return {
    ...actual,
    renderMarkdown: (...args: Parameters<typeof actual.renderMarkdown>) => {
      renderMarkdownSpy(...args)
      return actual.renderMarkdown(...args)
    },
  }
})

beforeEach(() => {
  renderMarkdownSpy.mockClear()
})

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

function makeBlock(streaming: boolean, text = 'thinking step'): ReasoningBlockModel {
  return {
    kind: 'reasoning',
    key: 'r1',
    messageId: 'm1',
    stale: false,
    streaming,
    text,
  }
}

function mockBodyTransition(duration = '0.2s'): void {
  const original = window.getComputedStyle
  vi.spyOn(window, 'getComputedStyle').mockImplementation((el, pseudo) => {
    if (el instanceof HTMLElement && el.classList.contains('body')) {
      return { transitionDuration: duration } as CSSStyleDeclaration
    }
    return original.call(window, el, pseudo)
  })
}

function mountReasoningBlock(
  options: { streaming?: boolean; thinkingExpanded?: boolean; text?: string } = {},
) {
  const pinia = createPinia()
  setActivePinia(pinia)
  const settings = useSettingsStore(pinia)
  const session = shallowReactive({
    thinkingExpanded: options.thinkingExpanded ?? false,
  })
  const holdHeader = vi.fn()
  const releaseHeader = vi.fn()
  const wrapper = mount(ReasoningBlock, {
    props: { block: makeBlock(options.streaming ?? false, options.text) },
    global: {
      plugins: [pinia, createAppI18n(['en'])],
      provide: {
        [chatSessionKey as symbol]: session as unknown as ChatSession,
        [chatScrollKey as symbol]: {
          scroller: ref(null),
          hoveredMessageId: ref(''),
          holdHeader,
          releaseHeader,
        },
      },
    },
  })
  return { wrapper, session, settings, holdHeader, releaseHeader }
}

describe('ReasoningBlock', () => {
  it('stays expanded while streaming and auto-collapses when streaming ends', async () => {
    const { wrapper } = mountReasoningBlock({ streaming: true })
    expect(wrapper.get('.body').classes()).toContain('open')

    await wrapper.setProps({ block: makeBlock(false) })
    expect(wrapper.get('.body').classes()).not.toContain('open')
    wrapper.unmount()
  })

  it('toggles open state when clicking the header', async () => {
    const { wrapper } = mountReasoningBlock({ streaming: false })
    expect(wrapper.get('.body').classes()).not.toContain('open')

    await wrapper.get('button.header').trigger('click')
    expect(wrapper.get('.body').classes()).toContain('open')
    wrapper.unmount()
  })

  it('follows session.thinkingExpanded when not manually flipped', async () => {
    const { wrapper, session } = mountReasoningBlock({ streaming: false, thinkingExpanded: true })
    expect(wrapper.get('.body').classes()).toContain('open')

    session.thinkingExpanded = false
    await nextTick()
    expect(wrapper.get('.body').classes()).not.toContain('open')
    wrapper.unmount()
  })

  it('skips markdown parsing while collapsed across mount, theme changes, and deltas, then renders on expand', async () => {
    const { wrapper, settings } = mountReasoningBlock({
      streaming: false,
      text: 'initial **thought**',
    })
    expect(renderMarkdownSpy).not.toHaveBeenCalled()
    expect(wrapper.find('.thoughts').exists()).toBe(false)

    settings.update((draft) => {
      draft.theme = 'dark'
    })
    await nextTick()
    expect(renderMarkdownSpy).not.toHaveBeenCalled()

    await wrapper.setProps({ block: makeBlock(false, 'initial **thought**\n\nsecond paragraph') })
    expect(renderMarkdownSpy).not.toHaveBeenCalled()
    expect(wrapper.find('.thoughts').exists()).toBe(false)

    await wrapper.get('button.header').trigger('click')
    expect(renderMarkdownSpy).toHaveBeenCalledTimes(1)
    expect(renderMarkdownSpy).toHaveBeenCalledWith('initial **thought**\n\nsecond paragraph', true)
    expect(wrapper.find('.thoughts').exists()).toBe(true)
    expect(wrapper.get('.thoughts').html()).toContain('<strong>thought</strong>')
    expect(wrapper.get('.thoughts').text()).toContain('second paragraph')

    await wrapper.get('button.header').trigger('click')
    expect(wrapper.find('.thoughts').exists()).toBe(false)
    await wrapper.setProps({ block: makeBlock(false, 'third paragraph while collapsed') })
    expect(renderMarkdownSpy).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('keeps static segments while folding until onFolded and ignores new deltas during the fold', async () => {
    mockBodyTransition('0.2s')

    const { wrapper } = mountReasoningBlock({ thinkingExpanded: true, text: 'first thought' })
    expect(wrapper.find('.thoughts').exists()).toBe(true)
    expect(wrapper.get('.thoughts').text()).toContain('first thought')
    const callsWhileOpen = renderMarkdownSpy.mock.calls.length

    await wrapper.get('button.header').trigger('click')
    expect(wrapper.get('.body').classes()).not.toContain('open')
    expect(wrapper.find('.thoughts').exists()).toBe(true)
    expect(wrapper.get('.thoughts').text()).toContain('first thought')
    expect(renderMarkdownSpy).toHaveBeenCalledTimes(callsWhileOpen)

    await wrapper.setProps({ block: makeBlock(false, 'updated while folding') })
    expect(wrapper.get('.thoughts').text()).toContain('first thought')
    expect(renderMarkdownSpy).toHaveBeenCalledTimes(callsWhileOpen)

    const bodyEl = wrapper.get('.body').element
    bodyEl.dispatchEvent(Object.assign(new Event('transitionend'), { propertyName: 'grid-template-rows' }))
    await nextTick()
    expect(wrapper.find('.thoughts').exists()).toBe(false)
    wrapper.unmount()
  })

  it('preserves new content on rapid reverse and pairs holdHeader with releaseHeader', async () => {
    mockBodyTransition('0.2s')
    let observerCb: IntersectionObserverCallback | undefined
    class StuckObserver {
      constructor(cb: IntersectionObserverCallback) {
        observerCb = cb
      }
      observe() {}
      disconnect() {}
    }
    vi.stubGlobal('IntersectionObserver', StuckObserver)

    const { wrapper, holdHeader, releaseHeader } = mountReasoningBlock({
      thinkingExpanded: true,
      text: 'alpha',
    })
    observerCb?.(
      [
        {
          isIntersecting: false,
          boundingClientRect: { top: -10 } as DOMRectReadOnly,
          rootBounds: { top: 0 } as DOMRectReadOnly,
        } as IntersectionObserverEntry,
      ],
      {} as IntersectionObserver,
    )
    await nextTick()

    await wrapper.get('button.header').trigger('click')
    expect(holdHeader).toHaveBeenCalledTimes(1)
    expect(releaseHeader).toHaveBeenCalledTimes(0)
    expect(wrapper.find('.thoughts').exists()).toBe(true)

    await wrapper.setProps({ block: makeBlock(false, 'beta') })
    await wrapper.get('button.header').trigger('click')
    expect(releaseHeader).toHaveBeenCalledTimes(1)
    expect(wrapper.get('.thoughts').text()).toContain('beta')

    const bodyEl = wrapper.get('.body').element
    bodyEl.dispatchEvent(
      Object.assign(new Event('transitioncancel'), { propertyName: 'grid-template-rows' }),
    )
    await nextTick()
    expect(wrapper.find('.thoughts').exists()).toBe(true)
    expect(wrapper.get('.thoughts').text()).toContain('beta')
    expect(releaseHeader).toHaveBeenCalledTimes(1)

    await wrapper.get('button.header').trigger('click')
    expect(holdHeader).toHaveBeenCalledTimes(2)
    wrapper.unmount()
    expect(releaseHeader).toHaveBeenCalledTimes(2)
  })

  it('releases collapsed thoughts immediately under prefers-reduced-motion', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('prefers-reduced-motion'),
      addEventListener: () => {},
      removeEventListener: () => {},
    }))
    mockBodyTransition('0.2s')

    const { wrapper } = mountReasoningBlock({ thinkingExpanded: true, text: 'reduced' })
    expect(wrapper.find('.thoughts').exists()).toBe(true)
    await wrapper.get('button.header').trigger('click')
    expect(wrapper.find('.thoughts').exists()).toBe(false)
    wrapper.unmount()
  })
})
