import { mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick, shallowReactive } from 'vue'
import { useChatScroll } from '../composables/chatScroll.ts'
import type { ChatScroll } from '../composables/chatScroll.ts'
import type { Activity, ChatSession } from '../model/chatSession.ts'
import type { Block, MetaBlock } from '../model/blocks.ts'
import type { TranscriptSlot } from '../model/transcript.ts'
import ChatView from './ChatView.vue'

interface ResizeEntryStub {
  target: Element
}

class MockResizeObserver {
  static instances: MockResizeObserver[] = []
  private readonly callback: (entries: ResizeEntryStub[]) => void
  readonly targets = new Set<Element>()

  constructor(callback: (entries: ResizeEntryStub[]) => void) {
    this.callback = callback
    MockResizeObserver.instances.push(this)
  }

  observe(target: Element): void {
    this.targets.add(target)
  }

  disconnect(): void {
    this.targets.clear()
  }

  trigger(targets: Element[]): void {
    const observed = targets.filter((target) => this.targets.has(target))
    if (observed.length > 0) this.callback(observed.map((target) => ({ target })))
  }
}

const PAGE_PADDING = 24

function makeBlock(key: string): Block {
  return {
    kind: 'markdown',
    key,
    messageId: `m-${key}`,
    stale: false,
    streaming: false,
    text: `text ${key}`,
  }
}

function makeAssistantMetaBlock(messageId: string, streaming = true): MetaBlock {
  return {
    kind: 'meta',
    key: `${messageId}:meta`,
    messageId,
    stale: false,
    streaming,
    role: 'assistant',
    source: 'human',
    time: 1000,
    timeEnd: streaming ? null : 2000,
    agent: 'build',
    model: 'test-model',
    variant: null,
    tokensIn: 0,
    tokensOut: 0,
    interrupted: false,
    failed: false,
    canUndo: false,
    copyable: false,
  }
}

function makeMaterializedSlot(
  seq: number,
  id: string,
  role: 'user' | 'assistant',
  blocks: readonly Block[],
  streaming = false,
): TranscriptSlot {
  return {
    kind: 'materialized',
    seq,
    id,
    message: {
      id,
      role,
      time: 1000,
      time_end: streaming ? null : 2000,
      source: { kind: 'human' },
      parts: role === 'user' ? [{ type: 'text', text: 'hi', time: 1000 }] : [],
      model: null,
      agent: role === 'assistant' ? 'build' : null,
      usage: null,
      error: null,
    },
    blocks,
    stale: false,
    lastCompaction: false,
  }
}

function setupChatView(options: { activity?: Activity; clientHeight?: number; rowsHeight?: number } = {}) {
  let rowsHeight = options.rowsHeight ?? 200
  let clientHeight = options.clientHeight ?? 800
  const session = shallowReactive({
    blocks: [makeBlock('b1')] as readonly Block[],
    activity: (options.activity ?? 'idle') as Activity,
    busy: (options.activity ?? 'idle') !== 'idle',
    generation: 1,
    moreBefore: false,
    loadingOlder: false,
    olderError: '',
    loadOlder: vi.fn(),
  })

  let chatScroll: ChatScroll | undefined
  const wrapper = mount(ChatView, {
    props: { session: session as unknown as ChatSession, following: true },
    global: {
      stubs: {
        BlockView: {
          props: ['block', 'fresh', 'leaving'],
          emits: ['gone'],
          setup() {
            chatScroll = useChatScroll()
            return {}
          },
          template:
            '<div class="block-stub" :data-key="block.key" :data-leaving="String(leaving)" @click="$emit(\'gone\')" />',
        },
        OlderMessages: true,
      },
    },
  })
  const scroller = wrapper.get('.scroller').element as HTMLElement
  const rows = wrapper.get('.rows').element as HTMLElement
  const footer = wrapper.get('.footer').element as HTMLElement

  Object.defineProperty(rows, 'offsetHeight', { configurable: true, get: () => rowsHeight })
  Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => clientHeight })
  Object.defineProperty(scroller, 'scrollHeight', {
    configurable: true,
    get: () => Math.max(clientHeight, rowsHeight + PAGE_PADDING),
  })
  const resizeObserver = MockResizeObserver.instances.find((observer) => observer.targets.has(rows))!

  return {
    wrapper,
    session,
    scroller,
    rows,
    footer,
    chatScroll: chatScroll!,
    setRowsHeight(height: number, notify = true) {
      rowsHeight = height
      if (notify) resizeObserver.trigger([rows])
    },
    setClientHeight(height: number, notify = true) {
      clientHeight = height
      if (notify) resizeObserver.trigger([scroller])
    },
  }
}

