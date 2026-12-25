import { mount } from '@vue/test-utils'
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
    const imageUrl = vi.fn((id: string) => Promise.resolve(`data:image/png;base64,${id}`))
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
        provide: { [chatSessionKey as symbol]: { imageUrl } },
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
    expect(imageUrl).toHaveBeenCalledWith('c1:g:0')

    const summaryEl = wrapper.get('.summary .text').element
    expect(
      embeddedCard.element.compareDocumentPosition(summaryEl) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy()
    wrapper.unmount()
  })
})
