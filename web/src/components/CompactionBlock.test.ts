import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { beforeAll, describe, expect, it, vi } from 'vitest'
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
  }
}

describe('CompactionBlock', () => {
  beforeAll(async () => {
    await preloadMathEngine()
  })

  it('embeds goal card above summary and shows pill icon without external toggle pill', async () => {
    const url = `${location.origin}/api/image/v1/${'a'.repeat(64)}/${'b'.repeat(64)}`
    const imageUrl = vi.fn().mockResolvedValue(url)
    const session = { imageUrl, storedImagesEnabled: true, storedUrl: () => url, storedError: vi.fn() }
    const wrapper = mount(CompactionBlock, {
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
    expect(imageUrl).toHaveBeenCalledWith('c1:g:0', false, expect.any(AbortSignal))
    expect(embeddedCard.get('button.thumb img').attributes('src')).toBe(url)
    await embeddedCard.get('button.thumb').trigger('click')
    await flushPromises()
    expect(imageUrl).toHaveBeenCalledTimes(2)
    expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(url)

    const summaryEl = wrapper.get('.summary .text').element
    expect(
      embeddedCard.element.compareDocumentPosition(summaryEl) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy()
    wrapper.unmount()
  })
})
