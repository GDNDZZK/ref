import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import { preloadMathEngine } from '../markdown/math.ts'
import type { UserBlock as UserBlockModel } from '../model/blocks.ts'
import { chatSessionWith, info, snapshot, userMessage } from '../model/testMessages.ts'
import { RefError } from '../net/connection.ts'
import type { RefApi } from '../net/api.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useNoticesStore } from '../stores/notices.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import UserBlock from './UserBlock.vue'

function makeBlock(overrides: Partial<UserBlockModel> = {}): UserBlockModel {
  return {
    kind: 'user',
    key: 'm1:0',
    messageId: 'm1',
    streaming: false,
    stale: false,
    text: 'Check [Image 1] and [Image 2] please',
    source: 'human',
    senderId: undefined,
    senderName: undefined,
    peerMessageId: undefined,
    opensTurn: false,
    time: 0,
    copyable: true,
    images: [],
    ...overrides,
  }
}

function observeImages() {
  const observers = new Map<Element, (visible: boolean) => void>()
  class Observer {
    private readonly targets = new Set<Element>()
    private readonly callback: (entries: { target: Element; isIntersecting: boolean }[]) => void
    constructor(callback: Observer['callback']) {
      this.callback = callback
    }
    observe(target: Element): void {
      this.targets.add(target)
      observers.set(target, (isIntersecting) => this.callback([{ target, isIntersecting }]))
    }
    unobserve(target: Element): void {
      this.targets.delete(target)
      observers.delete(target)
    }
    disconnect(): void {
      for (const target of this.targets) this.unobserve(target)
    }
  }
  vi.stubGlobal('IntersectionObserver', Observer)
  return (target: Element) => observers.get(target)!
}

function imageStub() {
  const url = `${location.origin}/api/image/v1/${'b'.repeat(64)}`
  return {
    imageUrl: vi
      .fn<(id: string, retry: boolean, signal: AbortSignal) => Promise<string>>()
      .mockResolvedValue(url),
    storedImagesEnabled: true,
    storedImageBound: (imageId: string): boolean => Boolean(imageId),
    imageGeneration: 0,
    imageRevision: () => 0,
    storedUrl: () => url,
    storedError: () => undefined,
  }
}

