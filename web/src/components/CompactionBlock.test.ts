import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import { preloadMathEngine } from '../markdown/math.ts'
import type { CompactionBlock as CompactionBlockModel } from '../model/blocks.ts'
import CompactionBlock from './CompactionBlock.vue'

function makeBlock(overrides: Partial<CompactionBlockModel> = {}): CompactionBlockModel {
  return {
    kind: 'compaction',
    key: 'c1:compaction',
    messageId: 'c1',
    streaming: false,
    stale: false,
    text: 'Earlier conversation summary.',
    time: 1000,
    last: true,
    ...overrides,
    get displayText(): string {
      return overrides.displayText ?? this.text
    },
  }
}

describe('CompactionBlock', () => {
  beforeAll(async () => {
    await preloadMathEngine()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('renders prepared text and copies raw text', async (): Promise<void> => {
    const header = '[Context compacted. Summary of the conversation so far:]'
    const footer = '[Continue from here.]'
    const raw = `${header}\n\nEarlier **summary**.\n\n${footer}`
    const wrapper = mount(CompactionBlock, {
      props: { block: makeBlock({ text: raw, displayText: 'Prepared **summary**.' }) },
      global: { plugins: [createPinia(), createAppI18n(['en'])] },
    })
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined)
    vi.stubGlobal('navigator', { clipboard: { writeText } })
    const pill = wrapper.get('.pill')
    expect(wrapper.find('.rich-content').exists()).toBe(false)
    await pill.trigger('click')
    expect(wrapper.get('.rich-content').text()).toBe('Prepared summary.')
    expect(wrapper.get('.rich-content strong').text()).toBe('summary')
    await wrapper.get('.area > button.copy').trigger('click')
    expect(writeText).toHaveBeenCalledTimes(1)
    expect(writeText).toHaveBeenCalledWith(raw)

    // A nested envelope in the prepared value must not be peeled again by the view.
    await pill.trigger('click')
    expect(pill.attributes('aria-expanded')).toBe('false')
    await wrapper.setProps({ block: makeBlock({ text: 'other raw text', displayText: raw }) })
    await pill.trigger('click')
    expect(wrapper.findAll('.rich-content')).toHaveLength(1)
    expect(wrapper.get('.rich-content').text()).toContain(header)
    expect(wrapper.get('.rich-content').text()).toContain(footer)
    wrapper.unmount()
  })

  it('embeds goal card above summary and shows pill icon without external toggle pill', async (): Promise<void> => {
    const url = `${location.origin}/api/image/v1/${'a'.repeat(64)}/${'b'.repeat(64)}`
    const imageUrl = vi.fn().mockResolvedValue(url)
    const session = {
      imageUrl,
      imageGeneration: 0,
      imageRevision: () => 0,
      storedImagesEnabled: true,
      storedImageBound: (imageId: string, _residentOnly?: boolean): boolean => imageId === 'c1:g:0',
      storedUrl: () => url,
      storedError: vi.fn(),
    }
    let intersect!: (visible: boolean) => void
    class Observer {
      private readonly callback: (entries: { target: Element; isIntersecting: boolean }[]) => void
      constructor(callback: Observer['callback']) {
        this.callback = callback
      }
      observe(target: Element): void {
        intersect = (isIntersecting) => this.callback([{ target, isIntersecting }])
      }
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal('IntersectionObserver', Observer)
    const wrapper = mount(CompactionBlock, {
      attachTo: document.body,
      props: {
        block: makeBlock({
          goalContext: {
            text: [
              '<session_goal>',
              '<text>',
              'Ship **clean** layout',
              '</text>',
              '<file path="/repo/plan.md">',
              '- Step',
              '</file>',
              '</session_goal>',
            ].join('\n'),
            images: [{ id: 'c1:g:0', name: null, mime: 'image/png', size: 64 }],
          },
        }),
      },
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
      },
    })

    // Collapsed pill shows lightweight todo icon and hides external goal toggle.
    expect(wrapper.find('button.goal-toggle').exists()).toBe(false)
    const pillIcon = wrapper.get('.goal-indicator')
    expect(pillIcon.attributes('title')).toBe('Goal injected · 1 image')
    expect(pillIcon.find('[data-icon="todo-16"]').exists()).toBe(true)
    expect(wrapper.find('.goal-content').exists()).toBe(false)
    expect(imageUrl).not.toHaveBeenCalled()

    await wrapper.get('button.pill').trigger('click')
    expect(wrapper.find('button.goal-toggle').exists()).toBe(false)
    const embeddedCard = wrapper.get('.goal-content.embedded')
    expect(embeddedCard.get('.goal-header-title').text()).toBe('Goal')
    expect(embeddedCard.get('.goal-header .goal-meta').text()).toContain('1 image')
    expect(embeddedCard.get('.goal-text strong').text()).toBe('clean')
    expect(embeddedCard.get('.goal-file-path').text()).toBe('/repo/plan.md')
    const fileToggle = embeddedCard.get('button.goal-file-toggle')
    expect(fileToggle.attributes('aria-expanded')).toBe('false')
    expect(embeddedCard.find('.goal-file .rich-content').exists()).toBe(false)
    await fileToggle.trigger('click')
    expect(fileToggle.attributes('aria-expanded')).toBe('true')
    expect(embeddedCard.find('.goal-file-body.open').exists()).toBe(true)
    expect(embeddedCard.get('.goal-file .rich-content li').text()).toBe('Step')
    expect(imageUrl).not.toHaveBeenCalled()
    intersect(true)
    await flushPromises()
    expect(imageUrl).toHaveBeenCalledWith('c1:g:0', false, expect.any(AbortSignal))
    expect(embeddedCard.get('button.thumb img').attributes('src')).toBe(url)
    const opener = embeddedCard.get('button.thumb').element as HTMLButtonElement
    opener.focus()
    await embeddedCard.get('button.thumb').trigger('click')
    await flushPromises()
    expect(imageUrl).toHaveBeenCalledTimes(2)
    expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(url)
    const thumbnail = imageUrl.mock.calls[0]![2] as AbortSignal
    const selected = imageUrl.mock.calls[1]![2] as AbortSignal
    intersect(false)
    await flushPromises()
    expect(thumbnail.aborted).toBe(true)
    expect(selected.aborted).toBe(false)
    expect(opener.querySelector('img')).toBeNull()
    expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(url)
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()
    expect(selected.aborted).toBe(true)
    expect(document.activeElement).toBe(opener)

    const summaryEl = wrapper.get('.summary .text').element
    expect(
      embeddedCard.element.compareDocumentPosition(summaryEl) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy()
    wrapper.unmount()
  })
})
