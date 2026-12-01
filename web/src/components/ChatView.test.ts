import { mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick, shallowReactive } from 'vue'
import { useChatScroll } from '../composables/chatScroll.ts'
import type { ChatScroll } from '../composables/chatScroll.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { Activity, ChatSession } from '../model/chatSession.ts'
import type { Block } from '../model/blocks.ts'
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

function makeBlock(key: string, messageId = `m-${key}`): Block {
  return {
    kind: 'markdown',
    key,
    messageId,
    stale: false,
    streaming: false,
    text: `text ${key}`,
  }
}

function setupChatView(
  options: {
    activity?: Activity
    clientHeight?: number
    rowsHeight?: number
    totalMessages?: number
    loadedStart?: number
    loadedEnd?: number
    hasOlder?: boolean
    hasNewer?: boolean
    blocks?: readonly Block[]
  } = {},
) {
  let rowsHeight = options.rowsHeight ?? 200
  let clientHeight = options.clientHeight ?? 800
  const seqMap = new Map<string, number>([['m-b1', 0]])
  const session = shallowReactive({
    blocks: options.blocks ?? ([makeBlock('b1')] as readonly Block[]),
    activity: (options.activity ?? 'idle') as Activity,
    busy: (options.activity ?? 'idle') !== 'idle',
    generation: 1,
    totalMessages: options.totalMessages ?? 1,
    loadedStart: options.loadedStart ?? 0,
    loadedEnd: options.loadedEnd ?? 1,
    hasOlder: options.hasOlder ?? false,
    moreBefore: options.hasOlder ?? false,
    hasNewer: options.hasNewer ?? false,
    loadingOlder: false,
    loadingNewer: false,
    jumping: false,
    olderError: '',
    newerError: '',
    seqOf: (id: string) => seqMap.get(id),
    loadOlder: vi.fn(),
    loadNewer: vi.fn(),
    jumpToMessage: vi.fn(),
    jumpToLatest: vi.fn(),
  })

  let chatScroll: ChatScroll | undefined
  const wrapper = mount(ChatView, {
    props: { session: session as unknown as ChatSession, following: true },
    global: {
      plugins: [createAppI18n(['en'])],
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
    seqMap,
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
    vi.restoreAllMocks()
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

describe('ChatView pagination and message scrubber', () => {
  const originalResizeObserver = globalThis.ResizeObserver

  beforeEach(() => {
    MockResizeObserver.instances = []
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver
  })

  afterEach(() => {
    vi.restoreAllMocks()
    globalThis.ResizeObserver = originalResizeObserver
  })

  it('renders data-seq, newer-bar actions, and omits leaving animations on head-trimmed rows', async () => {
    const { wrapper, session, seqMap, scroller, setRowsHeight } = setupChatView({
      clientHeight: 600,
      rowsHeight: 1200,
      totalMessages: 100,
      loadedStart: 20,
      loadedEnd: 23,
      hasOlder: true,
      hasNewer: true,
      blocks: [],
    })
    seqMap.set('m0', 20)
    seqMap.set('m1', 21)
    seqMap.set('m2', 22)
    session.blocks = [makeBlock('k0', 'm0'), makeBlock('k1', 'm1'), makeBlock('k2', 'm2')]
    await nextTick()

    expect(wrapper.findAll('.block-stub').map((el) => el.attributes('data-seq'))).toEqual(['20', '21', '22'])
    expect(wrapper.find('.newer-bar').exists()).toBe(true)

    // Scrolling near bottom auto-triggers loadNewer.
    setRowsHeight(1200)
    scroller.scrollTop = 600
    await wrapper.get('.scroller').trigger('scroll')
    expect(session.loadNewer).toHaveBeenCalledTimes(1)

    // Head-trimming (loadedStart advances from 20 -> 21) must not leave m0 as a leaving row.
    session.loadedStart = 21
    session.loadedEnd = 24
    seqMap.delete('m0')
    seqMap.set('m3', 23)
    session.blocks = [makeBlock('k1', 'm1'), makeBlock('k2', 'm2'), makeBlock('k3', 'm3')]
    await nextTick()
    expect(
      wrapper.findAll('.block-stub').map((el) => [el.attributes('data-key'), el.attributes('data-leaving')]),
    ).toEqual([
      ['k1', 'false'],
      ['k2', 'false'],
      ['k3', 'false'],
    ])

    // Clicking "Jump to latest" inside newer-bar calls session.jumpToLatest.
    await wrapper.findAll('.newer-bar .newer-pill')[1]!.trigger('click')
    expect(session.jumpToLatest).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('drags the scrubber with zero network calls during move and jumps on pointerup', async () => {
    const { wrapper, session, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1000,
      totalMessages: 200,
      loadedStart: 150,
      loadedEnd: 200,
      hasOlder: true,
      hasNewer: false,
    })
    setRowsHeight(1000)
    await nextTick()

    const track = wrapper.get('.scrubber-track')
    const trackEl = track.element as HTMLElement
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 200 })
    vi.spyOn(trackEl, 'getBoundingClientRect').mockReturnValue({
      top: 0,
      bottom: 200,
      height: 200,
      left: 0,
      right: 14,
      width: 14,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    // Pointerdown near top -> zero jump calls, tooltip appears.
    trackEl.dispatchEvent(new PointerEvent('pointerdown', { button: 0, pointerId: 1, clientY: 12 }))
    await nextTick()
    expect(session.jumpToMessage).not.toHaveBeenCalled()
    expect(wrapper.get('.scrubber-tooltip').text()).toBe('1 / 200')

    // Pointermove to middle -> zero jump calls, tooltip updates.
    trackEl.dispatchEvent(new PointerEvent('pointermove', { pointerId: 1, clientY: 100 }))
    await nextTick()
    expect(session.jumpToMessage).not.toHaveBeenCalled()
    expect(wrapper.get('.scrubber-tooltip').text()).toMatch(/\/ 200$/)

    // Pointerup -> triggers jumpToMessage once and hides tooltip.
    trackEl.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, clientY: 100 }))
    await nextTick()
    expect(session.jumpToMessage).toHaveBeenCalledTimes(1)
    expect(wrapper.find('.scrubber-tooltip').exists()).toBe(false)
    wrapper.unmount()
  })

  it('computes bottomSeq from visible [data-seq] blocks and exposes jumpToMessage', async () => {
    const { wrapper, session, seqMap, scroller, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1000,
      totalMessages: 10,
      loadedStart: 0,
      loadedEnd: 3,
      hasOlder: false,
      hasNewer: true,
      blocks: [],
    })
    seqMap.set('m0', 0)
    seqMap.set('m1', 1)
    seqMap.set('m2', 2)
    session.blocks = [makeBlock('k0', 'm0'), makeBlock('k1', 'm1'), makeBlock('k2', 'm2')]
    await nextTick()

    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    const stubs = wrapper.findAll('.block-stub').map((w) => w.element as HTMLElement)
    vi.spyOn(stubs[0]!, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 180 } as DOMRect)
    vi.spyOn(stubs[1]!, 'getBoundingClientRect').mockReturnValue({ top: 180, bottom: 500 } as DOMRect)
    vi.spyOn(stubs[2]!, 'getBoundingClientRect').mockReturnValue({ top: 500, bottom: 800 } as DOMRect)

    setRowsHeight(1000)
    await nextTick()
    // Block index 1 (0-based seq 1 -> 1-based 2) spans viewport bottom (400).
    expect(wrapper.emitted('bottomSeq')?.at(-1)).toEqual([2])

    // Jumping to an already-loaded message scrolls locally without hitting session.jumpToMessage.
    const vm = wrapper.vm as unknown as { jumpToMessage(n: number): Promise<void> }
    await vm.jumpToMessage(2)
    expect(session.jumpToMessage).not.toHaveBeenCalled()

    // Jumping outside loaded window calls session.jumpToMessage.
    await vm.jumpToMessage(9)
    expect(session.jumpToMessage).toHaveBeenCalledWith(9)
    wrapper.unmount()
  })

  it('jumps to latest and restores following when scrubber pointerup reaches totalMessages', async () => {
    const { wrapper, session, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1000,
      totalMessages: 200,
      loadedStart: 0,
      loadedEnd: 100,
      hasOlder: false,
      hasNewer: true,
    })
    setRowsHeight(1000)
    await nextTick()

    const trackEl = wrapper.get('.scrubber-track').element as HTMLElement
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 200 })
    vi.spyOn(trackEl, 'getBoundingClientRect').mockReturnValue({
      top: 0,
      bottom: 200,
      height: 200,
      left: 0,
      right: 14,
      width: 14,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    trackEl.dispatchEvent(new PointerEvent('pointerdown', { button: 0, pointerId: 1, clientY: 12 }))
    await nextTick()
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([false])

    trackEl.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, clientY: 200 }))
    await nextTick()
    expect(session.jumpToLatest).toHaveBeenCalledTimes(1)
    expect(session.jumpToMessage).not.toHaveBeenCalled()
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([true])
    wrapper.unmount()
  })

  it('restores following from atEnd() on scrubber pointercancel', async () => {
    const { wrapper, scroller, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1000,
      totalMessages: 200,
      loadedStart: 100,
      loadedEnd: 200,
      hasOlder: true,
      hasNewer: false,
    })
    scroller.scrollTop = 1000 + PAGE_PADDING
    setRowsHeight(1000)
    await nextTick()

    const trackEl = wrapper.get('.scrubber-track').element as HTMLElement
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 200 })
    vi.spyOn(trackEl, 'getBoundingClientRect').mockReturnValue({
      top: 0,
      bottom: 200,
      height: 200,
      left: 0,
      right: 14,
      width: 14,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    trackEl.dispatchEvent(new PointerEvent('pointerdown', { button: 0, pointerId: 2, clientY: 100 }))
    await nextTick()
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([false])

    trackEl.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 2 }))
    await nextTick()
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([true])
    wrapper.unmount()
  })

  it('omits leaving animations on tail-trimmed rows and suppresses errorOutOfSight on loadNewer pages', async () => {
    const { wrapper, session } = setupChatView({
      clientHeight: 600,
      rowsHeight: 1200,
      totalMessages: 100,
      loadedStart: 20,
      loadedEnd: 24,
      hasOlder: true,
      hasNewer: true,
      blocks: [
        makeBlock('k20', 'm20'),
        makeBlock('k21', 'm21'),
        makeBlock('k22', 'm22'),
        makeBlock('k23', 'm23'),
      ],
    })
    await wrapper.setProps({ following: false })

    // Tail-trimming from loadOlder (loadedStart 20 -> 18, loadedEnd 24 -> 22) must not leave k22/k23 ghosts.
    session.loadedStart = 18
    session.loadedEnd = 22
    session.blocks = [
      makeBlock('k18', 'm18'),
      makeBlock('k19', 'm19'),
      makeBlock('k20', 'm20'),
      makeBlock('k21', 'm21'),
    ]
    await nextTick()
    expect(
      wrapper.findAll('.block-stub').map((el) => [el.attributes('data-key'), el.attributes('data-leaving')]),
    ).toEqual([
      ['k18', 'false'],
      ['k19', 'false'],
      ['k20', 'false'],
      ['k21', 'false'],
    ])

    // Appending a historical page via loadNewer (loadedEnd 22 -> 25) must not emit errorOutOfSight.
    const oldError: Block = {
      kind: 'error',
      key: 'err24',
      messageId: 'm24',
      stale: false,
      streaming: false,
      text: 'old error',
    }
    session.loadedEnd = 25
    session.blocks = [...session.blocks, makeBlock('k22', 'm22'), makeBlock('k23', 'm23'), oldError]
    await nextTick()
    expect(wrapper.emitted('errorOutOfSight')).toBeUndefined()
    wrapper.unmount()
  })
})