function mountUserBlock(block: UserBlockModel, locale: 'en' | 'zh-CN' = 'en') {
  const pinia = createPinia()
  setActivePinia(pinia)
  const workspace = useWorkspaceStore(pinia)
  const notices = useNoticesStore(pinia)
  const wrapper = mount(UserBlock, {
    props: { block, fresh: false },
    global: { plugins: [pinia, createAppI18n([locale])] },
  })
  return { wrapper, workspace, notices }
}
describe('UserBlock', () => {
  beforeAll(async () => {
    await preloadMathEngine()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('highlights [Image N] tokens with .image-token span and preserves plain text without v-html', () => {
    const wrapper = mount(UserBlock, {
      props: {
        block: makeBlock({
          text: 'Compare [Image 1] with [Image 2], ignore [image 3] and [Image ] <tag>',
        }),
        fresh: false,
      },
      global: { plugins: [createPinia(), createAppI18n(['en'])] },
    })

    const textEl = wrapper.get('.text')
    const tokens = textEl.findAll('span.image-token')
    expect(tokens.map((token) => token.text())).toEqual(['[Image 1]', '[Image 2]'])
    expect(textEl.text()).toBe('Compare [Image 1] with [Image 2], ignore [image 3] and [Image ] <tag>')
    expect(textEl.find('tag').exists()).toBe(false)

    // Verify font-color-only styling (no background property in .image-token rule).
    const source = readFileSync(resolve(process.cwd(), 'src/components/UserBlock.vue'), 'utf8')
    expect(source).toMatch(/\.image-token\s*\{\s*color:\s*var\(--accent-text\);\s*\}/)
  })
  it('keeps shell user blocks using markdown prose rendering', () => {
    const wrapper = mount(UserBlock, {
      props: {
        block: makeBlock({ source: 'shell', text: '`echo [Image 1]`' }),
        fresh: false,
      },
      global: { plugins: [createPinia(), createAppI18n(['en'])] },
    })

    expect(wrapper.find('.text.shell.prose').exists()).toBe(true)
    expect(wrapper.find('.image-token').exists()).toBe(false)
  })
  it('strips the peer envelope and preserves rich content on expand', async (): Promise<void> => {
    const ts = '  const answer = 42\n\n\tconsole.log(answer)'
    const tree = [
      `├── integration/plans/rc12-nowrap.md    ${'中文目录说明'.repeat(12)}末字`,
      '│   └──\t子项',
      '',
      '└── 结束',
    ].join('\n')
    const rawText = [
      '[Message from session "worker-1" (id ses_peer)]',
      'Summary **ready** with [docs](https://example.invalid/doc) and $x^2$:',
      '',
      '$$y = a + b$$',
      '',
      '| col | val |',
      '| --- | --- |',
      '| k | 1 |',
      '',
      '```ts',
      ts,
      '```',
      '',
      '~~~text',
      tree,
      '~~~',
      '',
      '```mermaid',
      'flowchart TD',
      '  A[Start] --> B[End]',
      '```',
      '[Reply with send_message to "ses_peer" if a reply is needed.]',
    ].join('\n')

    const { wrapper } = mountUserBlock(
      makeBlock({
        key: 'peer-1:user',
        messageId: 'peer-1',
        source: 'peer',
        senderId: 'ses_peer',
        senderName: 'worker-1',
        text: rawText,
      }),
    )

    expect(wrapper.find('.session-header').text()).toContain('message from "worker-1"')
    expect(wrapper.find('.session-body.open').exists()).toBe(false)
    expect(wrapper.find('.rich-content').exists()).toBe(false)
    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('false')

    await wrapper.get('button.fold-toggle').trigger('click')

    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('true')
    expect(wrapper.find('.session-body.open').exists()).toBe(true)
    expect(wrapper.find('.rich-content').exists()).toBe(true)
    expect(wrapper.text()).not.toContain('[Message from session')
    expect(wrapper.text()).not.toContain('[Reply with send_message')
    expect(wrapper.find('strong').text()).toBe('ready')
    expect(wrapper.find('a[href="https://example.invalid/doc"]').attributes('title')).toBe(
      'https://example.invalid/doc',
    )
    expect(wrapper.find('table').exists()).toBe(true)
    expect(wrapper.find('img.math-inline-svg').exists()).toBe(true)
    expect(wrapper.find('img.math-block-svg').exists()).toBe(true)
    const cards = wrapper.findAll('.code')
    expect(cards.map((card) => card.get('.language').text())).toEqual(['ts', 'text'])
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined)
    vi.stubGlobal('navigator', { clipboard: { writeText } })
    for (const [index, source] of [ts, tree].entries()) {
      const card = cards[index]!
      expect(card.get('pre.source').element.textContent).toBe(source)
      await card.get('.header button').trigger('click')
      expect(writeText).toHaveBeenNthCalledWith(index + 1, source)
    }
    expect(wrapper.find('.mermaid-block img.diagram').exists()).toBe(true)

    await wrapper.get('.session-header').trigger('click')
    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('false')
    expect(wrapper.find('.session-body.open').exists()).toBe(false)
    wrapper.unmount()
  })

  it('folds spawn messages by default, strips envelope on expand, and jumps to sender session without toggling fold', async () => {
    const rawText = [
      '[Session created by "main" (id ses_main)]',
      'Investigate **issue**.',
      '[When you finish or get blocked, report the result to "main" with send_message (to: "ses_main").]',
    ].join('\n')

    const { wrapper, workspace } = mountUserBlock(
      makeBlock({
        key: 'spawn-1:user',
        messageId: 'spawn-1',
        source: 'spawn',
        senderId: 'ses_main',
        senderName: 'main',
        text: rawText,
      }),
    )
    workspace.onFrame({ kind: 'sessions', sessions: [info({ id: 'ses_main', name: 'main', title: '' })] })
    await wrapper.vm.$nextTick()
    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)

    expect(wrapper.find('.session-header').text()).toContain('created by "main"')
    expect(wrapper.find('.rich-content').exists()).toBe(false)

    await wrapper.get('button.sender-link').trigger('click')
    expect(openSpy).toHaveBeenCalledTimes(1)
    expect(openSpy).toHaveBeenCalledWith('ses_main')
    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('false')
    expect(wrapper.find('.rich-content').exists()).toBe(false)

    await wrapper.get('button.fold-toggle').trigger('click')
    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('true')
    expect(wrapper.text()).toContain('Investigate issue.')
    expect(wrapper.text()).not.toContain('[Session created by')
    expect(wrapper.text()).not.toContain('[When you finish or get blocked')
    wrapper.unmount()
  })

  it('passes toolMatch target when jumping from peer or spawn messages and disables link for deleted senders', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const workspace = useWorkspaceStore(pinia)
    workspace.onFrame({ kind: 'sessions', sessions: [info({ id: 'ses_peer', name: 'worker-1' })] })
    workspace.history = [info({ id: 'ses_main', name: 'main', live: false })]
    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)

    const peerWrapper = mount(UserBlock, {
      props: {
        block: makeBlock({
          source: 'peer',
          senderId: 'ses_peer',
          senderName: 'worker-1',
          peerMessageId: 'msg_peer_7',
          text: 'reply',
        }),
        fresh: false,
      },
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    await peerWrapper.get('button.sender-link').trigger('click')
    expect(openSpy).toHaveBeenLastCalledWith('ses_peer', {
      toolMatch: { kind: 'peer_msg', needle: 'msg_peer_7' },
    })
    peerWrapper.unmount()

    const spawnWrapper = mount(UserBlock, {
      props: {
        block: makeBlock({
          source: 'spawn',
          senderId: 'ses_main',
          senderName: 'main',
          text: 'task',
        }),
        fresh: false,
      },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: { id: 'ses_child' } },
      },
    })
    await spawnWrapper.get('button.sender-link').trigger('click')
    expect(openSpy).toHaveBeenLastCalledWith('ses_main', {
      toolMatch: { kind: 'spawn_child', needle: 'ses_child' },
    })
    spawnWrapper.unmount()

    const deletedWrapper = mount(UserBlock, {
      props: {
        block: makeBlock({
          source: 'peer',
          senderId: 'ses_deleted',
          senderName: 'ghost',
          peerMessageId: 'msg_gone',
          text: 'hi',
        }),
        fresh: false,
      },
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    expect(deletedWrapper.find('button.sender-link').exists()).toBe(false)
    expect(deletedWrapper.find('.sender-label').text()).toContain('message from "ghost"')
    deletedWrapper.unmount()
  })

  it('renders plain sender label when senderId is absent', () => {
    const { wrapper } = mountUserBlock(
      makeBlock({
        source: 'peer',
        senderId: undefined,
        senderName: 'other',
        text: 'hello',
      }),
    )
    expect(wrapper.find('button.sender-link').exists()).toBe(false)
    expect(wrapper.find('.sender-label').text()).toContain('message from "other"')
    wrapper.unmount()
  })

  it.each([
    ['image_bridge_required', 'ref-web'],
    ['attachment_missing', 'Image missing'],
    ['attachment_damaged', 'Image damaged'],
  ] as const)('retries %s without affecting siblings or accepting old node errors', async (code, text) => {
    const observe = observeImages()
    const first = `${location.origin}/api/image/v1/${'b'.repeat(64)}`
    const second = `${location.origin}/api/image/v1/${'c'.repeat(64)}`
    const third = `${location.origin}/api/image/v1/${'e'.repeat(64)}`
    const sibling = `${location.origin}/api/image/v1/${'d'.repeat(64)}`
    const link = { mime: 'image/png', size: 120 }
    const getImage = vi
      .fn()
      .mockRejectedValueOnce(new RefError('hidden', code))
      .mockResolvedValueOnce({ ...link, url: sibling })
      .mockResolvedValueOnce({ ...link, url: first })
      .mockResolvedValueOnce({ ...link, url: second })
      .mockResolvedValueOnce({ ...link, url: third })
    const image = { id: 'm1:1:0', name: 'a.png', mime: link.mime, size: link.size }
    const other = { ...image, id: 'm1:2:0', name: 'b.png' }
    const user = userMessage('m1', 'attached')
    user.parts.push({ type: 'image', ...image, data: '' })
    user.parts.push({ type: 'image', ...other, data: '' })
    const session = chatSessionWith({ getImage, attach: vi.fn().mockResolvedValue(snapshot([user])) })
    await session.attach(true)
    const wrapper = mount(UserBlock, {
      props: { block: makeBlock({ images: [image, other] }), fresh: false },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
      },
    })
    try {
      const thumbs = wrapper.findAll('button.thumb')
      const thumb = thumbs[0]!
      for (const item of thumbs) observe(item.element)(true)
      await flushPromises()
      expect(thumb.text()).toContain(text)
      expect(thumbs[1]!.get('img').attributes('src')).toBe(sibling)
      expect(wrapper.get('.text').text()).toBe('Check [Image 1] and [Image 2] please')
      expect(getImage).toHaveBeenCalledTimes(2)
      expect(getImage).toHaveBeenNthCalledWith(1, 'ses_1', image.id, false)
      expect(getImage).toHaveBeenNthCalledWith(2, 'ses_1', other.id, false)
      expect(thumb.text()).not.toContain('hidden')
      expect(thumb.attributes('aria-disabled')).toBe('false')
      expect(thumb.attributes('tabindex')).toBe('0')
      await thumb.trigger('click')
      await flushPromises()
      const old = thumb.get('img')
      expect(old.attributes('src')).toBe(first)
      await old.trigger('error')
      await flushPromises()
      // First img error silently auto-retries once with web_retry.
      expect(getImage).toHaveBeenCalledTimes(4)
      expect(getImage).toHaveBeenLastCalledWith('ses_1', image.id, true)
      const retried = thumb.get('img')
      expect(retried.attributes('src')).toBe(second)
      // Second img error stops auto-retrying and surfaces the manual Retry button.
      await retried.trigger('error')
      await flushPromises()
      expect(thumb.text()).toContain('Retry')
      expect(thumb.find('img').exists()).toBe(false)
      expect(thumb.text()).toContain('Image unavailable')
      expect(getImage).toHaveBeenCalledTimes(4)
      await thumb.trigger('click')
      await flushPromises()
      expect(getImage).toHaveBeenLastCalledWith('ses_1', image.id, true)
      old.element.dispatchEvent(new Event('error'))
      await nextTick()
      expect(thumb.get('img').attributes('src')).toBe(third)
      expect(thumbs[1]!.get('img').attributes('src')).toBe(sibling)
      expect(getImage).toHaveBeenCalledTimes(5)
    } finally {
      wrapper.unmount()
      session.dispose()
    }
  })

  it.each([true, false])(
    'releases a revoked standalone selection and ignores stale intersections (initially visible: %s)',
    async (visible: boolean): Promise<void> => {
      const observe = observeImages()
      const message = userMessage('u', 'attached')
      const id = 'u:1:0'
      const url = `${location.origin}/api/image/v1/${'b'.repeat(64)}`
      const image = { id, name: null, mime: 'image/png', size: 3 }
      message.parts.push({ ...image, type: 'image', data: '' })
      const getImage = vi.fn().mockResolvedValue({ ...image, url })
      const session = chatSessionWith({ getImage, attach: vi.fn().mockResolvedValue(snapshot([message])) })
      const load = vi.spyOn(session, 'imageUrl')
      try {
        await session.attach(true)
        const block = session.blocks.find((entry) => entry.kind === 'user')
        if (!block || block.kind !== 'user' || block.images[0]?.id !== id)
          throw new Error('missing user block')
        // Deliberately retain this snapshot prop even after the transcript has moved on.
        const wrapper = mount(UserBlock, {
          props: { block, fresh: false },
          attachTo: document.body,
          global: {
            plugins: [createPinia(), createAppI18n(['en'])],
            provide: { [chatSessionKey as symbol]: session },
          },
        })
        const root: Element = wrapper.element
        const button = root.querySelector<HTMLButtonElement>('button.thumb')
        let enter!: (shown: boolean) => void
        try {
          if (!button) throw new Error('missing thumbnail')
          enter = observe(button)
          expect(typeof enter === 'function').toBe(true)
          let old: HTMLImageElement | null = null
          if (visible) {
            enter(true)
            await flushPromises()
            old = button.querySelector('img')
            expect(old?.src === url).toBe(true)
            button.click()
            await flushPromises()
            expect(document.querySelector<HTMLImageElement>('.scrim img')?.src === url).toBe(true)
          }
          const views = visible ? 2 : 0
          const sends = visible ? 1 : 0
          expect(load.mock.calls.length).toBe(views)
          const signals = load.mock.calls.map(([, , signal]) => signal)
          expect(new Set(signals).size).toBe(views)
          expect(signals.every((signal) => signal?.aborted === false)).toBe(true)
          expect(getImage.mock.calls.length).toBe(sends)
          session.applyEvent({
            type: 'reset',
            messages: [],
            start_seq: 0,
            total_messages: 0,
            more_before: false,
          })
          await flushPromises()
          const revoked = () => {
            expect(button.isConnected && session.seqOf('u') === undefined).toBe(true)
            expect(load.mock.calls.length).toBe(views)
            expect(getImage.mock.calls.length).toBe(sends)
            expect(signals.every((signal) => signal?.aborted)).toBe(true)
            expect(document.querySelector('.scrim') === null).toBe(true)
            expect(button.querySelector('img, .failed') === null).toBe(true)
            expect(session.storedError(id) === undefined).toBe(true)
          }
          revoked()
          old?.dispatchEvent(new Event('error'))
          await nextTick()
          revoked()
          if (visible) enter(false)
          enter(true)
          await flushPromises()
          revoked()
          button.click()
          await flushPromises()
          revoked()
          // A queued-only binding permits a model load, never a stale history viewer.
          session.applyEvent({ type: 'queue', messages: [message] })
          await flushPromises()
          enter(false)
          enter(true)
          await flushPromises()
          revoked()
          expect((await session.imageUrl(id)) === url).toBe(true)
          await nextTick()
          expect(button.querySelector('img') === null).toBe(true)
        } finally {
          wrapper.unmount()
        }
        const count = load.mock.calls.length
        enter(true)
        await flushPromises()
        expect(load.mock.calls.length).toBe(count)
      } finally {
        load.mockRestore()
        session.dispose()
      }
    },
  )

  it('pages a standalone lightbox independently of the thumbnail viewers', async () => {
    const observe = observeImages()
    const session = imageStub()
    const images = ['first', 'second'].map((id) => ({ id, name: id, mime: 'image/png', size: 3 }))
    const wrapper = mount(UserBlock, {
      props: { block: makeBlock({ images }), fresh: false },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
      },
    })
    try {
      const thumbs = wrapper.findAll('button.thumb')
      const opener = thumbs[0]!.element as HTMLButtonElement
      observe(opener)(true)
      await flushPromises()
      opener.focus()
      opener.click()
      await flushPromises()
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }))
      await flushPromises()
      const calls = session.imageUrl.mock.calls
      expect(calls.map(([id]) => id)).toEqual(['first', 'first', 'second'])
      expect(calls[0]![2].aborted).toBe(false)
      expect(calls[1]![2].aborted).toBe(true)
      expect(calls[2]![2].aborted).toBe(false)
      expect(thumbs[1]!.find('img').exists()).toBe(false)
      expect(document.querySelector('.scrim img')?.getAttribute('alt')).toContain('second')
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await flushPromises()
      expect(calls[2]![2].aborted).toBe(true)
      expect(calls[0]![2].aborted).toBe(false)
      expect(document.activeElement).toBe(opener)
    } finally {
      wrapper.unmount()
    }
  })

  it('keeps ImageThumbs inside folded content for session messages and outside for human messages', async () => {
    const observe = observeImages()
    const session = imageStub()
    const { imageUrl } = session
    const sessionMount = (block: UserBlockModel) => {
      const pinia = createPinia()
      setActivePinia(pinia)
      return mount(UserBlock, {
        props: { block, fresh: false },
        global: {
          plugins: [pinia, createAppI18n(['en'])],
          provide: { [chatSessionKey as symbol]: session },
        },
      })
    }

    const peerWrapper = sessionMount(
      makeBlock({
        source: 'peer',
        senderId: 'ses_peer',
        senderName: 'worker-1',
        text: 'Check attached image',
        images: [{ id: 'img_peer', name: 'peer.png', mime: 'image/png', size: 120 }],
      }),
    )
    expect(peerWrapper.find('.thumbs').exists()).toBe(false)
    expect(imageUrl).not.toHaveBeenCalled()
    await peerWrapper.get('button.fold-toggle').trigger('click')
    expect(peerWrapper.find('.session-content .thumbs').exists()).toBe(true)
    const peer = peerWrapper.get('button.thumb').element
    const oldObserver = observe(peer)
    expect(imageUrl).not.toHaveBeenCalled()
    oldObserver(true)
    await flushPromises()
    expect(imageUrl).toHaveBeenCalledWith('img_peer', false, expect.any(AbortSignal))
    const signal = imageUrl.mock.calls[0]![2]
    await peerWrapper.get('button.fold-toggle').trigger('click')
    expect(signal.aborted).toBe(true)
    expect(peer.querySelector('img')).toBeNull()
    await peerWrapper.get('button.fold-toggle').trigger('click')
    oldObserver(true)
    expect(imageUrl).toHaveBeenCalledOnce()
    observe(peer)(true)
    await flushPromises()
    expect(imageUrl).toHaveBeenCalledTimes(2)
    expect(peer.querySelector('img')).not.toBeNull()
    peerWrapper.unmount()

    const humanWrapper = sessionMount(
      makeBlock({
        source: 'human',
        text: 'Human attached image',
        images: [{ id: 'img_human', name: 'human.png', mime: 'image/png', size: 240 }],
      }),
    )
    expect(humanWrapper.find('.thumbs').exists()).toBe(true)
    expect(humanWrapper.find('.bubble .thumbs').exists()).toBe(false)
    observe(humanWrapper.get('button.thumb').element)(true)
    expect(imageUrl).toHaveBeenCalledWith('img_human', false, expect.any(AbortSignal))
    humanWrapper.unmount()
  })

  it('resolves senders beyond the 200-entry history cache, avoids repeat RPC on null, and re-resolves on history_changed', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore(pinia)
    const workspace = useWorkspaceStore(pinia)
    connection.state = 'open'
    const resolveSessions = vi.fn().mockResolvedValueOnce({ ses_old_peer: 'ses_old_peer' })
    vi.spyOn(connection, 'getApi').mockReturnValue({
      resolveSessions,
      listHistory: vi.fn().mockResolvedValue([]),
      listHistoryPage: vi.fn().mockResolvedValue({ sessions: [], total: 0 }),
    } as unknown as RefApi)
    await workspace.refreshHistory()

    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
    const wrapper = mount(UserBlock, {
      props: {
        block: makeBlock({
          source: 'peer',
          senderId: 'ses_old_peer',
          senderName: 'old-worker',
          peerMessageId: 'msg_old_1',
          text: 'hello from old session',
        }),
        fresh: false,
      },
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })

    await vi.waitFor(() => expect(resolveSessions).toHaveBeenCalledTimes(1))
    expect(resolveSessions).toHaveBeenCalledWith(['ses_old_peer'])
    await nextTick()
    await wrapper.get('button.sender-link').trigger('click')
    expect(openSpy).toHaveBeenCalledWith('ses_old_peer', {
      toolMatch: { kind: 'peer_msg', needle: 'msg_old_1' },
    })

    // history_changed invalidates the cache and re-resolves; null miss disables link without looping.
    resolveSessions.mockResolvedValueOnce({ ses_old_peer: null })
    workspace.onFrame({ kind: 'history_changed' })
    await vi.waitFor(() => expect(resolveSessions).toHaveBeenCalledTimes(2))
    await nextTick()
    expect(wrapper.find('button.sender-link').exists()).toBe(false)
    expect(wrapper.find('.sender-label').exists()).toBe(true)
    await Promise.resolve()
    await nextTick()
    expect(resolveSessions).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })

  it('makes only the quoted session name clickable and toggles fold on prefix/suffix/icon clicks', async () => {
    const { wrapper, workspace } = mountUserBlock(
      makeBlock({
        source: 'peer',
        senderId: 'ses_peer',
        senderName: 'worker-1',
        text: 'hello',
      }),
      'en',
    )
    workspace.onFrame({ kind: 'sessions', sessions: [info({ id: 'ses_peer', name: 'worker-1', title: '' })] })
    await nextTick()
    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)

    const link = wrapper.get('button.sender-link')
    expect(link.text()).toBe('worker-1')
    expect(link.attributes('title')).toBe('Jump to source session')
    expect(wrapper.get('.sender-label').text()).toBe('message from "worker-1"')
    expect(wrapper.findAll('.sender-affix').map((el) => el.text())).toEqual(['message from "', '"'])

    // Clicking prefix/suffix/icon toggles fold without jumping to source session.
    await wrapper.findAll('.sender-affix')[0]!.trigger('click')
    expect(openSpy).not.toHaveBeenCalled()
    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('true')
    await wrapper.get('.sender-icon').trigger('click')
    expect(openSpy).not.toHaveBeenCalled()
    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('false')

    // Clicking the quoted session name jumps without toggling fold.
    await link.trigger('click')
    expect(openSpy).toHaveBeenCalledTimes(1)
    expect(openSpy).toHaveBeenCalledWith('ses_peer')
    expect(wrapper.get('button.fold-toggle').attributes('aria-expanded')).toBe('false')
    wrapper.unmount()

    // Chinese word order ("来自“{name}”的消息" / "由“{name}”创建") also keeps only {name} clickable with no extra whitespace.
    const zhPeer = mountUserBlock(
      makeBlock({
        source: 'peer',
        senderId: 'ses_peer',
        senderName: 'worker-1',
        text: 'hi',
      }),
      'zh-CN',
    )
    zhPeer.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_peer', name: 'worker-1', title: '' })],
    })
    await nextTick()
    expect(zhPeer.wrapper.get('button.sender-link').text()).toBe('worker-1')
    expect(zhPeer.wrapper.get('button.sender-link').attributes('title')).toBe('跳转到源会话')
    expect(zhPeer.wrapper.get('.sender-label').text()).toBe('来自“worker-1”的消息')
    expect(zhPeer.wrapper.findAll('.sender-affix').map((el) => el.text())).toEqual(['来自“', '”的消息'])
    zhPeer.wrapper.unmount()

    const zhSpawn = mountUserBlock(
      makeBlock({
        source: 'spawn',
        senderId: 'ses_main',
        senderName: 'main',
        text: 'task',
      }),
      'zh-CN',
    )
    zhSpawn.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_main', name: 'main', title: '' })],
    })
    await nextTick()
    expect(zhSpawn.wrapper.get('button.sender-link').text()).toBe('main')
    expect(zhSpawn.wrapper.get('.sender-label').text()).toBe('由“main”创建')
    expect(zhSpawn.wrapper.findAll('.sender-affix').map((el) => el.text())).toEqual(['由“', '”创建'])
    zhSpawn.wrapper.unmount()
  })

  it('syncs peer and spawn labels with sessionLabel and updates on info events', async () => {
    const { wrapper, workspace } = mountUserBlock(
      makeBlock({
        source: 'peer',
        senderId: 'ses_peer',
        senderName: 'worker-1',
        text: 'hello',
      }),
      'zh-CN',
    )
    // Not in live/history yet -> falls back to snapshot senderName.
    expect(wrapper.get('.sender-label').text()).toBe('来自“worker-1”的消息')

    // Present in history with title -> shows history title.
    workspace.history = [info({ id: 'ses_peer', name: 'worker-1', title: '历史标题', live: false })]
    await nextTick()
    expect(wrapper.get('button.sender-link').text()).toBe('历史标题')
    expect(wrapper.get('.sender-label').text()).toBe('来自“历史标题”的消息')

    // Present in live with title -> overrides history title.
    const livePeer = info({ id: 'ses_peer', name: 'worker-1', title: '初始标题' })
    workspace.onFrame({ kind: 'sessions', sessions: [livePeer] })
    await nextTick()
    expect(wrapper.get('button.sender-link').text()).toBe('初始标题')

    // SessionEvent::Info title update -> refreshes reactively.
    workspace.onFrame({
      kind: 'event',
      session_id: 'ses_peer',
      event: { type: 'info', info: { ...livePeer, title: '新标题' } },
    })
    await nextTick()
    expect(wrapper.get('button.sender-link').text()).toBe('新标题')
    wrapper.unmount()

    // Spawn without senderId resolves by senderName when unique.
    const spawnNoId = mountUserBlock(
      makeBlock({
        source: 'spawn',
        senderId: undefined,
        senderName: 'main',
        text: 'task',
      }),
      'zh-CN',
    )
    spawnNoId.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_main', name: 'main', title: '主会话' })],
    })
    await nextTick()
    expect(spawnNoId.wrapper.get('.sender-label').text()).toBe('由“主会话”创建')
    spawnNoId.wrapper.unmount()

    // Deleted senderId does not hijack another live session that reused the same name.
    const deletedReused = mountUserBlock(
      makeBlock({
        source: 'peer',
        senderId: 'ses_deleted',
        senderName: 'worker-1',
        text: 'old message',
      }),
      'zh-CN',
    )
    deletedReused.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_other', name: 'worker-1', title: '另一个会话' })],
    })
    await nextTick()
    expect(deletedReused.wrapper.get('.sender-label').text()).toBe('来自“worker-1”的消息')
    expect(deletedReused.wrapper.find('button.sender-link').exists()).toBe(false)
    deletedReused.wrapper.unmount()
  })

  it('renders goal injection hint collapsed by default without polluting user message text', async () => {
    const observe = observeImages()
    const session = imageStub()
    const { imageUrl } = session
    const pinia = createPinia()
    setActivePinia(pinia)
    const goalText = [
      '<session_goal>',
      '<text>',
      'Keep **parser** panic-free',
      '</text>',
      '<file path="/repo/docs/spec.md">',
      '- Preserve exact API',
      '</file>',
      '<file path="/repo/big.md" omitted="too_large" bytes="81920">',
      'File is too large to inline.',
      '</file>',
      '<file path="/repo/empty.md">',
      '</file>',
      '</session_goal>',
    ].join('\n')
    const wrapper = mount(UserBlock, {
      props: {
        block: makeBlock({
          key: 'm1:user',
          text: 'Fix the failing test',
          goalContext: {
            text: goalText,
            images: [{ id: 'm1:g:0', name: null, mime: 'image/png', size: 128 }],
          },
        }),
        fresh: false,
      },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
      },
    })

    // Original message text is untouched and hint sits below .bubble, collapsed by default.
    expect(wrapper.get('.text').text()).toBe('Fix the failing test')
    const bubbleEl = wrapper.get('.bubble').element
    const hintEl = wrapper.get('.goal-hint').element
    expect(bubbleEl.compareDocumentPosition(hintEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    const toggle = wrapper.get('button.goal-toggle')
    expect(toggle.attributes('aria-expanded')).toBe('false')
    expect(toggle.text()).toContain('Goal injected')
    expect(toggle.text()).toContain('· 1 image')
    expect(toggle.text()).not.toContain('image(s)')
    expect(wrapper.find('.goal-text').exists()).toBe(false)
    expect(wrapper.find('.goal-content .thumbs').exists()).toBe(false)
    expect(imageUrl).not.toHaveBeenCalled()

    // Expanding renders Markdown text, structured file headers/bodies, and fetches the goal image stub.
    await toggle.trigger('click')
    expect(toggle.attributes('aria-expanded')).toBe('true')
    expect(wrapper.find('.goal-text strong').text()).toBe('parser')
    expect(wrapper.get('.goal-text').text()).toContain('Keep parser panic-free')
    expect(wrapper.text()).not.toContain('<session_goal>')
    expect(wrapper.text()).not.toContain('<file ')
    const fileSections = wrapper.findAll('.goal-file')
    expect(fileSections).toHaveLength(3)
    const [specFile, bigFile, emptyFile] = fileSections
    expect(specFile?.get('.goal-file-path').text()).toBe('/repo/docs/spec.md')
    const specToggle = specFile?.get('button.goal-file-toggle')
    expect(specToggle?.attributes('aria-expanded')).toBe('false')
    expect(specFile?.find('.rich-content').exists()).toBe(false)
    expect(specFile?.find('.goal-file-body.open').exists()).toBe(false)

    expect(bigFile?.get('.goal-file-path').text()).toBe('/repo/big.md')
    expect(bigFile?.get('.goal-file-badge').text()).toBe('too large')
    expect(bigFile?.get('.goal-file-bytes').text()).toBe('80.0 KB')
    const bigToggle = bigFile?.get('button.goal-file-toggle')
    expect(bigToggle?.attributes('aria-expanded')).toBe('false')
    expect(bigFile?.find('.rich-content').exists()).toBe(false)
    expect(bigFile?.find('.goal-file-body.open').exists()).toBe(false)

    expect(emptyFile?.get('.goal-file-path').text()).toBe('/repo/empty.md')
    expect(emptyFile?.find('div.goal-file-header').exists()).toBe(true)
    expect(emptyFile?.find('button').exists()).toBe(false)
    expect(emptyFile?.find('.goal-file-chevron').exists()).toBe(false)
    expect(emptyFile?.find('.rich-content').exists()).toBe(false)

    expect(wrapper.find('.goal-content .thumbs').exists()).toBe(true)
    expect(imageUrl).not.toHaveBeenCalled()
    observe(wrapper.get('.goal-content button.thumb').element)(true)
    expect(imageUrl).toHaveBeenCalledWith('m1:g:0', false, expect.any(AbortSignal))

    // Clicking a foldable file header lazily mounts its body; re-collapsing keeps it mounted for animation.
    await specToggle?.trigger('click')
    expect(specToggle?.attributes('aria-expanded')).toBe('true')
    expect(specFile?.find('.goal-file-body.open').exists()).toBe(true)
    expect(specFile?.get('.rich-content li').text()).toBe('Preserve exact API')
    await specToggle?.trigger('click')
    expect(specToggle?.attributes('aria-expanded')).toBe('false')
    expect(specFile?.find('.goal-file-body.open').exists()).toBe(false)
    expect(specFile?.find('.rich-content').exists()).toBe(true)

    // Omitted file entries also expand on click to show the server explanation.
    await bigToggle?.trigger('click')
    expect(bigToggle?.attributes('aria-expanded')).toBe('true')
    expect(bigFile?.get('.rich-content').text()).toContain('File is too large to inline.')

    const signal = imageUrl.mock.calls[0]![2]
    await toggle.trigger('click')
    expect(signal.aborted).toBe(true)
    expect(wrapper.find('.goal-content button.thumb img').exists()).toBe(false)
    await toggle.trigger('click')
    expect(imageUrl).toHaveBeenCalledOnce()
    observe(wrapper.get('.goal-content button.thumb').element)(true)
    expect(imageUrl).toHaveBeenCalledTimes(2)

    // Re-expand file 0, then verify switching block key resets per-file expanded and mounted state.
    await specToggle?.trigger('click')
    expect(specToggle?.attributes('aria-expanded')).toBe('true')
    await wrapper.setProps({
      block: makeBlock({
        key: 'm1-reset:user',
        messageId: 'm1-reset',
        text: 'Fix the failing test',
        goalContext: { text: goalText, images: [] },
      }),
    })
    expect(wrapper.get('button.goal-toggle').attributes('aria-expanded')).toBe('false')
    await wrapper.get('button.goal-toggle').trigger('click')
    const resetFiles = wrapper.findAll('.goal-file')
    expect(resetFiles).toHaveLength(3)
    expect(resetFiles[0]?.get('button.goal-file-toggle').attributes('aria-expanded')).toBe('false')
    expect(resetFiles[0]?.find('.rich-content').exists()).toBe(false)
    expect(resetFiles[1]?.get('button.goal-file-toggle').attributes('aria-expanded')).toBe('false')
    expect(resetFiles[1]?.find('.rich-content').exists()).toBe(false)

    // Switching block key resets expanded state back to collapsed.
    await wrapper.setProps({
      block: makeBlock({
        key: 'm2:user',
        messageId: 'm2',
        text: 'Next prompt',
        goalContext: { text: '<session_goal>next</session_goal>', images: [] },
      }),
    })
    expect(wrapper.get('button.goal-toggle').attributes('aria-expanded')).toBe('false')
    wrapper.unmount()

    // Standalone mount without chatSession imageUrl shows image count fallback and zh-CN copy.
    const standalone = mountUserBlock(
      makeBlock({
        text: 'Standalone',
        goalContext: {
          text: '<session_goal>hi</session_goal>',
          images: [{ id: 'm3:g:0', name: null, mime: 'image/png', size: 64 }],
        },
      }),
      'zh-CN',
    )
    expect(standalone.wrapper.get('button.goal-toggle').text()).toContain('已注入目标')
    await standalone.wrapper.get('button.goal-toggle').trigger('click')
    expect(standalone.wrapper.get('.goal-images-fallback').text()).toContain('1 张图片')
    expect(standalone.wrapper.get('button.goal-toggle').text()).toContain('· 1 张图片')
    standalone.wrapper.unmount()
  })

  it('shows goal chip outside spawn message without header icon or embedded card', async () => {
    const observe = observeImages()
    const session = imageStub()
    const { imageUrl } = session
    const pinia = createPinia()
    setActivePinia(pinia)
    const wrapper = mount(UserBlock, {
      props: {
        block: makeBlock({
          key: 's1:user',
          messageId: 's1',
          source: 'spawn',
          senderName: 'main',
          text: 'Execute spawn task',
          goalContext: {
            text: [
              '<session_goal>',
              '<text>',
              'Keep **embedded** card aligned',
              '</text>',
              '<file path="/repo/spec.md">',
              '- Single card',
              '</file>',
              '</session_goal>',
            ].join('\n'),
            images: [{ id: 's1:g:0', name: null, mime: 'image/png', size: 128 }],
          },
        }),
        fresh: false,
      },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: session },
      },
    })

    // Collapsed spawn message: the chip sits outside the bubble like a human message's; no header
    // icon, no embedded card, and both the card and the body are lazy.
    expect(wrapper.find('.session-goal-icon').exists()).toBe(false)
    expect(wrapper.find('.bubble .goal-hint').exists()).toBe(false)
    const toggle = wrapper.get('button.goal-toggle')
    expect(toggle.text()).toContain('Goal injected')
    expect(toggle.text()).toContain('1 image')
    expect(wrapper.find('.goal-content').exists()).toBe(false)
    expect(wrapper.find('.session-content').exists()).toBe(false)
    expect(imageUrl).not.toHaveBeenCalled()

    // Expanding the chip opens the card outside the bubble; the message itself stays folded.
    await toggle.trigger('click')
    expect(wrapper.find('.session-content').exists()).toBe(false)
    const card = wrapper.get('.goal-content')
    expect(card.classes()).not.toContain('embedded')
    expect(card.find('.goal-header').exists()).toBe(false)
    expect(card.get('.goal-text strong').text()).toBe('embedded')
    expect(card.get('.goal-file-path').text()).toBe('/repo/spec.md')
    const fileToggle = card.get('button.goal-file-toggle')
    expect(fileToggle.attributes('aria-expanded')).toBe('false')
    expect(card.find('.goal-file .rich-content').exists()).toBe(false)
    await fileToggle.trigger('click')
    expect(fileToggle.attributes('aria-expanded')).toBe('true')
    expect(card.get('.goal-file .rich-content li').text()).toBe('Single card')
    expect(card.find('.thumbs').exists()).toBe(true)
    observe(card.get('button.thumb').element)(true)
    expect(imageUrl).toHaveBeenCalledWith('s1:g:0', false, expect.any(AbortSignal))

    // The chip stays below the bubble when the message unfolds, as for a human message.
    const bubbleEl = wrapper.get('.bubble').element
    const hintEl = wrapper.get('.goal-hint').element
    expect(hintEl.parentElement).toBe(wrapper.get('.user').element)
    expect(hintEl.compareDocumentPosition(bubbleEl) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy()
    await wrapper.get('.fold-toggle').trigger('click')
    expect(wrapper.find('.session-content > .rich-content').exists()).toBe(true)
    expect(wrapper.find('.bubble .goal-hint').exists()).toBe(false)
    expect(wrapper.get('.goal-text strong').text()).toBe('embedded')
    wrapper.unmount()
  })
})
