import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick, onMounted, ref, shallowReactive } from 'vue'
import { useChatScroll } from '../composables/chatScroll.ts'
import type { ChatScroll } from '../composables/chatScroll.ts'
import { chatSessionKey, paneVisibleKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { Activity, ChatSession } from '../model/chatSession.ts'
import type { Block } from '../model/blocks.ts'
import { assistantMessage, chatSessionWith, snapshot, textPart, userMessage } from '../model/testMessages.ts'
import { DEFAULT_MESSAGE_WINDOW_SIZE } from '../model/transcript.ts'
import type { MessagesPage, RefApi } from '../net/api.ts'
import { RefError } from '../net/connection.ts'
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

interface Intersection {
  target: Element
  isIntersecting: boolean
}

const observers = new Map<Element, (visible: boolean) => void>()
const instances = new Map<Element, MockIntersectionObserver>()

class MockIntersectionObserver {
  readonly callback: (entries: Intersection[]) => void
  private readonly targets = new Set<Element>()

  constructor(callback: MockIntersectionObserver['callback']) {
    this.callback = callback
  }

  observe(target: Element): void {
    this.targets.add(target)
    instances.set(target, this)
    observers.set(target, (isIntersecting) => this.callback([{ target, isIntersecting }]))
  }

  unobserve(target: Element): void {
    this.targets.delete(target)
    instances.delete(target)
    observers.delete(target)
  }

  disconnect(): void {
    for (const target of this.targets) this.unobserve(target)
  }
}

const PAGE_PADDING = 24

function imageLink(object: string, size = 3) {
  return {
    url: `${location.origin}/api/image/v1/${'a'.repeat(64)}/${object.repeat(64)}`,
    mime: 'image/png',
    size,
    expiresAt: performance.now() + 30_000,
  }
}

function attachments(id: string, count = 1) {
  const user = userMessage(id, 'attached')
  for (let part = 1; part <= count; part++) {
    user.parts.push({ type: 'image', name: null, id: `${id}:${part}:0`, mime: 'image/png', data: '', size: 3 })
  }
  return user
}

async function mountImageChat(
  initial: ReturnType<typeof snapshot>,
  messagesBefore = vi.fn<RefApi['messagesBefore']>(),
) {
  vi.useRealTimers()
  const paneVisible = ref(true)
  const getImage = vi.fn()
  const session = chatSessionWith({ getImage, messagesBefore, attach: vi.fn().mockResolvedValue(initial) })
  await session.attach(true)
  const wrapper = mount(ChatView, {
    props: { session },
    attachTo: document.body,
    global: {
      plugins: [createPinia(), createAppI18n(['en'])],
      provide: { [chatSessionKey as symbol]: session, [paneVisibleKey as symbol]: paneVisible },
      stubs: { MetaRow: true },
    },
  })
  await flushPromises()
  return {
    wrapper,
    session,
    getImage,
    paneVisible,
    current: () => document.querySelector('.scrim img')?.getAttribute('src'),
    dispose() {
      wrapper.unmount()
      session.dispose()
    },
  }
}

const AFTER_VERSION_EXPIRY = 300_001

async function beginRenewal(chat: Awaited<ReturnType<typeof mountImageChat>>, elapsed: number) {
  const { wrapper, getImage, current } = chat
  const thumb = wrapper.get('button.thumb')
  const enter = observers.get(thumb.element)!
  const first = imageLink('a')
  getImage.mockResolvedValueOnce(first)
  enter(true)
  await flushPromises()
  await thumb.trigger('click')
  await flushPromises()
  expect(current()).toBe(first.url)
  expect(getImage.mock.calls.filter(([, id]) => id === 'u:1:0')).toHaveLength(1)
  const old = document.querySelector('.scrim img')!
  enter(false)
  await nextTick()
  expect(current()).toBe(first.url)

  let resolve!: (link: typeof first) => void
  let reject!: (error: Error) => void
  const pending = new Promise<typeof first>((done, fail) => {
    resolve = done
    reject = fail
  })
  vi.spyOn(performance, 'now').mockReturnValue(performance.now() + elapsed)
  getImage.mockReturnValueOnce(pending)
  enter(true)
  await flushPromises()
  expect(getImage).toHaveBeenLastCalledWith('ses_1', 'u:1:0', false)
  expect(thumb.find('img').exists()).toBe(false)
  expect(current()).toBeUndefined()
  expect(document.querySelector('.scrim .loading-placeholder')).not.toBeNull()
  return { thumb, old, resolve, reject }
}

function deferredImage() {
  let resolve!: (link: ReturnType<typeof imageLink>) => void
  let reject!: (error: Error) => void
  const promise = new Promise<ReturnType<typeof imageLink>>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

async function queuedChat() {
  const chat = await mountImageChat(snapshot([attachments('u', 4)]))
  const { wrapper, session, current, getImage } = chat
  const thumbs = wrapper.findAll('button.thumb')
  const thumb = thumbs[0]!
  const enter = observers.get(thumb.element)!
  const load = vi.spyOn(session, 'imageUrl')
  const clock = vi.spyOn(performance, 'now').mockReturnValue(performance.now())
  const revision = session.imageRevision('u:1:0')
  const first = imageLink('a')
  const third = deferredImage()
  const fourth = deferredImage()
  const renewal = deferredImage()
  const retry = deferredImage()
  let initial = true
  let active = 0
  let peak = 0
  function reply(id: string, explicit: boolean) {
    if (id === 'u:3:0') return third.promise
    if (id === 'u:4:0') return fourth.promise
    if (id === 'u:2:0') return Promise.resolve(imageLink('2'))
    if (id !== 'u:1:0') return Promise.reject(new Error('Unexpected image'))
    if (explicit) return retry.promise
    if (!initial) return renewal.promise
    initial = false
    return Promise.resolve(first)
  }
  getImage.mockImplementation((_sid: string, id: string, explicit: boolean) => {
    peak = Math.max(peak, ++active)
    return reply(id, explicit).finally(() => active--)
  })
  function calls(...parts: (number | 'retry')[]) {
    const expected = [1, 2, ...parts].map((part) => {
      const explicit = part === 'retry'
      return ['ses_1', `u:${explicit ? 1 : part}:0`, explicit]
    })
    expect(getImage.mock.calls).toEqual(expected)
    expect(peak).toBeLessThanOrEqual(2)
    expect(session.imageRevision('u:1:0')).toBe(revision)
  }
  async function open(elapsed = AFTER_VERSION_EXPIRY) {
    enter(true)
    await flushPromises()
    await thumb.trigger('click')
    await flushPromises()
    calls()
    expect(current()).toBe(first.url)
    expect(load.mock.calls.map(([id]) => id)).toEqual(['u:1:0', 'u:1:0', 'u:2:0'])
    const selection = load.mock.calls[1]![2]!
    expect(load.mock.calls[2]![2]!.aborted).toBe(true)
    const old = document.querySelector('.scrim img')!
    const scrim = document.querySelector('.scrim')!
    enter(false)
    clock.mockReturnValue(performance.now() + elapsed)
    await flushPromises()
    calls()
    expect(load.mock.calls[0]![2]!.aborted).toBe(true)
    expect(selection.aborted).toBe(false)
    expect(document.querySelector('.scrim img')).toBe(old)
    expect(current()).toBe(first.url)
    return { old, scrim, selection }
  }
  async function occupy(both = true) {
    observers.get(thumbs[2]!.element)!(true)
    if (both) observers.get(thumbs[3]!.element)!(true)
    await flushPromises()
    expect(active).toBe(both ? 2 : 1)
  }
  async function reenter() {
    enter(true)
    await flushPromises()
    expect(session.storedUrl('u:1:0')).toBeUndefined()
    expect(current()).toBeUndefined()
    expect(document.querySelector('.scrim .loading-placeholder')).not.toBeNull()
    const [id, explicit, signal] = load.mock.calls.at(-1)!
    expect([id, explicit, signal?.aborted]).toEqual(['u:1:0', false, false])
    return signal!
  }
  async function close() {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()
    expect(document.querySelector('.scrim')).toBeNull()
  }
  async function dispose() {
    chat.dispose()
    for (const request of [third, fourth, renewal, retry]) request.resolve(imageLink('0'))
    await flushPromises()
    clock.mockRestore()
    load.mockRestore()
  }
  return {
    session,
    current,
    load,
    thumb,
    enter,
    open,
    close,
    occupy,
    reenter,
    third,
    fourth,
    renewal,
    retry,
    calls,
    dispose,
  }
}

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
    pendingScrollSeq: undefined as number | undefined,
    consumePendingScrollSeq(): number | undefined {
      const seq = session.pendingScrollSeq
      session.pendingScrollSeq = undefined
      return seq
    },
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
          props: ['block', 'fresh', 'leaving', 'fadeOnly'],
          emits: ['gone'],
          setup() {
            chatScroll = useChatScroll()
            return {}
          },
          template:
            '<div class="block-stub" :data-key="block.key" :data-fade-only="fadeOnly ? \'true\' : undefined" @click="$emit(\'gone\')" />',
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

function readRowStates(wrapper: VueWrapper): Array<Array<string | undefined>> {
  return wrapper
    .findAll('.block-stub')
    .map((el) => [el.attributes('data-key'), el.attributes('data-leaving'), el.attributes('data-fade-only')])
}

describe('ChatView scroll geometry', () => {
  const originalResizeObserver = globalThis.ResizeObserver

  beforeEach(() => {
    vi.useFakeTimers()
    MockResizeObserver.instances = []
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver
    vi.stubGlobal('IntersectionObserver', MockIntersectionObserver)
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    observers.clear()
    instances.clear()
    globalThis.ResizeObserver = originalResizeObserver
  })

  const changes = ['older images', 'older messages', 'newer images']
  it.each(changes)('keeps the selected node when %s arrive', async (change): Promise<void> => {
    const append = change === 'newer images'
    const history = append ? {} : { start_seq: 1, total_messages: 2, more_before: true }
    const initial = snapshot([attachments('u')], history)
    let deliver!: (page: MessagesPage) => void
    const page = new Promise<MessagesPage>((resolve) => (deliver = resolve))
    const messagesBefore = vi.fn<RefApi['messagesBefore']>().mockReturnValue(page)
    const { wrapper, session, getImage, current, dispose } = await mountImageChat(initial, messagesBefore)
    const load = vi.spyOn(session, 'imageUrl')
    const renewal = deferredImage()
    const loading = append ? undefined : session.loadOlder()
    try {
      if (!append) {
        expect(messagesBefore.mock.calls).toEqual([['ses_1', 'u', DEFAULT_MESSAGE_WINDOW_SIZE]])
        expect(session.loadingOlder).toBe(true)
      }
      const thumb = wrapper.get('button.thumb')
      const first = imageLink('a')
      getImage.mockResolvedValueOnce(first)
      observers.get(thumb.element)!(true)
      await flushPromises()
      await thumb.trigger('click')
      await flushPromises()
      const selection = load.mock.calls[1]![2]!
      const node = document.querySelector('.scrim img')!
      expect(current()).toBe(first.url)
      document.querySelector<HTMLButtonElement>('.scrim .zoom-in')!.click()
      await nextTick()
      const zoom = () => document.querySelector('.scrim .zoom-reset')?.textContent?.trim()
      expect(zoom()).toBe('125%')
      vi.spyOn(performance, 'now').mockReturnValue(first.expiresAt + 1000)
      const counter = () => document.querySelector('.scrim .counter')?.textContent?.trim()
      if (append) {
        session.applyEvent({ type: 'message', message: attachments('newer') })
        await vi.waitFor(() => expect(counter()).toBe('1 / 2'))
      } else {
        const older = change === 'older images' ? attachments('older') : userMessage('older', 'text')
        deliver({ messages: [older], start_seq: 0, end_seq: 1, more_before: false })
        await loading
        await flushPromises()
        expect(session.hasOlder).toBe(false)
        expect(session.blocks.some((block) => block.messageId === 'older')).toBe(true)
        expect(counter()).toBe(change === 'older images' ? '2 / 2' : undefined)
      }
      expect(load).toHaveBeenCalledTimes(2)
      expect(getImage.mock.calls).toEqual([['ses_1', 'u:1:0', false]])
      expect(selection.aborted).toBe(false)
      expect(current()).toBe(first.url)
      expect(document.querySelector('.scrim img')).toBe(node)
      expect(node.isConnected).toBe(true)
      expect(zoom()).toBe('125%')

      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await flushPromises()
      expect(selection.aborted).toBe(true)
      getImage.mockImplementation((_sid: string, id: string) => {
        if (id === 'u:1:0') return renewal.promise
        return Promise.resolve(imageLink('c'))
      })
      await thumb.trigger('click')
      await flushPromises()
      expect(current()).toBeUndefined()
      expect(document.querySelector('.scrim .loading-placeholder')).not.toBeNull()
      expect(getImage).toHaveBeenCalledTimes(2)
      expect(getImage).toHaveBeenLastCalledWith('ses_1', 'u:1:0', false)
      renewal.resolve(imageLink('b'))
      await flushPromises()
      expect(current()).toBe(imageLink('b').url)
      expect(zoom()).toBe('100%')
      const expected = ['u:1:0', 'u:1:0']
      if (change !== 'older messages') expected.push(append ? 'newer:1:0' : 'older:1:0')
      expect(getImage.mock.calls).toEqual(expected.map((id) => ['ses_1', id, false]))
    } finally {
      deliver({ messages: [], start_seq: 0, end_seq: 0, more_before: false })
      renewal.resolve(imageLink('0'))
      await loading
      dispose()
    }
  })

  it.each([
    { elapsed: AFTER_VERSION_EXPIRY, object: 'b' },
    { elapsed: 31_000, object: 'a' },
  ])('open selection follows a renewed thumbnail %#', async ({ elapsed, object }) => {
    const chat = await mountImageChat(snapshot([attachments('u')]))
    try {
      const { thumb, old, resolve } = await beginRenewal(chat, elapsed)
      expect(chat.getImage.mock.calls).toEqual([
        ['ses_1', 'u:1:0', false],
        ['ses_1', 'u:1:0', false],
      ])
      const renewed = imageLink(object)
      resolve(renewed)
      await flushPromises()
      expect(thumb.get('img').attributes('src')).toBe(renewed.url)
      expect(chat.current()).toBe(renewed.url)
      expect(document.querySelector('.scrim .loading-placeholder')).toBeNull()
      old.dispatchEvent(new Event('error'))
      await flushPromises()
      expect(chat.current()).toBe(renewed.url)
      expect(thumb.get('img').attributes('src')).toBe(renewed.url)
      expect(chat.getImage).toHaveBeenCalledTimes(2)
    } finally {
      chat.dispose()
    }
  })

  it.each([
    { elapsed: AFTER_VERSION_EXPIRY, object: 'b' },
    { elapsed: 31_000, object: 'a' },
  ])('queued renewal keeps the settled selection: $elapsed', async ({ elapsed, object }): Promise<void> => {
    const chat = await queuedChat()
    try {
      const { old, scrim, selection } = await chat.open(elapsed)
      await chat.occupy()
      chat.calls(3, 4)
      const viewer = await chat.reenter()
      chat.calls(3, 4)
      chat.enter(false)
      await flushPromises()
      expect(viewer.aborted).toBe(true)
      expect(selection.aborted).toBe(false)
      chat.third.resolve(imageLink('3'))
      await flushPromises()
      chat.calls(3, 4, 1)
      const renewed = imageLink(object)
      chat.renewal.resolve(renewed)
      await flushPromises()
      expect(document.querySelector('.scrim')).toBe(scrim)
      expect(scrim.querySelector('[role=status]')).toBeNull()
      expect(chat.current()).toBe(renewed.url)
      expect(chat.thumb.find('img').exists()).toBe(false)
      expect(old.isConnected).toBe(false)
      old.dispatchEvent(new Event('error'))
      chat.fourth.resolve(imageLink('4'))
      await flushPromises()
      expect(chat.current()).toBe(renewed.url)
      expect(chat.load).toHaveBeenCalledTimes(6)
      expect(selection.aborted).toBe(false)
      chat.enter(true)
      await flushPromises()
      expect(chat.thumb.get('img').attributes('src')).toBe(renewed.url)
      chat.calls(3, 4, 1)
    } finally {
      await chat.dispose()
    }
  })

  it('queued renewal failure waits for explicit retry', async (): Promise<void> => {
    const chat = await queuedChat()
    try {
      const { scrim } = await chat.open()
      await chat.occupy()
      await chat.reenter()
      chat.enter(false)
      chat.calls(3, 4)
      chat.third.resolve(imageLink('3'))
      await flushPromises()
      chat.calls(3, 4, 1)
      chat.renewal.reject(new RefError('offline', 'preview_timeout'))
      chat.fourth.resolve(imageLink('4'))
      await flushPromises()
      expect(chat.current()).toBeUndefined()
      expect(scrim.querySelector('.loading-placeholder')).toBeNull()
      expect(scrim.querySelector('.preview-error')?.textContent).toContain('Image timed out')
      expect(chat.session.storedUrl('u:3:0')).toBe(imageLink('3').url)
      expect(chat.session.storedUrl('u:4:0')).toBe(imageLink('4').url)
      chat.enter(true)
      await flushPromises()
      expect(chat.thumb.text()).toContain('Retry')
      chat.calls(3, 4, 1)
      scrim.querySelector<HTMLButtonElement>('.preview-error button')!.click()
      await flushPromises()
      chat.calls(3, 4, 1, 'retry')
      chat.retry.resolve(imageLink('b'))
      await flushPromises()
      expect(chat.current()).toBe(imageLink('b').url)
      expect(chat.thumb.get('img').attributes('src')).toBe(chat.current())
      expect(scrim.querySelector('[role=status]')).toBeNull()
      // A successful selection can now recheck its expired neighbor.
      chat.calls(3, 4, 1, 'retry', 2)
    } finally {
      await chat.dispose()
    }
  })

  const viewers = ['thumbnail', 'lightbox']
  it.each(viewers)('queued retry outlives its %s', async (source): Promise<void> => {
    const chat = await queuedChat()
    try {
      const { scrim } = await chat.open()
      await chat.reenter()
      chat.calls(1)
      chat.renewal.reject(new RefError('offline', 'preview_timeout'))
      await flushPromises()
      expect(chat.thumb.text()).toContain('Retry')
      expect(scrim.querySelector('.preview-error')?.textContent).toContain('Image timed out')
      await chat.occupy()
      if (source === 'thumbnail') {
        // Exercise the handler, not pointer access through the overlay.
        await chat.thumb.trigger('click')
        chat.enter(false)
      } else {
        scrim.querySelector<HTMLButtonElement>('.preview-error button')!.click()
        await chat.close()
      }
      await flushPromises()
      const [id, explicit, signal] = chat.load.mock.calls.at(-1)!
      expect([id, explicit, signal?.aborted]).toEqual(['u:1:0', true, true])
      chat.calls(1, 3, 4)
      chat.third.resolve(imageLink('3'))
      await flushPromises()
      chat.calls(1, 3, 4, 'retry')
      chat.retry.resolve(imageLink('b'))
      chat.fourth.resolve(imageLink('4'))
      await flushPromises()
      expect(chat.session.storedError('u:1:0')).toBeUndefined()
      if (source === 'thumbnail') {
        expect(chat.current()).toBe(imageLink('b').url)
        expect(chat.thumb.find('img').exists()).toBe(false)
      } else {
        expect(chat.thumb.get('img').attributes('src')).toBe(imageLink('b').url)
        expect(document.querySelector('.scrim')).toBeNull()
      }
      chat.calls(1, 3, 4, 'retry')
    } finally {
      await chat.dispose()
    }
  })

  it.each(viewers)('last viewer cancels before dispatch: %s first', async (first): Promise<void> => {
    const chat = await queuedChat()
    try {
      const { selection } = await chat.open()
      await chat.occupy()
      const viewer = await chat.reenter()
      if (first === 'lightbox') await chat.close()
      chat.enter(false)
      if (first === 'thumbnail') await chat.close()
      expect(selection.aborted && viewer.aborted).toBe(true)
      chat.third.resolve(imageLink('3'))
      chat.fourth.resolve(imageLink('4'))
      await flushPromises()
      chat.calls(3, 4)
      expect(document.querySelector('.scrim')).toBeNull()
      expect(chat.session.storedUrl('u:1:0')).toBeUndefined()
      expect(chat.session.storedError('u:1:0')).toBeUndefined()
      chat.enter(true)
      await flushPromises()
      chat.calls(3, 4, 1)
      chat.renewal.resolve(imageLink('b'))
      await flushPromises()
      expect(chat.thumb.get('img').attributes('src')).toBe(imageLink('b').url)
      expect(document.querySelector('.scrim')).toBeNull()
      chat.calls(3, 4, 1)
    } finally {
      await chat.dispose()
    }
  })

  it.each(['started', 'visible'])('keeps a %s thumbnail renewal', async (mode): Promise<void> => {
    const chat = await queuedChat()
    try {
      await chat.open()
      const visible = mode === 'visible'
      await chat.occupy(visible)
      await chat.reenter()
      if (visible) {
        chat.calls(3, 4)
        chat.third.resolve(imageLink('3'))
      } else {
        chat.calls(3, 1)
        chat.enter(false)
      }
      await flushPromises()
      chat.calls(...(visible ? [3, 4, 1] : [3, 1]))
      chat.renewal.resolve(imageLink('b'))
      chat.third.resolve(imageLink('3'))
      chat.fourth.resolve(imageLink('4'))
      await flushPromises()
      expect(chat.current()).toBe(imageLink('b').url)
      expect(chat.thumb.find('img').exists()).toBe(visible)
      chat.calls(...(visible ? [3, 4, 1] : [3, 1]))
    } finally {
      await chat.dispose()
    }
  })

  it('follows an explicit thumbnail retry after the opening lease check failed', async () => {
    const { wrapper, getImage, current, dispose } = await mountImageChat(snapshot([attachments('u')]))
    try {
      const thumb = wrapper.get('button.thumb')
      const first = imageLink('a')
      getImage.mockResolvedValueOnce(first).mockRejectedValueOnce(new RefError('offline', 'preview_timeout'))
      observers.get(thumb.element)!(true)
      await flushPromises()
      vi.spyOn(performance, 'now').mockReturnValue(first.expiresAt + 1)
      await thumb.trigger('click')
      await flushPromises()
      expect(current()).toBeUndefined()
      expect(document.querySelector('.scrim .preview-error')?.textContent).toContain('Image timed out')
      expect(thumb.text()).toContain('Retry')
      expect(getImage).toHaveBeenCalledTimes(2)

      const renewed = imageLink('b')
      getImage.mockResolvedValueOnce(renewed)
      await thumb.trigger('click')
      await flushPromises()
      expect(getImage).toHaveBeenCalledTimes(3)
      expect(getImage).toHaveBeenLastCalledWith('ses_1', 'u:1:0', true)
      expect(thumb.get('img').attributes('src')).toBe(renewed.url)
      expect(current()).toBe(renewed.url)
      expect(document.querySelector('.scrim [role=status]')).toBeNull()
    } finally {
      dispose()
    }
  })

  it('blocks cached links and prefetch on an unrecorded selection failure', async () => {
    const initial = snapshot([attachments('u', 2)])
    const { wrapper, session, getImage, current, dispose } = await mountImageChat(initial)
    try {
      const thumb = wrapper.get('button.thumb')
      const first = imageLink('a')
      getImage.mockResolvedValueOnce(first)
      observers.get(thumb.element)!(true)
      await flushPromises()
      vi.spyOn(session, 'imageUrl').mockRejectedValueOnce(new RefError('offline', 'preview_unbound'))
      await thumb.trigger('click')
      await flushPromises()
      expect(thumb.get('img').attributes('src')).toBe(first.url)
      expect(current()).toBeUndefined()
      expect(document.querySelector('.scrim .preview-error')?.textContent).toContain('Image unavailable')
      expect(getImage).toHaveBeenCalledOnce()
    } finally {
      dispose()
    }
  })

  it.each([
    { action: 'navigate', reject: false },
    { action: 'page', reject: false },
    { action: 'pane', reject: true },
    { action: 'close', reject: false },
    { action: 'replace', reject: false },
    { action: 'replace', reject: true },
    { action: 'session', reject: false },
    { action: 'disconnect', reject: true },
  ])('ignores a late thumbnail renewal after selection release %#', async ({ action, reject }) => {
    const navigate = action === 'navigate'
    const initial = snapshot([attachments('u', navigate ? 2 : 1)])
    const chat = await mountImageChat(initial)
    const { wrapper, getImage, session, current } = chat
    let other: ChatSession | undefined
    try {
      const loads = vi.spyOn(session, 'imageUrl')
      if (navigate) getImage.mockImplementation(() => Promise.resolve(imageLink('c')))
      const renewal = await beginRenewal(chat, AFTER_VERSION_EXPIRY)
      const selection = loads.mock.calls[1]![2]!
      expect(selection.aborted).toBe(false)
      let expected: string | undefined
      switch (action) {
        case 'navigate':
          window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }))
          expected = imageLink('c').url
          break
        case 'page':
          vi.spyOn(document, 'hidden', 'get').mockReturnValue(true)
          document.dispatchEvent(new Event('visibilitychange'))
          break
        case 'pane':
          chat.paneVisible.value = false
          break
        case 'close':
          window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
          break
        case 'replace':
          getImage.mockResolvedValueOnce(imageLink('d'))
          session.applyEvent({ type: 'message', message: attachments('u') })
          expected = imageLink('d').url
          break
        case 'session':
          other = chatSessionWith({ getImage, attach: vi.fn().mockResolvedValue(initial) })
          await other.attach(true)
          await wrapper.setProps({ session: other })
          break
        case 'disconnect':
          session.suspendImagePreviews()
          session.invalidateStoredImages()
          break
      }
      await flushPromises()
      expect(selection.aborted).toBe(true)
      expect(current()).toBe(expected)
      const count = getImage.mock.calls.length
      if (reject) renewal.reject(new RefError('offline', 'preview_timeout'))
      else renewal.resolve(imageLink('b'))
      await flushPromises()
      expect(getImage).toHaveBeenCalledTimes(count)
      expect(current()).toBe(expected)
      expect(document.querySelector('.scrim .preview-error')).toBeNull()
      if (!expected && action !== 'page') expect(document.querySelector('.scrim')).toBeNull()
      if (action === 'replace') expect(renewal.thumb.get('img').attributes('src')).toBe(expected)
    } finally {
      chat.dispose()
      other?.dispose()
    }
  })

  it('refreshes only a replaced binding in the thumbnail and open lightbox, ignoring late replies', async () => {
    const user = attachments('u')
    const { wrapper, session, getImage, current, dispose } = await mountImageChat(
      snapshot([user, attachments('other')]),
    )
    try {
      const thumbs = wrapper.findAll('button.thumb')
      const opener = thumbs[0]!
      const first = imageLink('1')
      const side = imageLink('2')
      getImage.mockResolvedValueOnce(first).mockResolvedValueOnce(side)
      for (const thumb of thumbs) observers.get(thumb.element)!(true)
      await flushPromises()
      const neighbor = thumbs[1]!.get('img').element
      await opener.trigger('click')
      await flushPromises()
      const scrim = document.querySelector('.scrim')
      expect(current()).toBe(first.url)
      getImage.mockResolvedValueOnce(imageLink('3'))
      session.applyEvent({ type: 'message', message: attachments('u') })
      await flushPromises()
      expect(opener.get('img').attributes('src')).toBe(imageLink('3').url)
      expect(current()).toBe(imageLink('3').url)

      let finish!: (link: typeof first) => void
      getImage.mockReturnValueOnce(new Promise<typeof first>((resolve) => (finish = resolve)))
      const repeat = () => session.applyEvent({ type: 'part', message_id: 'u', index: 1, part: user.parts[1]! })
      repeat()
      await flushPromises()
      expect(opener.find('img').exists()).toBe(false)
      expect(current()).toBeUndefined()
      expect(document.querySelector('.scrim')).toBe(scrim)
      getImage.mockResolvedValueOnce(imageLink('5'))
      repeat()
      await flushPromises()
      expect(current()).toBe(imageLink('5').url)
      finish(imageLink('4'))
      await flushPromises()
      expect(current()).toBe(imageLink('5').url)
      expect(opener.get('img').attributes('src')).toBe(imageLink('5').url)
      expect(thumbs[1]!.get('img').element).toBe(neighbor)
      expect(getImage.mock.calls.map(([, id]) => id)).toEqual(['u:1:0', 'other:1:0', 'u:1:0', 'u:1:0', 'u:1:0'])
      session.applyEvent({ type: 'removed', message_id: 'u' })
      await vi.waitFor(() => expect(document.querySelector('.scrim')).toBeNull())
      expect(getImage).toHaveBeenCalledTimes(5)
    } finally {
      dispose()
    }
  })

  it('preserves gallery positions on repeated identical Markdown and reloads the selected source', async () => {
    const text = '![a](a) ![another](a)'
    const message = assistantMessage('m', [textPart(text)], { time_end: 1 })
    const { wrapper, session, getImage, current, dispose } = await mountImageChat(snapshot([message]))
    try {
      const target = wrapper.findAll('.inline-preview')[1]!
      const repeat = () => session.applyEvent({ type: 'part', message_id: 'm', index: 0, part: textPart(text) })
      getImage.mockResolvedValueOnce(imageLink('1'))
      observers.get(target.element)!(true)
      await flushPromises()
      getImage.mockResolvedValueOnce(imageLink('2'))
      repeat()
      await flushPromises()
      expect(target.get('img').attributes('src')).toBe(imageLink('2').url)
      const opener = target.get('button.preview-thumb').element as HTMLButtonElement
      opener.focus()
      opener.click()
      await flushPromises()
      const scrim = document.querySelector('.scrim')
      expect(current()).toBe(imageLink('2').url)
      getImage.mockResolvedValueOnce(imageLink('3'))
      repeat()
      await flushPromises()
      expect(document.querySelector('.scrim')).toBe(scrim)
      expect(scrim?.querySelector('.counter')?.textContent?.trim()).toBe('2 / 2')
      expect(current()).toBe(imageLink('3').url)
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await flushPromises()
      expect(document.activeElement).toBe(opener)
      expect(target.get('img').attributes('src')).toBe(imageLink('3').url)
      expect(getImage).toHaveBeenCalledTimes(3)
    } finally {
      dispose()
    }
  })

  it('reauthorizes a promoted attachment when its queued binding is withdrawn', async () => {
    const prompt = attachments('q')
    const { wrapper, session, getImage, current, dispose } = await mountImageChat(snapshot([], { queued: [prompt] }))
    try {
      getImage.mockResolvedValueOnce(imageLink('1')).mockResolvedValueOnce(imageLink('2'))
      session.applyEvent({ type: 'message', message: prompt })
      await vi.waitFor(() => expect(wrapper.find('button.thumb').exists()).toBe(true))
      const thumb = wrapper.get('button.thumb')
      observers.get(thumb.element)!(true)
      await flushPromises()
      await thumb.trigger('click')
      await flushPromises()
      expect(current()).toBe(imageLink('1').url)
      session.applyEvent({ type: 'queue', messages: [] })
      await flushPromises()
      expect(thumb.get('img').attributes('src')).toBe(imageLink('2').url)
      expect(current()).toBe(imageLink('2').url)
      session.applyEvent({ type: 'removed', message_id: 'q' })
      await vi.waitFor(() => expect(document.querySelector('.scrim')).toBeNull())
      expect(getImage).toHaveBeenCalledTimes(2)
    } finally {
      dispose()
    }
  })

  it('releases offscreen viewers before admitting a new batch and checks leases only on reentry', async () => {
    const { wrapper, getImage, dispose } = await mountImageChat(snapshot([attachments('u', 6)]))
    try {
      const thumbs = wrapper.findAll('button.thumb').map((thumb) => thumb.element)
      expect(thumbs).toHaveLength(6)
      const observer = instances.get(thumbs[0]!)!
      expect(instances.get(thumbs[5]!)).toBe(observer)
      expect(getImage).not.toHaveBeenCalled()
      const size = 20 * 1024 * 1024
      getImage.mockImplementation((_sid: string, id: string) => Promise.resolve(imageLink(id[2]!, size)))
      for (const target of thumbs.slice(0, 4)) observers.get(target)!(true)
      await flushPromises()
      expect(wrapper.findAll('button.thumb img')).toHaveLength(4)
      expect(getImage).toHaveBeenCalledTimes(4)
      observer.callback([
        ...thumbs.slice(4).map((target) => ({ target, isIntersecting: true })),
        ...thumbs.slice(0, 4).map((target) => ({ target, isIntersecting: false })),
      ])
      await flushPromises()
      expect(wrapper.findAll('button.thumb img')).toHaveLength(2)
      const fifth = thumbs[4]!
      const sixth = thumbs[5]!
      const enter = observers.get(fifth)!
      enter(false)
      await nextTick()
      enter(true)
      await flushPromises()
      expect(fifth.querySelector('img')?.src).toBe(imageLink('5').url)
      expect(getImage).toHaveBeenCalledTimes(6)
      vi.spyOn(performance, 'now').mockReturnValue(performance.now() + 31_000)
      enter(false)
      await nextTick()
      getImage.mockResolvedValueOnce(imageLink('7', size))
      enter(true)
      await nextTick()
      expect(fifth.querySelector('img')).toBeNull()
      await flushPromises()
      expect(fifth.querySelector('img')?.src).toBe(imageLink('7').url)
      expect(sixth.querySelector('img')?.src).toBe(imageLink('6').url)
      expect(getImage).toHaveBeenCalledTimes(7)
    } finally {
      dispose()
    }
  })

  it('waits for fresh intersections across pane and page changes and keeps failures until retry', async () => {
    const { wrapper, session, getImage, paneVisible, current, dispose } = await mountImageChat(
      snapshot([attachments('u')]),
    )
    try {
      const hidden = vi.spyOn(document, 'hidden', 'get')
      const showPage = async (visible: boolean) => {
        hidden.mockReturnValue(!visible)
        document.dispatchEvent(new Event('visibilitychange'))
        await flushPromises()
      }
      const thumb = wrapper.get('button.thumb')
      const initial = observers.get(thumb.element)!
      getImage.mockResolvedValueOnce(imageLink('1')).mockResolvedValueOnce(imageLink('2'))
      initial(true)
      await flushPromises()
      await thumb.trigger('click')
      await flushPromises()
      expect(current()).toBe(imageLink('1').url)
      await showPage(false)
      session.applyEvent({ type: 'message', message: attachments('u') })
      await flushPromises()
      expect(current()).toBeUndefined()
      expect(thumb.find('img').exists()).toBe(false)
      expect(getImage).toHaveBeenCalledOnce()
      await showPage(true)
      initial(true)
      await flushPromises()
      expect(current()).toBe(imageLink('2').url)
      expect(thumb.find('img').exists()).toBe(false)
      observers.get(thumb.element)!(true)
      await flushPromises()
      expect(thumb.get('img').attributes('src')).toBe(imageLink('2').url)
      paneVisible.value = false
      await flushPromises()
      expect(document.querySelector('.scrim')).toBeNull()
      session.applyEvent({ type: 'message', message: attachments('u') })
      await flushPromises()
      paneVisible.value = true
      await flushPromises()
      expect(getImage).toHaveBeenCalledTimes(2)
      getImage.mockRejectedValueOnce(new RefError('offline', 'preview_timeout'))
      const enter = observers.get(thumb.element)!
      enter(true)
      await flushPromises()
      enter(false)
      await nextTick()
      enter(true)
      await flushPromises()
      expect(getImage).toHaveBeenCalledTimes(3)
      expect(thumb.text()).toContain('Retry')
      getImage.mockResolvedValueOnce(imageLink('4'))
      await thumb.trigger('click')
      await flushPromises()
      expect(getImage).toHaveBeenLastCalledWith('ses_1', 'u:1:0', true)
      expect(thumb.get('img').attributes('src')).toBe(imageLink('4').url)
    } finally {
      dispose()
    }
  })

  it('checks the goal lease on open and shares retry and revocation with its thumbnail', async () => {
    vi.useRealTimers()
    const user = userMessage('u', 'attached')
    const id = 'u:g:0'
    user.goal_context = {
      text: '<session_goal>shared</session_goal>',
      images: [{ id, mime: 'image/png', data: '', size: 3 }],
    }
    const first = imageLink('1')
    let resolve!: (link: typeof first) => void
    const pending = new Promise<typeof first>((done) => {
      resolve = done
    })
    const getImage = vi.fn().mockResolvedValueOnce(first).mockReturnValueOnce(pending)
    const session = chatSessionWith({ getImage, attach: vi.fn().mockResolvedValue(snapshot([user])) })
    await session.attach(true)
    const wrapper = mount(ChatView, {
      props: { session },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
        stubs: { MetaRow: true },
      },
    })
    const current = () => document.querySelector('.scrim img')?.getAttribute('src')
    try {
      await wrapper.get('button.goal-toggle').trigger('click')
      await flushPromises()
      const thumb = wrapper.get('.goal-content button.thumb')
      observers.get(thumb.element)!(true)
      await flushPromises()
      expect(thumb.get('img').attributes('src')).toBe(first.url)
      vi.spyOn(performance, 'now').mockReturnValue(first.expiresAt + 1)
      await thumb.trigger('click')
      await flushPromises()
      expect(document.querySelector('.scrim')).not.toBeNull()
      expect(current()).toBeUndefined()
      expect(getImage).toHaveBeenCalledTimes(2)
      const next = imageLink('2')
      resolve(next)
      await flushPromises()
      expect(current()).toBe(next.url)
      const old = document.querySelector('.scrim img')!
      old.dispatchEvent(new Event('error'))
      await flushPromises()
      expect(thumb.text()).toContain('Image unavailable')
      expect(getImage).toHaveBeenCalledTimes(2)
      const retry = imageLink('3')
      getImage.mockResolvedValueOnce(retry)
      document.querySelector<HTMLButtonElement>('.scrim .preview-error button')!.click()
      await flushPromises()
      expect(getImage).toHaveBeenLastCalledWith('ses_1', id, true)
      old.dispatchEvent(new Event('error'))
      await nextTick()
      expect(current()).toBe(retry.url)
      expect(thumb.get('img').attributes('src')).toBe(retry.url)
      session.suspendImagePreviews()
      session.invalidateStoredImages()
      await flushPromises()
      expect(document.querySelector('.scrim')).toBeNull()
      expect(thumb.find('img').exists()).toBe(false)
      expect(getImage).toHaveBeenCalledTimes(3)
    } finally {
      wrapper.unmount()
      session.dispose()
    }
  })

  it('discards a pending attachment across disconnect, reattach and configuration changes', async () => {
    vi.useRealTimers()
    const user = userMessage('u', 'attached')
    user.parts.push({ type: 'image', name: null, mime: 'image/png', id: 'u:1:0', data: '', size: 3 })
    const first = imageLink('1')
    const second = imageLink('2')
    const last = imageLink('3')
    let resolve!: (link: typeof first) => void
    const pending = new Promise<typeof first>((done) => {
      resolve = done
    })
    const getImage = vi
      .fn()
      .mockReturnValueOnce(pending)
      .mockResolvedValueOnce(second)
      .mockResolvedValue(last)
    const attach = vi.fn().mockResolvedValue(snapshot([user]))
    const session = chatSessionWith({ getImage, attach })
    await session.attach(true)
    const wrapper = mount(ChatView, {
      props: { session },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
        stubs: { MetaRow: true },
      },
    })
    const current = () => wrapper.get('button.thumb img').attributes('src')
    try {
      await flushPromises()
      const oldObserver = observers.get(wrapper.get('button.thumb').element)!
      oldObserver(true)
      await flushPromises()
      expect(getImage).toHaveBeenCalledOnce()
      session.suspendImagePreviews()
      session.invalidateStoredImages()
      await flushPromises()
      expect(getImage).toHaveBeenCalledOnce()
      attach.mockRejectedValueOnce(new Error('offline'))
      await expect(session.resync()).rejects.toThrow('offline')
      oldObserver(true)
      await flushPromises()
      expect(getImage).toHaveBeenCalledOnce()
      expect(observers.size).toBe(0)
      await session.resync()
      await flushPromises()
      oldObserver(true)
      expect(getImage).toHaveBeenCalledOnce()
      observers.get(wrapper.get('button.thumb').element)!(true)
      await flushPromises()
      expect(current()).toBe(second.url)
      resolve(first)
      await flushPromises()
      expect(current()).toBe(second.url)
      await wrapper.get('button.thumb').trigger('click')
      await flushPromises()
      expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(second.url)
      session.invalidateImagePreviews()
      session.invalidateStoredImages()
      await flushPromises()
      expect(document.querySelector('.scrim')).toBeNull()
      expect(current()).toBe(last.url)
    } finally {
      wrapper.unmount()
      session.dispose()
    }
  })

  it('keeps an open attachment across preview resets and navigates to prose on demand', async () => {
    vi.useRealTimers()
    const user = userMessage('u', 'attached')
    user.parts.push({ type: 'image', name: null, mime: 'image/png', id: 'file', data: '', size: 3 })
    const prose = assistantMessage('m', [textPart('![one](a) ![two](b)')], { time_end: 1 })
    const attach = vi.fn().mockResolvedValue(snapshot([user, prose]))
    const getImage = vi.fn().mockResolvedValue(imageLink('b')).mockResolvedValueOnce(imageLink('a'))
    const session = chatSessionWith({ getImage, attach })
    await session.attach(true)
    const wrapper = mount(ChatView, {
      props: { session },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
        stubs: { MetaRow: true },
      },
    })
    const current = () => document.querySelector('.scrim img')?.getAttribute('src')
    const step = async (key: string) => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key }))
      await flushPromises()
    }
    try {
      await flushPromises()
      observers.get(wrapper.get('button.thumb').element)!(true)
      await flushPromises()
      await wrapper.get('button.thumb').trigger('click')
      await flushPromises()
      expect(current()).toBe(imageLink('a').url)
      expect(getImage).toHaveBeenCalledOnce()
      await step('ArrowRight')
      expect(current()).toBe(imageLink('b').url)
      expect(getImage).toHaveBeenCalledTimes(2)
      await step('ArrowLeft')
      const scrim = document.querySelector('.scrim')
      session.invalidateImagePreviews()
      await flushPromises()
      expect(document.querySelector('.scrim')).toBe(scrim)
      expect(current()).toBe(imageLink('a').url)
      expect(getImage).toHaveBeenCalledTimes(2)
      await step('ArrowRight')
      expect(getImage).toHaveBeenCalledTimes(3)
      session.invalidateImagePreviews()
      await flushPromises()
      expect(document.querySelector('.scrim')).toBeNull()
    } finally {
      wrapper.unmount()
      session.dispose()
    }
  })

  it('restores focus after evicting the opener without refetch loops', async () => {
    vi.useRealTimers()
    const prose = assistantMessage('m', [textPart('![a](a) ![b](b) ![c](c)')], { time_end: 1 })
    const attach = vi.fn().mockResolvedValue(snapshot([prose]))
    const large = imageLink('b', 18 * 1024 * 1024)
    const getImage = vi.fn().mockResolvedValue(large)
    const session = chatSessionWith({ getImage, attach })
    await session.attach(true)
    const wrapper = mount(ChatView, {
      props: { session },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
        stubs: { MetaRow: true },
      },
    })
    try {
      await flushPromises()
      const previews = wrapper.findAll('.inline-preview')
      observers.get(previews[0]!.element)!(true)
      observers.get(previews[1]!.element)!(true)
      await flushPromises()
      const thumbs = wrapper.element.querySelectorAll('button.preview-thumb')
      expect(thumbs).toHaveLength(2)
      const opener = thumbs[0] as HTMLButtonElement
      opener.focus()
      opener.click()
      await flushPromises()
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }))
      await flushPromises()
      getImage.mockRejectedValueOnce(new RefError('timeout', 'preview_timeout'))
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }))
      await flushPromises()
      document.querySelector<HTMLButtonElement>('.scrim .preview-error button')!.click()
      await flushPromises()
      expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(large.url)
      expect(getImage).toHaveBeenCalledTimes(4)
      expect(opener.querySelector('img')).toBeNull()
      expect(opener.isConnected).toBe(true)
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await flushPromises()
      expect(wrapper.element.querySelectorAll('button.preview-thumb')).toHaveLength(2)
      expect(getImage).toHaveBeenCalledTimes(5)
      expect(document.activeElement).toBe(opener)
      expect(opener.querySelector('img')?.alt).toBe('a')
    } finally {
      wrapper.unmount()
      session.dispose()
    }
  })

  it('preview lightbox', async () => {
    vi.useRealTimers()
    const paneVisible = ref(false)
    const text = '[![one](a)](https://page.example/) ![two](a) ![three](b)'
    const message = assistantMessage('m', [textPart(text)], { time_end: 1 })
    const getImage = vi.fn().mockResolvedValue(imageLink('b'))
    const session = chatSessionWith({ getImage, attach: vi.fn().mockResolvedValue(snapshot([message])) })
    await session.attach(true)
    const wrapper = mount(ChatView, {
      props: { session },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session, [paneVisibleKey as symbol]: paneVisible },
        stubs: { MetaRow: true },
      },
    })
    await flushPromises()
    expect(observers.size).toBe(0)
    session.invalidateImagePreviews()
    await flushPromises()
    expect(observers.size).toBe(0)
    paneVisible.value = true
    await flushPromises()
    const placeholders = (wrapper.element as Element).querySelectorAll('.inline-preview')
    expect(placeholders).toHaveLength(3)
    expect(observers.size).toBe(3)
    for (const target of placeholders) observers.get(target)!(false)
    instances.get(placeholders[0]!)!.disconnect()
    expect(observers.size).toBe(2)
    expect(observers.has(placeholders[2]!)).toBe(true)
    expect(getImage).not.toHaveBeenCalled()
    observers.get(placeholders[1]!)!(true)
    await flushPromises()
    expect(getImage).toHaveBeenCalledOnce()
    expect(placeholders[0]!.querySelector('a')?.href).toBe('https://page.example/')
    const thumb = placeholders[1]!.querySelector<HTMLButtonElement>('button.preview-thumb')!
    thumb.focus()
    thumb.click()
    await flushPromises()
    const counter = () => document.body.querySelector('.scrim .counter')?.textContent?.trim()
    expect(counter()).toBe('2 / 3')
    expect(getImage).toHaveBeenCalledOnce()
    getImage.mockRejectedValueOnce(new RefError('never show this', 'preview_timeout'))
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }))
    await flushPromises()
    expect(counter()).toBe('3 / 3')
    expect(document.body.textContent).not.toContain('never show this')
    const retry = document.querySelector<HTMLButtonElement>('.scrim .preview-error button')!
    retry.click()
    await flushPromises()
    expect(getImage).toHaveBeenCalledTimes(3)
    expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(imageLink('b').url)
    document.querySelector('.scrim img')!.dispatchEvent(new Event('error'))
    await nextTick()
    expect(document.querySelector('.scrim .preview-error')).not.toBeNull()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flushPromises()
    expect(document.activeElement).toBe(thumb)
    thumb.querySelector('img')!.dispatchEvent(new Event('error'))
    await nextTick()
    placeholders[1]!.querySelector<HTMLButtonElement>('.retry')!.click()
    await flushPromises()
    expect(getImage).toHaveBeenCalledTimes(4)
    observers.get(placeholders[1]!)!(false)
    await nextTick()
    vi.spyOn(performance, 'now').mockReturnValue(performance.now() + 31_000)
    const fresh = imageLink('c')
    getImage.mockResolvedValue(fresh)
    observers.get(placeholders[1]!)!(true)
    await nextTick()
    expect(thumb.querySelector('img')).toBeNull()
    await flushPromises()
    expect(thumb.querySelector('img')?.src).toBe(fresh.url)
    expect(getImage).toHaveBeenCalledTimes(5)
    paneVisible.value = false
    await flushPromises()
    expect(observers.size).toBe(0)
    session.invalidateImagePreviews()
    await flushPromises()
    expect(wrapper.element.querySelector('.inline-preview img')).toBeNull()
    expect(getImage).toHaveBeenCalledTimes(5)
    paneVisible.value = true
    await flushPromises()
    expect(observers.size).toBe(3)
    session.applyEvent({ type: 'part', message_id: 'm', index: 0, part: textPart('![new](a)') })
    await vi.waitFor(() => expect(observers.size).toBe(1))
    for (const enter of observers.values()) enter(true)
    await flushPromises()
    expect(getImage).toHaveBeenCalledTimes(6)
    wrapper.unmount()
    session.dispose()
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
      ['b1', undefined],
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
      ['b1', undefined],
      ['b3', undefined],
    ])
    wrapper.unmount()
  })

  it('sets fadeOnly on batch or tail removal and clears it for non-tail single removal', async () => {
    const { wrapper, session } = setupChatView({
      clientHeight: 800,
      rowsHeight: 1000,
      blocks: [makeBlock('b1'), makeBlock('b2'), makeBlock('b3')],
    })

    session.blocks = [makeBlock('b1')]
    await nextTick()
    expect(readRowStates(wrapper)).toEqual([
      ['b1', undefined, 'true'],
      ['b2', 'true', 'true'],
      ['b3', 'true', 'true'],
    ])

    await wrapper.get('.block-stub[data-key="b2"]').trigger('click')
    await wrapper.get('.block-stub[data-key="b3"]').trigger('click')
    await nextTick()
    expect(readRowStates(wrapper)).toEqual([['b1', undefined, undefined]])

    // Removing a single non-tail block keeps fadeOnly=false (2-stage fade + collapse).
    session.blocks = [makeBlock('b1'), makeBlock('b2'), makeBlock('b3')]
    await nextTick()
    session.blocks = [makeBlock('b1'), makeBlock('b3')]
    await nextTick()
    expect(readRowStates(wrapper)).toEqual([
      ['b1', undefined, undefined],
      ['b2', 'true', undefined],
      ['b3', undefined, undefined],
    ])
    wrapper.unmount()
  })

  it('filters off-screen leaving rows and holds Case B glide until fade and glide both finish', async () => {
    const { wrapper, session, scroller } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1200,
      blocks: [makeBlock('b1'), makeBlock('b2'), makeBlock('b3'), makeBlock('b4')],
    })
    scroller.scrollTop = 500
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    const stubs = wrapper.findAll('.block-stub').map((w) => w.element as HTMLElement)
    const rects: Record<string, { top: number; bottom: number }> = {
      b1: { top: -200, bottom: 100 },
      b2: { top: 100, bottom: 350 },
      b3: { top: 350, bottom: 450 },
      b4: { top: 500, bottom: 700 },
    }
    for (const el of stubs) {
      const key = el.dataset.key ?? ''
      vi.spyOn(el, 'getBoundingClientRect').mockReturnValue(rects[key]! as DOMRect)
    }

    session.blocks = [makeBlock('b1')]
    await nextTick()

    // Off-screen b4 disappears immediately; visible b2 and b3 remain as fadeOnly leaving rows.
    expect(readRowStates(wrapper)).toEqual([
      ['b1', undefined, 'true'],
      ['b2', 'true', 'true'],
      ['b3', 'true', 'true'],
    ])

    // Emitting gone before the glide completes holds leaving rows until the glide finishes.
    await wrapper.get('.block-stub[data-key="b2"]').trigger('click')
    await wrapper.get('.block-stub[data-key="b3"]').trigger('click')
    await nextTick()
    expect(wrapper.findAll('.block-stub').map((el) => el.attributes('data-key'))).toEqual(['b1', 'b2', 'b3'])

    vi.advanceTimersByTime(320)
    await nextTick()
    expect(scroller.scrollTop).toBe(200)
    expect(wrapper.findAll('.block-stub').map((el) => el.attributes('data-key'))).toEqual(['b1'])
    wrapper.unmount()
  })

  it('skips the undo batch transition when blocks are removed and appended in the same frame', async () => {
    const { wrapper, session, scroller, rows } = setupChatView({
      clientHeight: 400,
      rowsHeight: 2000,
      blocks: [makeBlock('b1'), makeBlock('b2'), makeBlock('b3')],
    })
    scroller.scrollTop = 1200
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    const rects: Record<string, { top: number; bottom: number }> = {
      b1: { top: -1100, bottom: -900 },
      b2: { top: 100, bottom: 250 },
      b3: { top: 250, bottom: 400 },
    }
    for (const w of wrapper.findAll('.block-stub')) {
      const el = w.element as HTMLElement
      vi.spyOn(el, 'getBoundingClientRect').mockReturnValue(rects[el.dataset.key ?? '']! as DOMRect)
    }
    const animateSpy = vi.spyOn(rows, 'animate')

    // b2 and b3 are removed while b4 appears in the same frame (e.g. undo followed by resend).
    session.blocks = [makeBlock('b1'), makeBlock('b4')]
    await nextTick()

    const states = new Map(
      readRowStates(wrapper).map(([key, leaving, fadeOnly]) => [key, { leaving, fadeOnly }]),
    )
    expect(states.get('b2')).toEqual({ leaving: 'true', fadeOnly: undefined })
    expect(states.get('b3')).toEqual({ leaving: 'true', fadeOnly: undefined })
    expect(states.get('b4')?.leaving).toBeUndefined()
    expect(animateSpy).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('runs Case C settle-in reveal after huge undo and cancels cleanly on user gesture or reload', async () => {
    const { wrapper, session, scroller, rows, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 2000,
      blocks: [makeBlock('b1'), makeBlock('b2'), makeBlock('b3')],
    })
    scroller.scrollTop = 1200
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    const rects: Record<string, { top: number; bottom: number }> = {
      b1: { top: -1100, bottom: -900 },
      b2: { top: -500, bottom: -100 },
      b3: { top: 100, bottom: 400 },
    }
    for (const w of wrapper.findAll('.block-stub')) {
      const el = w.element as HTMLElement
      vi.spyOn(el, 'getBoundingClientRect').mockReturnValue(rects[el.dataset.key ?? '']! as DOMRect)
    }

    let rejectReveal!: (reason?: unknown) => void
    const cancelReveal = vi.fn(() => rejectReveal(new DOMException('cancelled', 'AbortError')))
    const animateSpy = vi.spyOn(rows, 'animate').mockReturnValue({
      finished: new Promise<Animation>((_res, rej) => {
        rejectReveal = rej
      }),
      cancel: cancelReveal,
    } as unknown as Animation)

    session.blocks = [makeBlock('b1')]
    await nextTick()
    expect(wrapper.findAll('.block-stub').map((el) => el.attributes('data-key'))).toEqual(['b1', 'b3'])
    expect(scroller.scrollTop).toBe(1200)
    expect(animateSpy).not.toHaveBeenCalled()

    setRowsHeight(300, false)
    await wrapper.get('.block-stub[data-key="b3"]').trigger('click')
    await nextTick()
    await nextTick()
    expect(scroller.scrollTop).toBe(0)
    expect(animateSpy).toHaveBeenCalledTimes(1)

    // User scroll gesture cancels the reveal animation and clears inline styles.
    await wrapper.get('.scroller').trigger('wheel', { deltaY: -40 })
    await Promise.resolve()
    await nextTick()
    expect(cancelReveal).toHaveBeenCalledTimes(1)
    expect(rows.style.opacity).toBe('')
    expect(rows.style.transform).toBe('')

    // Session reload (generation change) cancels an in-flight Case B scroll tween cleanly.
    session.generation += 1
    session.blocks = [makeBlock('c1'), makeBlock('c2')]
    setRowsHeight(1000, false)
    await nextTick()
    await nextTick()
    scroller.scrollTop = 500
    const cStubs = wrapper.findAll('.block-stub').map((w) => w.element as HTMLElement)
    vi.spyOn(cStubs[0]!, 'getBoundingClientRect').mockReturnValue({ top: -200, bottom: 200 } as DOMRect)
    vi.spyOn(cStubs[1]!, 'getBoundingClientRect').mockReturnValue({ top: 200, bottom: 500 } as DOMRect)
    const cancelRafSpy = vi.spyOn(window, 'cancelAnimationFrame')
    session.blocks = [makeBlock('c1')]
    await nextTick()
    expect(wrapper.findAll('.block-stub[data-leaving="true"]')).toHaveLength(1)

    session.generation += 1
    session.blocks = [makeBlock('d1')]
    await nextTick()
    await nextTick()
    expect(cancelRafSpy).toHaveBeenCalled()
    expect(wrapper.findAll('.block-stub[data-leaving="true"]')).toHaveLength(0)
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
      ['k1', undefined],
      ['k2', undefined],
      ['k3', undefined],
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
      ['k18', undefined],
      ['k19', undefined],
      ['k20', undefined],
      ['k21', undefined],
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

  it('keeps windowed thumbHeight stable across off-screen page loads and pins following at bottom', async () => {
    const { wrapper, session, seqMap, scroller, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1200,
      totalMessages: 10,
      loadedStart: 5,
      loadedEnd: 8,
      hasOlder: true,
      hasNewer: true,
      blocks: [],
    })
    await wrapper.setProps({ following: false })
    seqMap.set('m5', 5)
    seqMap.set('m6', 6)
    seqMap.set('m7', 7)
    session.blocks = [makeBlock('k5', 'm5'), makeBlock('k6', 'm6'), makeBlock('k7', 'm7')]
    await nextTick()

    const trackEl = wrapper.get('.scrubber-track').element as HTMLElement
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 400 })
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    const mockStubRects = (rects: Record<string, { top: number; bottom: number }>) => {
      for (const el of wrapper.findAll('.block-stub').map((w) => w.element as HTMLElement)) {
        const key = el.dataset.key ?? ''
        const rect = rects[key] ?? { top: 800, bottom: 1000 }
        vi.spyOn(el, 'getBoundingClientRect').mockReturnValue(rect as DOMRect)
      }
    }
    mockStubRects({
      k5: { top: 0, bottom: 200 },
      k6: { top: 200, bottom: 400 },
      k7: { top: 400, bottom: 800 },
    })
    setRowsHeight(1200)
    await nextTick()

    // Nominal visible estimate (400 / 120 = 3.333) over 10 total on a 400px track -> thumbHeight = 133px.
    const thumb = wrapper.get('.scrubber-thumb').element as HTMLElement
    expect(thumb.style.height).toBe('133px')

    // Prepend off-screen older messages and double rowsHeight: thumbHeight stays 133px.
    seqMap.set('m3', 3)
    seqMap.set('m4', 4)
    session.loadedStart = 3
    session.blocks = [
      makeBlock('k3', 'm3'),
      makeBlock('k4', 'm4'),
      makeBlock('k5', 'm5'),
      makeBlock('k6', 'm6'),
      makeBlock('k7', 'm7'),
    ]
    setRowsHeight(2400, false)
    await nextTick()
    mockStubRects({
      k3: { top: -800, bottom: -400 },
      k4: { top: -400, bottom: 0 },
      k5: { top: 0, bottom: 200 },
      k6: { top: 200, bottom: 400 },
      k7: { top: 400, bottom: 800 },
    })
    setRowsHeight(2400)
    await nextTick()
    expect(thumb.style.height).toBe('133px')

    // Windowed following && !hasNewer pins thumb to the very bottom without intra-message drift.
    session.hasNewer = false
    session.loadedEnd = 10
    seqMap.set('m8', 8)
    seqMap.set('m9', 9)
    session.blocks = [makeBlock('k8', 'm8'), makeBlock('k9', 'm9')]
    await wrapper.setProps({ following: true })
    await nextTick()
    mockStubRects({ k8: { top: 0, bottom: 300 }, k9: { top: 300, bottom: 500 } })
    setRowsHeight(1200)
    await nextTick()
    expect(thumb.style.height).toBe('133px')
    expect(thumb.style.transform).toBe('translateY(267px)')

    await wrapper.setProps({ following: false })
    await nextTick()
    const thumbY = Number.parseFloat(thumb.style.transform.replace('translateY(', ''))
    expect(thumbY).toBeCloseTo((8 / 8.5) * 267, 4)
    wrapper.unmount()
  })

  it('keeps thumbHeight constant and thumbTop strictly monotonic across alternating short/tall messages', async () => {
    const { wrapper, session, seqMap, scroller, setRowsHeight } = setupChatView({
      clientHeight: 600,
      rowsHeight: 2000,
      totalMessages: 80,
      loadedStart: 40,
      loadedEnd: 46,
      hasOlder: true,
      hasNewer: true,
      blocks: [],
    })
    await wrapper.setProps({ following: false })
    const heights = [40, 600, 40, 600, 40, 600]
    for (let i = 0; i < heights.length; ++i) {
      seqMap.set(`m${40 + i}`, 40 + i)
    }
    session.blocks = heights.map((_, i) => makeBlock(`k${40 + i}`, `m${40 + i}`))
    await nextTick()

    const trackEl = wrapper.get('.scrubber-track').element as HTMLElement
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 600 })
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 600 } as DOMRect)

    const baseSpans: Array<{ top: number; bottom: number }> = []
    let cursor = 0
    for (const h of heights) {
      baseSpans.push({ top: cursor, bottom: cursor + h })
      cursor += h + 14
    }
    const stubEls = wrapper.findAll('.block-stub').map((w) => w.element as HTMLElement)
    let scrollOffset = 0
    for (let i = 0; i < stubEls.length; ++i) {
      const base = baseSpans[i]!
      vi.spyOn(stubEls[i]!, 'getBoundingClientRect').mockImplementation(
        () => ({ top: base.top - scrollOffset, bottom: base.bottom - scrollOffset }) as DOMRect,
      )
    }

    const thumb = wrapper.get('.scrubber-thumb').element as HTMLElement
    const observedTops: number[] = []
    const observedHeights: string[] = []
    for (let offset = 0; offset <= 1200; offset += 30) {
      scrollOffset = offset
      scroller.scrollTop = offset
      setRowsHeight(2000)
      await nextTick()
      observedHeights.push(thumb.style.height)
      observedTops.push(Number.parseFloat(thumb.style.transform.replace('translateY(', '')))
    }

    // (600 / 120) / 80 * 600 = 37.5 -> rounded 38px throughout scrolling.
    expect(new Set(observedHeights)).toEqual(new Set(['38px']))
    for (let i = 1; i < observedTops.length; ++i) {
      expect(observedTops[i]!).toBeGreaterThanOrEqual(observedTops[i - 1]!)
    }
    expect(observedTops.at(-1)!).toBeGreaterThan(observedTops[0]!)
    wrapper.unmount()
  })

  it('reaches exact 0 at top and exact 1 at bottom in windowed mode', async () => {
    const { wrapper, session, seqMap, scroller, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 800,
      totalMessages: 100,
      loadedStart: 0,
      loadedEnd: 3,
      hasOlder: false,
      hasNewer: true,
      blocks: [],
    })
    await wrapper.setProps({ following: false })
    seqMap.set('m0', 0)
    seqMap.set('m1', 1)
    seqMap.set('m2', 2)
    session.blocks = [makeBlock('k0', 'm0'), makeBlock('k1', 'm1'), makeBlock('k2', 'm2')]
    await nextTick()

    const trackEl = wrapper.get('.scrubber-track').element as HTMLElement
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 400 })
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    const topStubs = wrapper.findAll('.block-stub').map((w) => w.element as HTMLElement)
    vi.spyOn(topStubs[0]!, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 120 } as DOMRect)
    vi.spyOn(topStubs[1]!, 'getBoundingClientRect').mockReturnValue({ top: 134, bottom: 254 } as DOMRect)
    vi.spyOn(topStubs[2]!, 'getBoundingClientRect').mockReturnValue({ top: 268, bottom: 500 } as DOMRect)
    setRowsHeight(800)
    await nextTick()

    const thumb = wrapper.get('.scrubber-thumb').element as HTMLElement
    expect(thumb.style.transform).toBe('translateY(0px)')

    // Window at the very bottom (seq = total - 1 flush with viewport bottom).
    session.loadedStart = 97
    session.loadedEnd = 100
    session.hasOlder = true
    session.hasNewer = false
    seqMap.clear()
    seqMap.set('m97', 97)
    seqMap.set('m98', 98)
    seqMap.set('m99', 99)
    session.blocks = [makeBlock('k97', 'm97'), makeBlock('k98', 'm98'), makeBlock('k99', 'm99')]
    await nextTick()
    await nextTick()
    const bottomStubs = wrapper.findAll('.block-stub').map((w) => w.element as HTMLElement)
    vi.spyOn(bottomStubs[0]!, 'getBoundingClientRect').mockReturnValue({ top: -200, bottom: -10 } as DOMRect)
    vi.spyOn(bottomStubs[1]!, 'getBoundingClientRect').mockReturnValue({ top: 4, bottom: 240 } as DOMRect)
    vi.spyOn(bottomStubs[2]!, 'getBoundingClientRect').mockReturnValue({ top: 254, bottom: 400 } as DOMRect)
    setRowsHeight(800)
    await nextTick()

    // thumbHeight = max(24, round(400 * (400/120)/100)) = 24px -> maxTop = 376px.
    expect(thumb.style.height).toBe('24px')
    expect(thumb.style.transform).toBe('translateY(376px)')
    wrapper.unmount()
  })

  it('freezes scrubber during stagger, head-trim DOM patch, and pending remote jumps', async () => {
    const seqMap = new Map<string, number>([
      ['m10', 10],
      ['m11', 11],
    ])
    let rowsHeight = 800
    let triggerMidPatchScroll = false
    let resolveJump!: () => void
    const session = shallowReactive({
      blocks: [makeBlock('k10', 'm10'), makeBlock('k11', 'm11')] as readonly Block[],
      activity: 'idle' as Activity,
      busy: false,
      generation: 1,
      totalMessages: 20,
      loadedStart: 10,
      loadedEnd: 12,
      hasOlder: true,
      moreBefore: true,
      hasNewer: true,
      loadingOlder: false,
      loadingNewer: false,
      jumping: false,
      olderError: '',
      newerError: '',
      seqOf: (id: string) => seqMap.get(id),
      pendingScrollSeq: undefined as number | undefined,
      consumePendingScrollSeq(): number | undefined {
        const seq = session.pendingScrollSeq
        session.pendingScrollSeq = undefined
        return seq
      },
      loadOlder: vi.fn(),
      loadNewer: vi.fn(),
      jumpToMessage: vi.fn(() => new Promise<void>((resolve) => (resolveJump = resolve))),
      jumpToLatest: vi.fn(),
    })
    const midPatch: {
      scrollerEl?: HTMLElement
      rowsObserver?: MockResizeObserver
      wrapperRef?: VueWrapper
    } = {}
    let midPatchEmissions = -1
    const wrapper = mount(ChatView, {
      props: { session: session as unknown as ChatSession, following: false },
      global: {
        plugins: [createAppI18n(['en'])],
        stubs: {
          BlockView: {
            props: ['block', 'fresh', 'leaving', 'fadeOnly'],
            setup() {
              onMounted(() => {
                if (
                  !triggerMidPatchScroll ||
                  !midPatch.wrapperRef ||
                  !midPatch.scrollerEl ||
                  !midPatch.rowsObserver
                ) {
                  return
                }
                midPatch.scrollerEl.scrollTop = 0
                midPatch.scrollerEl.dispatchEvent(new Event('scroll'))
                midPatch.rowsObserver.trigger([midPatch.wrapperRef.get('.rows').element])
                midPatchEmissions = midPatch.wrapperRef.emitted('bottomSeq')?.length ?? 0
              })
              return {}
            },
            template: '<div class="block-stub" :data-key="block.key" />',
          },
          OlderMessages: true,
        },
      },
    })
    midPatch.wrapperRef = wrapper
    const scrollerEl = wrapper.get('.scroller').element as HTMLElement
    midPatch.scrollerEl = scrollerEl
    const rowsEl = wrapper.get('.rows').element as HTMLElement
    const trackEl = wrapper.get('.scrubber-track').element as HTMLElement
    Object.defineProperty(rowsEl, 'offsetHeight', { configurable: true, get: () => rowsHeight })
    Object.defineProperty(scrollerEl, 'clientHeight', { configurable: true, get: () => 400 })
    Object.defineProperty(scrollerEl, 'scrollHeight', {
      configurable: true,
      get: () => rowsHeight + PAGE_PADDING,
    })
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 200 })
    const rowsObserver = MockResizeObserver.instances.find((observer) => observer.targets.has(rowsEl))!
    midPatch.rowsObserver = rowsObserver
    vi.spyOn(scrollerEl, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    for (const [index, el] of wrapper.findAll('.block-stub').entries()) {
      vi.spyOn(el.element, 'getBoundingClientRect').mockReturnValue({
        top: index * 200,
        bottom: (index + 1) * 200,
      } as DOMRect)
    }
    rowsObserver.trigger([rowsEl])
    await nextTick()

    const thumb = wrapper.get('.scrubber-thumb').element as HTMLElement
    const settledHeight = thumb.style.height
    const settledTransform = thumb.style.transform
    const settledEmissions = wrapper.emitted('bottomSeq')?.length ?? 0

    // 1. Metadata updating 1 frame before blocks must not alter rendered thumb or isFullyLoaded.
    session.loadedStart = 0
    session.loadedEnd = 20
    session.hasOlder = false
    session.hasNewer = false
    await nextTick()
    expect(thumb.style.height).toBe(settledHeight)
    expect(thumb.style.transform).toBe(settledTransform)

    // 2. Head-trimming freeze blocks mid-patch scroll/ResizeObserver jitter until nextTick settles.
    session.loadedStart = 11
    session.loadedEnd = 13
    session.hasOlder = true
    session.hasNewer = true
    seqMap.delete('m10')
    seqMap.set('m12', 12)
    triggerMidPatchScroll = true
    session.blocks = [makeBlock('k11', 'm11'), makeBlock('k12', 'm12')]
    await nextTick()
    expect(midPatchEmissions).toBe(settledEmissions)
    triggerMidPatchScroll = false

    // 3. Pending remote jump keeps scrubber frozen despite intermediate scroll/resize events.
    const beforeJumpHeight = thumb.style.height
    const beforeJumpTransform = thumb.style.transform
    const vm = wrapper.vm as unknown as { jumpToMessage(n: number): Promise<void> }
    const pendingJump = vm.jumpToMessage(2)
    const beforeJumpCount = wrapper.emitted('bottomSeq')?.length ?? 0
    scrollerEl.scrollTop = 100
    scrollerEl.dispatchEvent(new Event('scroll'))
    rowsHeight = 1600
    rowsObserver.trigger([rowsEl])
    expect(wrapper.emitted('bottomSeq')?.length ?? 0).toBe(beforeJumpCount)
    expect(thumb.style.height).toBe(beforeJumpHeight)
    expect(thumb.style.transform).toBe(beforeJumpTransform)

    resolveJump()
    await pendingJump
    await nextTick()

    const k11 = wrapper.get('.block-stub[data-key="k11"]').element as HTMLElement
    const k12 = wrapper.get('.block-stub[data-key="k12"]').element as HTMLElement
    vi.spyOn(k11, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 200 } as DOMRect)
    vi.spyOn(k12, 'getBoundingClientRect').mockReturnValue({ top: 350, bottom: 550 } as DOMRect)
    scrollerEl.dispatchEvent(new Event('scroll'))
    await nextTick()
    expect(wrapper.emitted('bottomSeq')?.length ?? 0).toBeGreaterThan(beforeJumpCount)
    expect(wrapper.emitted('bottomSeq')?.at(-1)).toEqual([13])
    expect(thumb.style.transform).not.toBe(beforeJumpTransform)
    wrapper.unmount()
  })

  it('does not auto-chain loadOlder after a page loads without further user scroll', async () => {
    const { wrapper, session, seqMap, scroller } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1200,
      totalMessages: 100,
      loadedStart: 50,
      loadedEnd: 53,
      hasOlder: true,
      hasNewer: false,
      blocks: [],
    })
    await wrapper.setProps({ following: false })
    seqMap.set('m50', 50)
    seqMap.set('m51', 51)
    seqMap.set('m52', 52)
    session.blocks = [makeBlock('k50', 'm50'), makeBlock('k51', 'm51'), makeBlock('k52', 'm52')]
    await nextTick()

    // Scroll down first, then scroll up near the top to trigger a single loadOlder.
    scroller.scrollTop = 600
    await wrapper.get('.scroller').trigger('scroll')
    expect(session.loadOlder).toHaveBeenCalledTimes(0)

    scroller.scrollTop = 0
    await wrapper.get('.scroller').trigger('scroll')
    expect(session.loadOlder).toHaveBeenCalledTimes(1)

    // Prepend a page and finish loadingOlder without user scrolling -> must not chain-load.
    session.loadingOlder = true
    await nextTick()
    seqMap.set('m49', 49)
    session.loadedStart = 49
    session.blocks = [
      makeBlock('k49', 'm49'),
      makeBlock('k50', 'm50'),
      makeBlock('k51', 'm51'),
      makeBlock('k52', 'm52'),
    ]
    session.loadingOlder = false
    await nextTick()
    await nextTick()
    // Programmatic scroll event at unchanged scrollTop must not trigger another loadOlder.
    await wrapper.get('.scroller').trigger('scroll')
    expect(session.loadOlder).toHaveBeenCalledTimes(1)

    // An explicit upward wheel gesture at scrollTop === 0 triggers the next page.
    await wrapper.get('.scroller').trigger('wheel', { deltaY: -120 })
    expect(session.loadOlder).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })

  it('syncs scroller.scrollTop live during pointermove when fully loaded and clears drag on lostpointercapture', async () => {
    const { wrapper, session, scroller, setRowsHeight } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1200,
      totalMessages: 10,
      loadedStart: 0,
      loadedEnd: 10,
      hasOlder: false,
      hasNewer: false,
    })
    setRowsHeight(1200)
    await nextTick()

    const trackEl = wrapper.get('.scrubber-track').element as HTMLElement
    Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => 400 })
    vi.spyOn(trackEl, 'getBoundingClientRect').mockReturnValue({
      top: 0,
      bottom: 400,
      height: 400,
      left: 0,
      right: 32,
      width: 32,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    })

    trackEl.dispatchEvent(new PointerEvent('pointerdown', { button: 0, pointerId: 4, clientY: 20 }))
    await nextTick()
    expect(wrapper.get('.scrubber-track').classes()).toContain('dragging')
    expect(session.jumpToMessage).not.toHaveBeenCalled()
    expect(scroller.scrollTop).toBe(0)

    // Move to the middle of the track -> scroller.scrollTop updates live with zero network calls.
    trackEl.dispatchEvent(new PointerEvent('pointermove', { pointerId: 4, clientY: 200 }))
    await nextTick()
    expect(session.jumpToMessage).not.toHaveBeenCalled()
    expect(scroller.scrollTop).toBeGreaterThan(0)
    expect(scroller.scrollTop).toBeLessThan(1200 + PAGE_PADDING - 400)

    // Matching lostpointercapture cleans up dragging state even without pointerup.
    trackEl.dispatchEvent(new PointerEvent('lostpointercapture', { pointerId: 4 }))
    await nextTick()
    expect(wrapper.get('.scrubber-track').classes()).not.toContain('dragging')
    expect(wrapper.find('.scrubber-tooltip').exists()).toBe(false)
    wrapper.unmount()
  })
})