describe('ChatView scroll geometry', () => {
  const originalResizeObserver = globalThis.ResizeObserver

  beforeEach(() => {
    vi.useFakeTimers()
    MockResizeObserver.instances = []
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver
  })

  afterEach(() => {
    vi.useRealTimers()
    globalThis.ResizeObserver = originalResizeObserver
  })

  it.each<Activity>(['thinking', 'running', 'compacting', 'waiting_permission', 'waiting_question', 'idle'])(
    'never inflates footer height beyond pagePadding when rows shrink during %s',
    (activity) => {
      const { wrapper, footer, setRowsHeight } = setupChatView({
        activity,
        clientHeight: 800,
        rowsHeight: 1200,
      })
      setRowsHeight(1200)
      setRowsHeight(700)
      expect(footer.style.height).toBe('')
      wrapper.unmount()
    },
  )

  it('jumps to scrollHeight and re-engages following on generation reload', async () => {
    const { wrapper, session, scroller, setRowsHeight } = setupChatView({
      activity: 'idle',
      clientHeight: 600,
      rowsHeight: 1400,
    })
    await wrapper.setProps({ following: false })
    scroller.scrollTop = 120

    session.generation += 1
    session.blocks = [makeBlock('b2')]
    setRowsHeight(1000, false)
    await nextTick()
    await nextTick()

    expect(scroller.scrollTop).toBe(1000 + PAGE_PADDING)
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([true])
    wrapper.unmount()
  })

  it('holds sticky header in view while its block shrinks and stops after releaseHeader', () => {
    const { wrapper, scroller, chatScroll } = setupChatView({ clientHeight: 500, rowsHeight: 1600 })
    scroller.scrollTop = 400
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0 } as DOMRect)

    const blockEl = document.createElement('div')
    let blockHeight = 500
    Object.defineProperty(blockEl, 'offsetHeight', { configurable: true, get: () => blockHeight })
    // Block starts at document y = 200 (viewport top = 200 - scrollTop).
    vi.spyOn(blockEl, 'getBoundingClientRect').mockImplementation(
      () => ({ top: 200 - scroller.scrollTop }) as DOMRect,
    )

    chatScroll.holdHeader(blockEl, 38)
    const holdObserver = MockResizeObserver.instances.find((observer) => observer.targets.has(blockEl))!

    // Shrink block from 500 to 150 -> pinLimit = 200 + 150 - 38 = 312 < scrollTop 400.
    blockHeight = 150
    holdObserver.trigger([blockEl])
    expect(scroller.scrollTop).toBe(312)

    // Once released, further shrinkage does not clamp scrollTop.
    chatScroll.releaseHeader()
    blockHeight = 80
    holdObserver.trigger([blockEl])
    expect(scroller.scrollTop).toBe(312)
    wrapper.unmount()
  })

  it('tracks knownBlocks across multiple updates so added-then-removed blocks leave once', async () => {
    const { wrapper, session } = setupChatView({
      activity: 'thinking',
      clientHeight: 800,
      rowsHeight: 1000,
    })

    session.blocks = [makeBlock('b1'), makeBlock('b2')]
    await nextTick()
    session.blocks = [makeBlock('b1')]
    await nextTick()
    expect(
      wrapper.findAll('.block-stub').map((el) => [el.attributes('data-key'), el.attributes('data-leaving')]),
    ).toEqual([
      ['b1', 'false'],
      ['b2', 'true'],
    ])

    await wrapper.get('.block-stub[data-key="b2"]').trigger('click')
    await nextTick()
    expect(wrapper.findAll('.block-stub').map((el) => el.attributes('data-key'))).toEqual(['b1'])

    session.blocks = [makeBlock('b1'), makeBlock('b3')]
    await nextTick()
    expect(
      wrapper.findAll('.block-stub').map((el) => [el.attributes('data-key'), el.attributes('data-leaving')]),
    ).toEqual([
      ['b1', 'false'],
      ['b3', 'false'],
    ])
    wrapper.unmount()
  })
})

