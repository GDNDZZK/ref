import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'
import { chatScrollKey } from '../composables/chatScroll.ts'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { MetaBlock } from '../model/blocks.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { formatClock } from '../model/format.ts'
import { useConnectionStore } from '../stores/connection.ts'
import MetaRow from './MetaRow.vue'

function makeBlock(overrides: Partial<MetaBlock> = {}): MetaBlock {
  return {
    kind: 'meta',
    key: 'm1:meta',
    messageId: 'm1',
    streaming: false,
    stale: false,
    role: 'assistant',
    source: 'human',
    time: 1_700_000_000_000,
    timeEnd: 1_700_000_002_000,
    agent: 'build',
    model: 'gemini-4-neon',
    variant: null,
    tokensIn: 0,
    tokensOut: 0,
    interrupted: false,
    failed: false,
    canUndo: false,
    copyable: false,
    ...overrides,
  }
}

function mountMetaRow(block: MetaBlock) {
  const session = {
    undo: vi.fn().mockResolvedValue(undefined),
    copyMessage: vi.fn().mockResolvedValue(undefined),
  }

  return mount(MetaRow, {
    props: { block },
    global: {
      plugins: [createPinia(), createAppI18n(['en'])],
      provide: {
        [chatSessionKey as symbol]: session as unknown as ChatSession,
        [chatScrollKey as symbol]: {
          scroller: ref(null),
          hoveredMessageId: ref(''),
          holdHeader: vi.fn(),
          releaseHeader: vi.fn(),
        },
      },
    },
  })
}

describe('MetaRow', () => {
  it('preserves a single space between model and variant outside .variant', () => {
    const wrapper = mountMetaRow(makeBlock({ model: 'gemini-4-neon', variant: 'high' }))

    const modelFact = wrapper.get('.facts > .fact:nth-child(2)')
    expect(modelFact.text()).toContain('gemini-4-neon high')
    expect(modelFact.text()).toBe('·gemini-4-neon high')
    expect(modelFact.get('.variant').text()).toBe('high')
    wrapper.unmount()
  })

  it('omits trailing space and .variant element when variant is null', () => {
    const wrapper = mountMetaRow(makeBlock({ model: 'gemini-4-neon', variant: null }))

    const modelFact = wrapper.get('.facts > .fact:nth-child(2)')
    expect(modelFact.text()).toBe('·gemini-4-neon')
    expect(modelFact.find('.variant').exists()).toBe(false)
    wrapper.unmount()
  })

  it('shows only timestamp on the left for human user messages while keeping Undo and Copy', () => {
    const wrapper = mountMetaRow(
      makeBlock({
        role: 'user',
        source: 'human',
        agent: null,
        model: null,
        canUndo: true,
        copyable: true,
      }),
    )

    expect(wrapper.find('.human').exists()).toBe(false)
    expect(wrapper.find('.human-ring').exists()).toBe(false)
    expect(wrapper.get('.facts').text()).not.toContain('You')
    expect(wrapper.findAll('.facts > .fact')).toHaveLength(1)
    expect(wrapper.get('.facts > .fact').text()).toBe(formatClock(1_700_000_000_000))
    expect(wrapper.find('button.action').text()).toContain('Undo')
    expect(wrapper.find('.copy').exists()).toBe(true)
    wrapper.unmount()
  })

  it('hides the Undo button in readonly mode while keeping Copy', () => {
    const pinia = createPinia()
    useConnectionStore(pinia).hello = { server_version: '0.2.8', cwd: '', readonly: true }
    const session = { undo: vi.fn(), copyMessage: vi.fn() }
    const wrapper = mount(MetaRow, {
      props: {
        block: makeBlock({
          role: 'user',
          source: 'human',
          agent: null,
          model: null,
          canUndo: true,
          copyable: true,
        }),
      },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: {
          [chatSessionKey as symbol]: session as unknown as ChatSession,
          [chatScrollKey as symbol]: {
            scroller: ref(null),
            hoveredMessageId: ref(''),
            holdHeader: vi.fn(),
            releaseHeader: vi.fn(),
          },
        },
      },
    })
    expect(wrapper.find('button.action').exists()).toBe(false)
    expect(wrapper.find('.copy').exists()).toBe(true)
    wrapper.unmount()
  })
})