describe('ChatView pendingScrollSeq target scroll', () => {
  const originalResizeObserver = globalThis.ResizeObserver

  beforeEach(() => {
    MockResizeObserver.instances = []
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver
  })

  afterEach(() => {
    vi.restoreAllMocks()
    globalThis.ResizeObserver = originalResizeObserver
  })

  it('consumes pendingScrollSeq on mount, disables following, and skips jumpToEnd', () => {
    const blocks = [makeBlock('k0', 'm0'), makeBlock('k1', 'm1')]
    const seqMap = new Map<string, number>([
      ['m0', 0],
      ['m1', 1],
    ])
    const session = shallowReactive({
      blocks: blocks as readonly Block[],
      activity: 'idle' as Activity,
      busy: false,
      generation: 1,
      totalMessages: 2,
      loadedStart: 0,
      loadedEnd: 2,
      hasOlder: false,
      moreBefore: false,
      hasNewer: false,
      loadingOlder: false,
      loadingNewer: false,
      jumping: false,
      olderError: '',
      newerError: '',
      pendingScrollSeq: 0 as number | undefined,
      seqOf: (id: string) => seqMap.get(id),
      consumePendingScrollSeq(): number | undefined {
        const seq = session.pendingScrollSeq
        session.pendingScrollSeq = undefined
        return seq
      },
      loadOlder: vi.fn(),
      loadNewer: vi.fn(),
      jumpToMessage: vi.fn(),
      jumpToLatest: vi.fn(),
    })
    const wrapper = mount(ChatView, {
      props: { session: session as unknown as ChatSession, following: true },
      global: {
        plugins: [createAppI18n(['en'])],
        stubs: {
          BlockView: {
            props: ['block', 'fresh', 'leaving', 'fadeOnly'],
            template: '<div class="block-stub" :data-key="block.key" />',
          },
          OlderMessages: true,
        },
      },
    })
    const scrollerEl = wrapper.get('.scroller').element as HTMLElement
    expect(session.pendingScrollSeq).toBeUndefined()
    expect(scrollerEl.scrollTop).toBe(0)
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([false])
    wrapper.unmount()
  })

  it('scrolls to in-window pendingScrollSeq without generation change and honors pendingScrollSeq on generation load', async () => {
    const blocks = [makeBlock('k0', 'm0'), makeBlock('k1', 'm1'), makeBlock('k2', 'm2')]
    const { wrapper, session, seqMap, scroller } = setupChatView({
      clientHeight: 400,
      rowsHeight: 1800,
      totalMessages: 3,
      loadedStart: 0,
      loadedEnd: 3,
      blocks,
    })
    seqMap.set('m0', 0)
    seqMap.set('m1', 1)
    seqMap.set('m2', 2)
    await wrapper.setProps({ following: true })
    scroller.scrollTop = 0
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue({ top: 0, bottom: 400 } as DOMRect)
    for (const [index, el] of wrapper.findAll('.block-stub').entries()) {
      vi.spyOn(el.element, 'getBoundingClientRect').mockReturnValue({
        top: index * 600,
        bottom: (index + 1) * 600,
      } as DOMRect)
    }

    // Generation load with pendingScrollSeq scrolls to target instead of jumping to end (1824).
    session.pendingScrollSeq = 0
    session.generation += 1
    session.blocks = [makeBlock('k0b', 'm0'), makeBlock('k1b', 'm1'), makeBlock('k2b', 'm2')]
    await nextTick()
    await nextTick()
    expect(session.pendingScrollSeq).toBeUndefined()
    expect(scroller.scrollTop).toBe(0)
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([false])

    // In-window jump without generation change scrolls to seq 2 and keeps following=false.
    for (const [index, el] of wrapper.findAll('.block-stub').entries()) {
      vi.spyOn(el.element, 'getBoundingClientRect').mockReturnValue({
        top: index * 600,
        bottom: (index + 1) * 600,
      } as DOMRect)
    }
    session.pendingScrollSeq = 2
    await nextTick()
    await nextTick()
    expect(session.pendingScrollSeq).toBeUndefined()
    expect(scroller.scrollTop).toBeGreaterThan(0)
    expect(scroller.scrollTop).toBeLessThan(1200)
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([false])
    wrapper.unmount()
  })

  it('keeps following false when scrollToSeq runs before scroller has measured clientHeight', async () => {
    const { wrapper, session, seqMap, scroller, setClientHeight } = setupChatView({
      clientHeight: 0,
      rowsHeight: 0,
      totalMessages: 2,
      loadedStart: 0,
      loadedEnd: 2,
      blocks: [makeBlock('k0', 'm0'), makeBlock('k1', 'm1')],
    })
    seqMap.set('m0', 0)
    seqMap.set('m1', 1)
    setClientHeight(0, false)
    session.pendingScrollSeq = 0
    await nextTick()
    await nextTick()
    expect(scroller.scrollTop).toBe(0)
    expect(wrapper.emitted('update:following')?.at(-1)).toEqual([false])
    wrapper.unmount()
  })
})