describe('ChatView virtualization', () => {
  const originalResizeObserver = globalThis.ResizeObserver

  beforeEach(() => {
    vi.useFakeTimers()
    MockResizeObserver.instances = []
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
    globalThis.ResizeObserver = originalResizeObserver
  })

  it('renders skeletons for placeholders, virtual spacers, and recomputes heights synchronously on fold toggle', async () => {
    const slots = [
      {
        kind: 'placeholder' as const,
        seq: 0,
        id: 'm0',
        meta: {
          seq: 0,
          id: 'm0',
          role: 'assistant' as const,
          source_kind: 'human',
          has_error: false,
          parts: [
            {
              kind: 'tool',
              chars: 60,
              lines: 5,
              code_blocks: 0,
              code_lines: 0,
              tables: 0,
              tool: 'bash',
              tool_lines: 5,
              width: null,
              height: null,
            },
          ],
        },
      },
      {
        kind: 'materialized' as const,
        seq: 1,
        id: 'm1',
        message: {
          id: 'm1',
          role: 'user' as const,
          time: 0,
          time_end: 0,
          source: { kind: 'human' as const },
          parts: [{ type: 'text' as const, text: 'hi', time: 0 }],
          model: null,
          agent: null,
          usage: null,
          error: null,
        },
        blocks: [makeBlock('m1:user')],
        stale: false,
        lastCompaction: false,
      },
    ]
    const requestRange = vi.fn()
    const evictAround = vi.fn()
    const evictAtBottom = vi.fn()
    const session = shallowReactive({
      blocks: slots[1]!.blocks,
      slots,
      activity: 'idle' as Activity,
      busy: false,
      generation: 1,
      moreBefore: true,
      loadingOlder: false,
      olderError: '',
      thinkingExpanded: false,
      detailsExpanded: false,
      loadOlder: vi.fn(),
      requestRange,
      evictAround,
      evictAtBottom,
    })

    const wrapper = mount(ChatView, {
      props: { session: session as unknown as ChatSession, following: true },
      global: {
        stubs: {
          BlockView: {
            props: ['block', 'fresh', 'leaving'],
            template: '<div class="block-stub" :data-key="block.key" />',
          },
          OlderMessages: true,
        },
      },
    })
    await nextTick()
    const skeleton = wrapper.find('.skeleton-frame')
    expect(skeleton.exists()).toBe(true)
    expect(skeleton.text()).toContain('bash')
    const initialHeight = skeleton.attributes('style')

    // Toggling detailsExpanded recomputes skeleton height synchronously with 0 network calls.
    requestRange.mockClear()
    session.detailsExpanded = true
    await nextTick()
    expect(skeleton.attributes('style')).not.toBe(initialHeight)
    expect(requestRange).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('removes retried virtualized assistant meta rows without leaving duplicates behind', async () => {
    const exitAnimations: Array<{ resolve: () => void }> = []
    vi.spyOn(HTMLElement.prototype, 'animate').mockImplementation((_keyframes, options) => {
      const isExitAnimation =
        typeof options === 'object' && options !== null && 'fill' in options && options.fill === 'forwards'
      if (!isExitAnimation) {
        return { finished: Promise.resolve({} as Animation), cancel: vi.fn() } as unknown as Animation
      }
      let resolve!: () => void
      const finished = new Promise<Animation>((res) => {
        resolve = () => res({} as Animation)
      })
      exitAnimations.push({ resolve })
      return { finished, cancel: vi.fn() } as unknown as Animation
    })

    const userBlock: Block = { ...makeBlock('m0'), messageId: 'm0' }
    const userSlot = makeMaterializedSlot(0, 'm0', 'user', [userBlock])
    const try1Meta = makeAssistantMetaBlock('m-try-1', true)
    const try1Slot = makeMaterializedSlot(1, 'm-try-1', 'assistant', [try1Meta], true)

    const session = shallowReactive({
      blocks: [userBlock, try1Meta] as readonly Block[],
      slots: [userSlot, try1Slot] as readonly TranscriptSlot[],
      activity: 'thinking' as Activity,
      busy: true,
      generation: 1,
      moreBefore: false,
      loadingOlder: false,
      olderError: '',
      thinkingExpanded: false,
      detailsExpanded: false,
      loadOlder: vi.fn(),
      requestRange: vi.fn(),
      evictAround: vi.fn(),
      evictAtBottom: vi.fn(),
    })

    const wrapper = mount(ChatView, {
      props: { session: session as unknown as ChatSession, following: true },
      global: {
        stubs: {
          MetaRow: true,
          MarkdownBlock: true,
          OlderMessages: true,
        },
      },
    })
    await nextTick()
    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(0)
    expect(wrapper.findAll('meta-row-stub')).toHaveLength(1)
    expect(wrapper.findAll('[data-message="m-try-1"]')).toHaveLength(1)

    // Retry 1: m-try-1 is removed and enters the leaving slot with initial leaving=true.
    session.slots = [userSlot]
    session.blocks = [userBlock]
    await nextTick()
    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(1)
    expect(exitAnimations).toHaveLength(1)

    exitAnimations[0]!.resolve()
    await Promise.resolve()
    await nextTick()
    expect(exitAnimations).toHaveLength(2)
    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(1)

    exitAnimations[1]!.resolve()
    await Promise.resolve()
    await nextTick()
    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(0)
    expect(wrapper.findAll('meta-row-stub')).toHaveLength(0)

    // Retry 2: m-try-2 streams and is also removed before m-try-3 succeeds.
    const try2Meta = makeAssistantMetaBlock('m-try-2', true)
    const try2Slot = makeMaterializedSlot(1, 'm-try-2', 'assistant', [try2Meta], true)
    session.slots = [userSlot, try2Slot]
    session.blocks = [userBlock, try2Meta]
    await nextTick()
    expect(wrapper.findAll('[data-message="m-try-2"]')).toHaveLength(1)
    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(0)

    session.slots = [userSlot]
    session.blocks = [userBlock]
    await nextTick()
    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(1)
    expect(exitAnimations).toHaveLength(3)

    exitAnimations[2]!.resolve()
    await Promise.resolve()
    await nextTick()
    expect(exitAnimations).toHaveLength(4)

    exitAnimations[3]!.resolve()
    await Promise.resolve()
    await nextTick()
    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(0)

    const try3Meta = makeAssistantMetaBlock('m-try-3', true)
    const try3Slot = makeMaterializedSlot(1, 'm-try-3', 'assistant', [try3Meta], true)
    session.slots = [userSlot, try3Slot]
    session.blocks = [userBlock, try3Meta]
    await nextTick()

    expect(wrapper.findAll('[data-leaving="true"]')).toHaveLength(0)
    expect(wrapper.findAll('meta-row-stub')).toHaveLength(1)
    expect(wrapper.findAll('[data-message="m-try-3"] meta-row-stub')).toHaveLength(1)
    expect(wrapper.findAll('[data-message="m-try-1"]')).toHaveLength(0)
    expect(wrapper.findAll('[data-message="m-try-2"]')).toHaveLength(0)
    wrapper.unmount()
  })
})
