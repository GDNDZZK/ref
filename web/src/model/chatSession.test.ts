import { describe, expect, it, vi } from 'vitest'
import { computed, nextTick } from 'vue'
import type { RefApi } from '../net/api.ts'
import { RefError } from '../net/connection.ts'
import type { ImageLink } from '../net/imageGet.ts'
import type { Message, MessageLayoutMeta, Part, SessionEvent, SessionSnapshot } from '../proto/generated'
import { ChatSession } from './chatSession.ts'
import { markdownImageId } from './imagePreviews.ts'
import {
  assistantMessage,
  chatSessionWith,
  info,
  orderedSession,
  snapshot,
  textPart,
  toolPart,
  userMessage,
} from './testMessages.ts'
import { DEFAULT_MESSAGE_WINDOW_SIZE } from './transcript.ts'

const FRAME_WAIT_MS = 60 // the session shows changes on the next animation frame
const afterFrame = () => new Promise((resolve) => setTimeout(resolve, FRAME_WAIT_MS))

function link(object = 'a', size = 1024): ImageLink {
  return {
    url: `${location.origin}/api/image/v1/${object.repeat(64)}`,
    mime: 'image/png',
    size,
  }
}

function pictureMessage(mid: string, count = 1): Message {
  const message = userMessage(mid, 'pictures')
  for (let index = 1; index <= count; index++) {
    message.parts.push({
      type: 'image',
      name: null,
      id: `${mid}:${index}:0`,
      mime: 'image/png',
      data: '',
      size: 1024,
    })
  }
  return message
}

async function unbound(load: Promise<string>): Promise<boolean> {
  const [result] = await Promise.allSettled([load])
  return (
    result.status === 'rejected' &&
    result.reason instanceof RefError &&
    result.reason.code === 'preview_unbound'
  )
}

function setup(sessionInfo = info({ id: 'ses_1' })) {
  const api = {
    attach: vi.fn().mockResolvedValue(snapshot([userMessage('u1', 'hello')], { info: sessionInfo })),
    detach: vi.fn().mockResolvedValue(undefined),
  }
  const notify = vi.fn()
  const draftRestored = vi.fn()
  const session = new ChatSession(
    'ses_1',
    { api: () => api as unknown as RefApi, notify, draftRestored },
    sessionInfo,
  )
  return { api, notify, draftRestored, session }
}

function pendingLink() {
  let resolve!: (value: ImageLink) => void
  let reject!: (error: Error) => void
  const promise = new Promise<ImageLink>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

async function imageQueue() {
  const { api, session } = setup()
  const id = 'u:1:0'
  const size = 48 * 1024 * 1024
  const message = userMessage('u', 'pictures')
  message.parts.push({ type: 'image', name: null, id, mime: 'image/png', data: '', size })
  api.attach.mockImplementation((sid: string): Promise<SessionSnapshot> => {
    const extras = sid === 'other' ? ['second', 'tail'] : ['large', 'small']
    const messages = [message, ...extras.map((mid) => pictureMessage(mid))]
    return Promise.resolve(snapshot(messages, { info: info({ id: sid }) }))
  })
  const other = chatSessionWith(api, 'other')
  const one = pendingLink()
  const two = pendingLink()
  const request = vi.fn<(retry: boolean) => Promise<ImageLink>>()
  request.mockImplementation(() => Promise.resolve(link('b', size)))
  const getImage = vi.fn((sid: string, key: string, retry: boolean): Promise<ImageLink> => {
    if (sid === 'other' && key === id) return one.promise
    if (sid === 'other' && key === 'second:1:0') return two.promise
    if (sid === 'ses_1' && key === id) return request(retry)
    if (key === 'large:1:0') return Promise.resolve(link('c', size))
    return Promise.resolve(link('d'))
  })
  Object.assign(api, { getImage })
  await Promise.all([session.attach(true), other.attach(false)])
  const signals: AbortController[] = []
  function viewer() {
    const controller = new AbortController()
    signals.push(controller)
    return controller
  }
  const calls = () => getImage.mock.calls.filter(([sid]) => sid === 'ses_1')
  function occupy(both = true) {
    const first = other.imageUrl(id)
    const blocked = Promise.allSettled(both ? [first, other.imageUrl('second:1:0')] : [first])
    const slots = getImage.mock.calls.filter(([sid]) => sid === 'other').map(([, key]) => key)
    expect(slots).toEqual(both ? [id, 'second:1:0'] : [id])
    return async () => {
      // Drain through a FIFO successor while the other slot is still occupied.
      const tail = other.imageUrl('tail:1:0')
      expect(getImage).not.toHaveBeenCalledWith('other', 'tail:1:0', false)
      one.resolve(link('1'))
      await expect(tail).resolves.toBe(link('d').url)
      two.resolve(link('2'))
      expect((await blocked).every(({ status }) => status === 'fulfilled')).toBe(true)
      expect(other.storedUrl(id)).toBe(link('1').url)
      expect(other.storedError(id)).toBeUndefined()
    }
  }
  function dispose() {
    for (const signal of signals) signal.abort()
    session.dispose()
    other.dispose()
    one.resolve(link())
    two.resolve(link())
  }
  return { api, session, other, one, two, id, message, viewer, request, getImage, calls, occupy, dispose }
}

describe('ChatSession', () => {
  it('keeps approvals separate for equal image URLs across sessions', async () => {
    const queue = await imageQueue()
    const { session: a, other: b, one, two, id, request, getImage } = queue
    const shared = link()
    const late = pendingLink()
    try {
      request.mockResolvedValueOnce(shared)
      const first = a.imageUrl(id)
      const second = b.imageUrl(id)
      expect(getImage.mock.calls).toEqual([
        ['ses_1', id, false],
        ['other', id, false],
      ])
      expect((await first) === shared.url).toBe(true)
      expect(b.storedUrl(id)).toBeUndefined()
      one.resolve({ ...shared })
      expect((await second) === shared.url).toBe(true)

      a.storedFailed(id, shared.url, a.imageGeneration)
      expect(a.storedError(id)).toBe('preview_unavailable')
      expect(b.storedError(id)).toBeUndefined()
      expect((await b.imageUrl(id)) === shared.url).toBe(true)
      expect(getImage).toHaveBeenCalledTimes(2)

      const left = 'small:1:0'
      const right = 'second:1:0'
      const lateId = 'large:1:0'
      getImage.mockResolvedValueOnce({ ...shared })
      expect((await a.imageUrl(left)) === shared.url).toBe(true)
      const pending = b.imageUrl(right)
      getImage.mockReturnValueOnce(late.promise)
      const stale = Promise.allSettled([a.imageUrl(lateId)])
      expect(getImage.mock.calls.slice(2)).toEqual([
        ['ses_1', left, false],
        ['other', right, false],
        ['ses_1', lateId, false],
      ])

      a.invalidateStoredImages()
      expect(a.storedUrl(left)).toBeUndefined()
      expect(a.storedError(id)).toBeUndefined()
      expect(b.storedUrl(right)).toBeUndefined()
      two.resolve({ ...shared })
      expect((await pending) === shared.url).toBe(true)
      late.resolve(shared)
      expect((await stale)[0].status).toBe('rejected')
      expect(a.storedUrl(lateId)).toBeUndefined()
      expect(a.storedError(lateId)).toBeUndefined()
      expect(b.storedUrl(id) === shared.url).toBe(true)
      expect(b.storedUrl(right) === shared.url).toBe(true)
      expect(b.storedError(right)).toBeUndefined()
    } finally {
      late.resolve(shared)
      queue.dispose()
    }

    // Start B's first lookup only after A has cached the same public ID.
    const cold = await imageQueue()
    try {
      cold.request.mockResolvedValueOnce(shared)
      expect((await cold.session.imageUrl(cold.id)) === shared.url).toBe(true)
      expect(cold.session.storedUrl(cold.id) === shared.url).toBe(true)
      expect(cold.getImage.mock.calls).toEqual([['ses_1', cold.id, false]])
      expect(cold.other.storedUrl(cold.id)).toBeUndefined()

      const denied = unbound(cold.other.imageUrl(cold.id))
      expect(cold.getImage.mock.calls).toEqual([
        ['ses_1', cold.id, false],
        ['other', cold.id, false],
      ])
      expect(cold.other.storedUrl(cold.id)).toBeUndefined()
      cold.one.reject(new RefError('Unavailable', 'preview_unbound'))
      expect(await denied).toBe(true)
      expect(cold.other.storedUrl(cold.id)).toBeUndefined()
      expect(cold.other.storedError(cold.id)).toBe('preview_unbound')
      expect(cold.session.storedUrl(cold.id) === shared.url).toBe(true)
      expect(cold.session.storedError(cold.id)).toBeUndefined()
    } finally {
      cold.dispose()
    }
  })

  it('retains active images across cache hits and rejects overflow until a viewer leaves', async () => {
    const message = assistantMessage('m', [textPart('![](a) ![](b) ![](c)')], { time_end: 1 })
    const attach = vi.fn().mockResolvedValue(snapshot([message]))
    const getImage = vi.fn().mockResolvedValue(link('a', 17 * 1024 * 1024))
    const session = chatSessionWith({ getImage, attach })
    await session.attach(true)
    const load = (src: string, signal?: AbortSignal, retry = false) =>
      session.markdownImageUrl('m', 0, src, retry, signal)
    const first = new AbortController()
    const duplicate = new AbortController()
    const second = new AbortController()
    await load('a', first.signal)
    await load('a', duplicate.signal)
    first.abort()
    await load('b', second.signal)
    await expect(load('c')).rejects.toMatchObject({ code: 'preview_limit' })
    await expect(load('c')).rejects.toMatchObject({ code: 'preview_limit' })
    expect(getImage).toHaveBeenCalledTimes(3)
    second.abort()
    await load('c', undefined, true)
    expect(session.previewUrl(markdownImageId('m', 0, 'a'))).toBeDefined()
    expect(session.previewUrl(markdownImageId('m', 0, 'b'))).toBeUndefined()
    expect(getImage).toHaveBeenCalledTimes(4)
    for (const src of ['a', 'b', 'c']) expect(session.imageRevision(markdownImageId('m', 0, src))).toBe(0)
    duplicate.abort()
    session.dispose()
  })

  it('keeps same-text positions but revokes their links on every part and message replacement', async () => {
    const mid = 'a:b'
    const part = textPart('![first](a) ![second](a)')
    const message = assistantMessage(mid, [part, textPart('![](b)')], { time_end: 1 })
    const attach = vi.fn().mockResolvedValue(snapshot([message]))
    const getImage = vi.fn().mockResolvedValue(link())
    const session = chatSessionWith({ getImage, attach })
    await session.attach(true)
    const { imageGeneration, previewGeneration } = session
    const id = markdownImageId(mid, 0, 'a')
    const unseen = markdownImageId(mid, 1, 'b')
    const entries = ['first', 'second'].map((name, index) => ({
      id,
      name,
      token: `first:${index}`,
      mime: '',
      size: null,
      preview: { messageId: mid, partIndex: 0, src: 'a' },
    }))
    const other = { id: unseen, name: 'b', token: 'other:0', mime: '', size: null }
    const lazy = [{ ...other, preview: { messageId: mid, partIndex: 1, src: 'b' } }]
    session.setPreviewImages('first', entries)
    session.setPreviewImages('other', lazy)
    const revision = computed(() => session.imageRevision(id))
    const replace = () => session.applyEvent({ type: 'part', message_id: mid, index: 0, part })
    await session.markdownImageUrl(mid, 0, 'a')
    expect(revision.value).toBe(0)
    replace()
    const first = revision.value
    expect(first).toBeGreaterThan(0)
    expect(session.previewUrl(id)).toBeUndefined()
    expect(session.previewImages('first')).toBe(entries)
    let finish!: (image: ImageLink) => void
    getImage.mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
    const pending = session.imageUrl(id)
    replace()
    expect(revision.value).toBeGreaterThan(first)
    expect(session.imageRevision(unseen)).toBe(0)
    const fresh = await session.imageUrl(id)
    finish(link('b'))
    await expect(pending).rejects.toThrow()
    expect(session.previewUrl(id)).toBe(fresh)
    session.previewDecodeFailed(id, fresh, previewGeneration)
    expect(session.previewError(id)).toBe('preview_unavailable')
    for (let i = 0; i < 2; i++) {
      const before = revision.value
      const beforeUnseen = session.imageRevision(unseen)
      session.applyEvent({ type: 'message', message })
      expect(revision.value).toBeGreaterThan(before)
      expect(session.imageRevision(unseen)).toBeGreaterThan(beforeUnseen)
      expect(session.previewImages('first')).toBe(entries)
      expect(session.previewImages('other')).toBe(lazy)
      expect(session.previewError(id)).toBeUndefined()
      expect(session.previewUrl(id)).toBeUndefined()
      await session.imageUrl(id)
    }
    expect(getImage).toHaveBeenCalledTimes(5)
    expect(session.imageGeneration).toBe(imageGeneration)
    expect(session.previewGeneration).toBe(previewGeneration)
    session.applyEvent({ type: 'message', message: { ...message, time_end: null } })
    expect(session.previewImages('first')).toEqual([])
    expect(session.previewImages('other')).toEqual([])
    expect(session.previewUrl(id)).toBeUndefined()
    expect(revision.value).toBe(0)
    await expect(session.markdownImageUrl(mid, 0, 'a')).rejects.toMatchObject({ code: 'preview_unbound' })
    session.dispose()
  })

  it('invalidates only replaced text and waits for a fresh subscription after disconnect', async () => {
    const stored = 'm:1:0'
    const image = { id: stored, mime: 'image/png', data: '', size: 12 }
    const tool = { ...toolPart('tool', 'done'), images: [image] }
    const parts = [textPart('![a](a)'), tool, textPart('![b](b)')]
    const message = assistantMessage('m', parts, { time_end: 1 })
    const attach = vi.fn().mockResolvedValue(snapshot([message]))
    const getImage = vi.fn().mockResolvedValue(link())
    const session = chatSessionWith({ getImage, attach })
    await session.attach(true)
    const load = () => session.markdownImageUrl('m', 0, 'a')
    const id = markdownImageId('m', 0, 'a')
    const url = await load()
    const preview = { messageId: 'm', partIndex: 0, src: 'a' }
    session.setPreviewImages('m:0:0', [{ preview, id, mime: '', size: null, name: 'a' }])
    await session.markdownImageUrl('m', 2, 'b')
    session.applyEvent({ type: 'part', message_id: 'm', index: 1, part: tool })
    expect(session.previewImages('m:0:0')).toHaveLength(1)
    expect(session.previewUrl(id)).toBe(url)
    session.applyEvent({ type: 'part', message_id: 'm', index: 0, part: textPart('![new](a)') })
    expect(session.previewImages('m:0:0')).toHaveLength(0)
    expect(session.previewUrl(id)).toBeUndefined()
    expect(session.previewUrl(markdownImageId('m', 2, 'b'))).toBeDefined()
    const other = markdownImageId('m', 2, 'b')
    session.applyEvent({ type: 'part', message_id: 'm', index: 2, part: parts[2]! })
    await session.imageUrl(stored)
    expect(session.imageRevision(other)).toBeGreaterThan(0)
    expect(session.imageRevision(stored)).toBeGreaterThan(0)
    const generation = session.previewGeneration
    session.suspendImagePreviews()
    session.invalidateStoredImages()
    expect(session.imageRevision(other)).toBe(0)
    expect(session.imageRevision(stored)).toBe(0)
    expect(session.storedUrl(stored)).toBeUndefined()
    await expect(session.imageUrl(stored)).rejects.toMatchObject({ code: 'preview_unbound' })
    attach.mockRejectedValueOnce(new Error('disconnected'))
    await expect(session.resync()).rejects.toThrow('disconnected')
    await expect(load()).rejects.toMatchObject({ code: 'preview_unbound' })
    await expect(session.imageUrl(stored)).rejects.toMatchObject({ code: 'preview_unbound' })
    expect(getImage).toHaveBeenCalledTimes(3)
    await session.resync()
    await load()
    await expect(session.imageUrl(stored)).resolves.toBe(url)
    session.previewDecodeFailed(id, url, generation)
    expect(session.previewUrl(id)).toBe(url)
    session.dispose()
  })

  it('preview eviction', async () => {
    const part = textPart('![a](abc)\n\n```ts\ncode\n```\n\n![b](abc)')
    const message = assistantMessage('a:b', [toolPart('a'), toolPart('b'), part], { time_end: 1 })
    const response = link()
    const getImage = vi.fn().mockResolvedValue(response)
    const attach = vi.fn().mockResolvedValue(snapshot([message]))
    const session = chatSessionWith({ getImage, attach, detach: vi.fn() })
    const load = (retry = false) => session.markdownImageUrl('a:b', 2, 'abc', retry)
    const imageId = 'a:b:m2:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
    await expect(load()).rejects.toMatchObject({ code: 'preview_unbound' })
    await session.attach(true)
    const blocks = session.blocks.filter((block) => block.kind === 'markdown')
    expect(blocks.map((block) => block.partIndex)).toEqual([2, 2])
    expect(blocks.every((block) => block.previewReady)).toBe(true)
    await expect(session.markdownImageUrl('a:b', 0, 'abc')).rejects.toThrow()
    await Promise.all([load(), load()])
    expect(await load()).toBe(response.url)
    expect(getImage).toHaveBeenCalledOnce()
    expect(getImage).toHaveBeenCalledWith('ses_1', imageId, false)
    session.setInfo(info({ cwd: '/other' }))
    getImage.mockRejectedValueOnce(new RefError('private', 'preview_busy'))
    await expect(load()).rejects.toMatchObject({ code: 'preview_busy' })
    await expect(load()).rejects.toMatchObject({ code: 'preview_busy' })
    expect(getImage).toHaveBeenCalledTimes(2)
    await load(true)
    expect(getImage).toHaveBeenCalledTimes(3)
    session.setInfo(info({ agent: 'other' }))
    let finish!: (value: typeof response) => void
    getImage.mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
    const stale = load()
    session.invalidateImagePreviews()
    await load()
    finish(link('b'))
    await expect(stale).rejects.toThrow()
    expect(session.previewUrl(imageId)).toBe(response.url)
    session.applyEvent({ type: 'removed', message_id: 'a:b' })
    expect(session.previewUrl(imageId)).toBeUndefined()
    await expect(load()).rejects.toThrow()
    await session.detach()
    session.dispose()
  })

  it('shares preview slots but not cached images across tiles, and drops invisible work', async () => {
    const part = textPart('![](a) ![](b) ![](c)')
    const message = assistantMessage('m', [part], { time_end: 1 })
    const attach = vi.fn().mockResolvedValue(snapshot([message]))
    const getImage = vi.fn().mockResolvedValue(link())
    const api = { attach, getImage }
    const a = chatSessionWith(api, 'A')
    const b = chatSessionWith(api, 'B')
    await Promise.all([a.attach(false), b.attach(false)])
    const first = a.markdownImageUrl('m', 0, 'a')
    const second = b.markdownImageUrl('m', 0, 'a')
    const controller = new AbortController()
    const third = a.markdownImageUrl('m', 0, 'b', false, controller.signal)
    controller.abort()
    await expect(third).rejects.toThrow()
    await Promise.all([first, second])
    expect(getImage.mock.calls.map(([sid]) => sid)).toEqual(['A', 'B'])
    a.dispose()
    b.dispose()
  })

  it.each(['settled', 'waiter', 'direct', 'mixed', 'none'])(
    'queued work follows both ownership sets: %s',
    async (owner: string): Promise<void> => {
      const queue = await imageQueue()
      const { session, id, viewer, request, getImage } = queue
      try {
        const initial = link()
        request.mockResolvedValueOnce(initial)
        await session.imageUrl(id)
        const holder = viewer()
        const first = viewer()
        const second = viewer()
        const gone = viewer()
        gone.abort()
        await expect(session.imageUrl(id, true, gone.signal)).rejects.toBe(gone.signal.reason)
        expect(await session.imageUrl(id, false, holder.signal)).toBe(initial.url)
        expect(session.storedFailed(id, initial.url, session.imageGeneration, true)).toBe(true)
        const drain = queue.occupy()
        const waits = [
          session.imageUrl(id, false, first.signal),
          session.imageUrl(id, false, first.signal),
          session.imageUrl(id, false, second.signal),
        ]
        const direct = owner === 'direct' || owner === 'mixed'
        if (direct) waits.push(session.imageUrl(id))
        const results = Promise.allSettled(waits)
        first.abort()
        if (owner !== 'waiter') second.abort()
        if (owner !== 'settled' && owner !== 'mixed') holder.abort()
        expect(session.storedUrl(id)).toBeUndefined()
        expect(request).toHaveBeenCalledOnce()
        await drain()
        const order = getImage.mock.calls.map(([sid, key]) => `${sid}:${key}`)
        const prefix = [`ses_1:${id}`, `other:${id}`, 'other:second:1:0']
        if (owner !== 'none') prefix.push(`ses_1:${id}`)
        expect(order).toEqual([...prefix, 'other:tail:1:0'])
        const outcomes = await results
        for (const [index, signal] of [first.signal, first.signal, second.signal].entries()) {
          if (signal.aborted) expect(outcomes[index]).toMatchObject({ status: 'rejected' })
          else expect(outcomes[index]).toEqual({ status: 'fulfilled', value: link('b').url })
        }
        if (direct) expect(outcomes[3]).toEqual({ status: 'fulfilled', value: link('b').url })
        expect(session.storedError(id)).toBeUndefined()
        if (owner === 'none') {
          expect(session.storedUrl(id)).toBeUndefined()
          expect(await session.imageUrl(id)).toBe(link('b').url)
        }
        expect(request.mock.calls).toEqual([[false], [false]])
        expect(session.storedUrl(id)).toBe(link('b').url)
        if (owner !== 'settled') return

        const pinned = viewer()
        await session.imageUrl('large:1:0', false, pinned.signal)
        await expect(session.imageUrl('small:1:0')).rejects.toMatchObject({ code: 'preview_limit' })
        expect(session.storedUrl(id)).toBe(link('b').url)
        expect(session.storedUrl('large:1:0')).toBe(link('c').url)
        holder.abort()
        await expect(session.imageUrl('small:1:0')).rejects.toMatchObject({ code: 'preview_limit' })
        expect(await session.imageUrl('small:1:0', true)).toBe(link('d').url)
        expect(session.storedUrl(id)).toBeUndefined()
        expect(session.storedUrl('large:1:0')).toBe(link('c').url)
        expect(queue.calls().slice(2)).toEqual([
          ['ses_1', 'large:1:0', false],
          ['ses_1', 'small:1:0', false],
          ['ses_1', 'small:1:0', true],
        ])
      } finally {
        queue.dispose()
      }
    },
  )

  const lastOwners = ['holder', 'waiter']
  it.each(lastOwners)('cancelled retry restores the first failure: last %s', async (last): Promise<void> => {
    const queue = await imageQueue()
    const { session, id, request, viewer } = queue
    try {
      const code = 'attachment_missing'
      request.mockRejectedValueOnce(new RefError('missing', code))
      await expect(session.imageUrl(id)).rejects.toMatchObject({ code })
      const holder = viewer()
      await expect(session.imageUrl(id, false, holder.signal)).rejects.toMatchObject({ code })
      const drain = queue.occupy()
      const first = viewer()
      const second = viewer()
      const joined = viewer()
      const results = Promise.allSettled([
        session.imageUrl(id, true, first.signal),
        session.imageUrl(id, true, second.signal),
        session.imageUrl(id, false, joined.signal),
      ])
      if (last === 'waiter') holder.abort()
      first.abort()
      second.abort()
      expect(session.storedError(id)).toBeUndefined()
      joined.abort()
      if (last === 'holder') {
        expect(session.storedError(id)).toBeUndefined()
        holder.abort()
      }
      const restored = session.storedError(id)
      await drain()
      expect((await results).map(({ status }) => status)).toEqual(['rejected', 'rejected', 'rejected'])
      expect(restored).toBe(code)
      expect(session.storedError(id)).toBe(code)
      await expect(session.imageUrl(id)).rejects.toMatchObject({ code })
      expect(request.mock.calls).toEqual([[false]])
      if (last === 'holder') {
        expect(await session.imageUrl(id, true)).toBe(link('b').url)
        expect(session.storedError(id)).toBeUndefined()
      } else {
        const damaged = 'attachment_damaged'
        request.mockRejectedValueOnce(new RefError('damaged', damaged))
        await expect(session.imageUrl(id, true)).rejects.toMatchObject({ code: damaged })
        expect(session.storedError(id)).toBe(damaged)
        await expect(session.imageUrl(id)).rejects.toMatchObject({ code: damaged })
      }
      expect(request.mock.calls).toEqual([[false], [true]])
    } finally {
      queue.dispose()
    }
  })

  describe.each(['queued', 'started'])('revocation wins over queued viewers: %s', (stage) => {
    it.each(['message', 'part', 'removed', 'invalidate', 'dispose'])('%s', async (event): Promise<void> => {
      const queue = await imageQueue()
      const { session, message, id, request, viewer } = queue
      const late = pendingLink()
      let fresh = session
      try {
        const old = viewer()
        const owner = viewer()
        const code = 'attachment_missing'
        request.mockRejectedValueOnce(new RefError('missing', code))
        await expect(session.imageUrl(id, false, old.signal)).rejects.toMatchObject({ code })
        const queued = stage === 'queued'
        const drain = queue.occupy(queued)
        if (!queued) request.mockReturnValueOnce(late.promise)
        const stale = Promise.allSettled([session.imageUrl(id, true, owner.signal), session.imageUrl(id)])
        const before = queued ? [[false]] : [[false], [true]]
        expect(request.mock.calls).toEqual(before)
        expect(session.storedError(id)).toBeUndefined()
        if (event === 'message') session.applyEvent({ type: 'message', message: { ...message } })
        if (event === 'part') {
          session.applyEvent({ type: 'part', message_id: message.id, index: 1, part: message.parts[1]! })
        }
        if (event === 'removed') session.applyEvent({ type: 'removed', message_id: message.id })
        if (event === 'invalidate') session.invalidateStoredImages()
        if (event === 'dispose') {
          session.dispose()
          fresh = chatSessionWith(queue.api)
          await fresh.attach(true)
        }
        expect(session.storedError(id)).toBeUndefined()
        const load = () => Promise.allSettled([fresh.imageUrl(id, false, viewer().signal)])
        const replacement = event === 'removed' ? undefined : load()
        old.abort()
        owner.abort()
        expect(request.mock.calls).toEqual(before)
        await drain()
        const expected = [{ status: 'fulfilled', value: link('b').url }]
        if (replacement) expect(await replacement).toEqual(expected)
        if (!queued && (event === 'part' || event === 'invalidate')) {
          late.reject(new RefError('damaged', 'attachment_damaged'))
        } else late.resolve(link('a'))
        expect((await stale).map(({ status }) => status)).toEqual(['rejected', 'rejected'])
        if (event === 'removed') {
          expect(session.storedUrl(id)).toBeUndefined()
          expect(session.storedError(id)).toBeUndefined()
          await session.resync()
          expect(await load()).toEqual(expected)
        }
        expect(request.mock.calls).toEqual([...before, [false]])
        expect(session.storedError(id)).toBeUndefined()
        expect(fresh.storedError(id)).toBeUndefined()
        expect(fresh.storedUrl(id)).toBe(link('b').url)
        if (fresh !== session) expect(session.storedUrl(id)).toBeUndefined()
      } finally {
        late.resolve(link())
        if (fresh !== session) fresh.dispose()
        queue.dispose()
      }
    })
  })

  it('allows live observer attachments but blocks previews and enforces their lower size limit', async (): Promise<void> => {
    const image = { id: 'm:1:0', mime: 'image/png', data: '', size: 1024 }
    const tool = { ...toolPart('call', 'done'), images: [image] }
    const message = assistantMessage('m', [textPart('![](a)'), tool], { time_end: 1 })
    const attach = vi.fn().mockResolvedValue(snapshot([message]))
    const getImage = vi.fn()
    const api = () => ({ getImage, attach }) as unknown as RefApi
    let observer = true
    const session = new ChatSession('s', {
      api,
      notify: vi.fn(),
      draftRestored: vi.fn(),
      readonly: () => observer,
    })
    await session.attach(true)
    const load = () => session.markdownImageUrl('m', 0, 'a', true)
    await expect(load()).rejects.toThrow()
    expect(getImage).not.toHaveBeenCalled()
    getImage.mockResolvedValueOnce(link())
    const stored = await session.imageUrl('m:1:0')
    expect(stored).toBe(link().url)
    session.setInfo(info({ live: false }))
    expect(session.storedUrl('m:1:0')).toBeUndefined()
    await expect(session.imageUrl('m:1:0')).rejects.toMatchObject({ code: 'preview_unbound' })
    observer = false
    session.setInfo(info())
    getImage.mockResolvedValueOnce(link('b', 20 * 1024 * 1024 + 1))
    await expect(load()).rejects.toMatchObject({ code: 'preview_limit' })
    session.dispose()
  })

  it('knows what the session list says before it is attached', () => {
    const { session } = setup()
    expect(session.info?.name).toBe('test')
    expect(session.attachment).toBe('detached')
    expect(session.loaded).toBe(false)
  })

  it('shows the history after attaching and says how it is attached', async () => {
    const { api, session } = setup()
    await session.attach(true)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, DEFAULT_MESSAGE_WINDOW_SIZE)
    expect(session.attachment).toBe('foreground')
    expect(session.blocks.map((block) => block.kind)).toEqual(['user', 'meta'])
    expect(session.generation).toBe(1)
  })

  it('attaches as a watcher for split view tiles', async () => {
    const { session } = setup()
    await session.attach(false)
    expect(session.attachment).toBe('watching')
  })

  it('keeps the history when it is detached', async () => {
    const { api, session } = setup()
    await session.attach(true)
    await session.detach()
    expect(api.detach).toHaveBeenCalledWith('ses_1')
    expect(session.attachment).toBe('detached')
    expect(session.blocks).toHaveLength(2)
  })

  it('ignores events that come before the snapshot', () => {
    const { session } = setup()
    session.applyEvent({ type: 'message', message: userMessage('u2', 'early') })
    expect(session.blocks).toEqual([])
  })

  it('takes the new status from the session list, loaded or not', async () => {
    const { session } = setup()
    const busy = info({ id: 'ses_1', status: { state: 'busy' } })
    session.setInfo(busy)
    expect(session.busy).toBe(true)
    await session.attach(true)
    session.setInfo(info({ id: 'ses_1' }))
    expect(session.busy).toBe(false)
  })

  it('keeps an error event as a block after the messages', async () => {
    const { session } = setup()
    await session.attach(true)
    session.applyEvent({ type: 'error', text: 'rate limited' })
    await afterFrame()
    expect(session.blocks.at(-1)).toMatchObject({ kind: 'error', text: 'rate limited' })
  })

  it('removes the error block with the next prompt', async () => {
    const { api, session } = setup()
    Object.assign(api, { prompt: vi.fn().mockResolvedValue({ queued: false, message_id: 'u2' }) })
    await session.attach(true)
    session.applyEvent({ type: 'error', text: 'boom' })
    await session.send('again')
    expect(session.blocks.some((block) => block.kind === 'error')).toBe(false)
  })

  it('does not repeat the error the last message already shows', async () => {
    const { api, session } = setup()
    api.attach.mockResolvedValue(
      snapshot([userMessage('u1', 'hi'), assistantMessage('a1', [], { time_end: 1, error: 'boom' })]),
    )
    await session.attach(true)
    session.applyEvent({ type: 'error', text: 'boom' })
    await afterFrame()
    expect(session.blocks.filter((block) => block.kind === 'error')).toHaveLength(1)
    session.applyEvent({ type: 'error', text: 'other' })
    await afterFrame()
    expect(session.blocks.at(-1)).toMatchObject({ kind: 'error', text: 'other' })
  })

  it('derives what the session is doing from its status', async () => {
    const { session } = setup()
    expect(session.activity).toBe('idle')
    session.setInfo(info({ status: { state: 'busy' }, busy_since: 5 }))
    expect(session.activity).toBe('thinking')
    expect(session.busySince).toBe(5)
    session.setInfo(info({ status: { state: 'retrying', attempt: 2, next_at: 9, error: 'overloaded' } }))
    expect(session.activity).toBe('retrying')
    expect(session.retry).toEqual({ attempt: 2, at: 9, error: 'overloaded' })
  })

  it('loads the page before the oldest message and shows it above', async () => {
    const { api, session } = setup()
    api.attach.mockResolvedValue(
      snapshot([userMessage('u2', 'new')], { more_before: true, start_seq: 1, total_messages: 2 }),
    )
    const messagesBefore = vi.fn().mockResolvedValue({
      messages: [userMessage('u1', 'old')],
      more_before: false,
      start_seq: 0,
      end_seq: 1,
    })
    Object.assign(api, { messagesBefore })
    await session.attach(true)
    expect(session.moreBefore).toBe(true)
    expect(session.hasOlder).toBe(true)
    await session.loadOlder()
    await afterFrame()
    expect(messagesBefore).toHaveBeenCalledWith('ses_1', 'u2', DEFAULT_MESSAGE_WINDOW_SIZE)
    expect(session.moreBefore).toBe(false)
    expect(session.hasOlder).toBe(false)
    expect(session.blocks.map((block) => block.key)).toEqual(['u1:user', 'u1:meta', 'u2:user', 'u2:meta'])
  })

  it('drops an older page that arrives after the history was replaced', async () => {
    const { api, session } = setup()
    api.attach.mockResolvedValue(
      snapshot([userMessage('u2', 'new')], { more_before: true, start_seq: 1, total_messages: 2 }),
    )
    let deliver: (page: unknown) => void = () => {}
    const messagesBefore = vi.fn().mockReturnValue(new Promise((resolve) => (deliver = resolve)))
    Object.assign(api, { messagesBefore })
    await session.attach(true)
    const loading = session.loadOlder()
    api.attach.mockResolvedValue(snapshot([userMessage('u9', 'other')], { more_before: false }))
    await session.attach(true)
    deliver({ messages: [userMessage('u1', 'old')], more_before: false, start_seq: 0, end_seq: 1 })
    await loading
    await afterFrame()
    expect(session.blocks.map((block) => block.key)).toEqual(['u9:user', 'u9:meta'])
    expect(session.loadingOlder).toBe(false)
  })

  it('keeps the error of a failed page load and tries again', async () => {
    const { api, session } = setup()
    api.attach.mockResolvedValue(
      snapshot([userMessage('u2', 'new')], { more_before: true, start_seq: 1, total_messages: 2 }),
    )
    const messagesBefore = vi.fn().mockRejectedValue(new Error('offline'))
    Object.assign(api, { messagesBefore })
    await session.attach(true)
    await session.loadOlder()
    expect(session.olderError).toBe('offline')
    expect(session.loadingOlder).toBe(false)
    messagesBefore.mockResolvedValue({ messages: [], more_before: false })
    await session.loadOlder()
    expect(session.olderError).toBe('')
  })

  it('answers a permission request once, however fast the keys come', async () => {
    const { api, session } = setup()
    const request = {
      session_id: 'ses_1',
      message_id: 'a1',
      call_id: 'c1',
      tool: 'bash',
      purpose: '',
      input: {},
      time: 1,
    }
    api.attach.mockResolvedValue(snapshot([userMessage('u1', 'hi')], { pending_permissions: [request] }))
    const permissionReply = vi.fn().mockResolvedValue(undefined)
    Object.assign(api, { permissionReply })
    await session.attach(true)
    const first = session.answerPermission('c1', true, false)
    expect(session.pendingPermission).toBeUndefined()
    await session.answerPermission('c1', true, false)
    await first
    expect(permissionReply).toHaveBeenCalledTimes(1)
  })

  it('shows the request again when the answer could not be sent', async () => {
    const { api, session } = setup()
    const request = {
      session_id: 'ses_1',
      message_id: 'a1',
      call_id: 'c1',
      tool: 'bash',
      purpose: '',
      input: {},
      time: 1,
    }
    api.attach.mockResolvedValue(snapshot([userMessage('u1', 'hi')], { pending_permissions: [request] }))
    Object.assign(api, { permissionReply: vi.fn().mockRejectedValue(new Error('offline')) })
    await session.attach(true)
    await expect(session.answerPermission('c1', true, false)).rejects.toThrow('offline')
    expect(session.pendingPermission?.call_id).toBe('c1')
  })

  it('ignores a permission already answered elsewhere (coded and text fallback)', async () => {
    const request = {
      session_id: 'ses_1',
      message_id: 'a1',
      call_id: 'c1',
      tool: 'bash',
      purpose: '',
      input: {},
      time: 1,
    }
    for (const error of [
      new RefError('already answered elsewhere', 'no_pending_permission'),
      new Error('No pending permission request with that id.'),
    ]) {
      const { api, session } = setup()
      api.attach.mockResolvedValue(snapshot([userMessage('u1', 'hi')], { pending_permissions: [request] }))
      Object.assign(api, { permissionReply: vi.fn().mockRejectedValue(error) })
      await session.attach(true)
      await expect(session.answerPermission('c1', true, false)).resolves.toBeUndefined()
      expect(session.pendingPermission).toBeUndefined()
    }
  })

  it('shows a stopped session as idle with nothing to answer, as a load would', async () => {
    const { api, session } = setup()
    const request = {
      session_id: 'ses_1',
      message_id: 'a1',
      call_id: 'c1',
      tool: 'bash',
      purpose: '',
      input: {},
      time: 1,
    }
    api.attach.mockResolvedValue(
      snapshot([assistantMessage('a1', [toolPart('c1')])], {
        info: info({ status: { state: 'waiting_permission' } }),
        pending_permissions: [request],
        queued: [userMessage('u2', 'next')],
      }),
    )
    await session.attach(true)
    expect(session.busy).toBe(true)
    expect(session.queued).toHaveLength(1)

    session.markStopped(info({ live: false }))
    await afterFrame()

    expect(session.busy).toBe(false)
    expect(session.pendingPermission).toBeUndefined()
    expect(session.queued).toEqual([])
    expect(session.blocks[0]).toMatchObject({ kind: 'tool', state: 'cancelled', permission: undefined })
  })

  it('exposes lastDelayedCallId and runs a delayed tool now', async () => {
    const { api, session } = setup()
    const runToolNow = vi.fn().mockResolvedValue(true)
    Object.assign(api, { runToolNow })
    api.attach.mockResolvedValue(
      snapshot([userMessage('u1', 'hi'), assistantMessage('a1', [toolPart('c1', 'delayed')])]),
    )
    await session.attach(true)
    expect(session.lastToolDelayed).toBe(true)
    expect(session.lastDelayedCallId).toBe('c1')
    await expect(session.runDelayedTool()).resolves.toBe(true)
    expect(runToolNow).toHaveBeenCalledWith('ses_1', 'c1')
    await expect(session.runDelayedTool('c_other')).resolves.toBe(true)
    expect(runToolNow).toHaveBeenLastCalledWith('ses_1', 'c_other')
  })

  it('hands the prompt it takes back to the composer', async () => {
    const { api, draftRestored, session } = setup()
    const undo = vi.fn().mockResolvedValue({ text: 'fix it [Image 1]', images: [] })
    Object.assign(api, { undo })
    await session.undo('u1')
    expect(undo).toHaveBeenCalledWith('ses_1', 'u1')
    expect(draftRestored).toHaveBeenCalledWith('ses_1', 'fix it [Image 1]', [])
    await session.undoLast()
    expect(undo).toHaveBeenLastCalledWith('ses_1', undefined)
  })

  it('asks for a picture once, and again after the session was detached', async (): Promise<void> => {
    const { api, session } = setup()
    api.attach.mockResolvedValue(snapshot([pictureMessage('u')]))
    const id = 'u:1:0'
    const getImage = vi.fn().mockResolvedValue(link())
    Object.assign(api, { getImage })
    await session.attach(true)
    expect(await session.imageUrl(id)).toBe(link().url)
    await session.imageUrl(id)
    expect(getImage).toHaveBeenCalledTimes(1)
    await session.detach()
    expect(session.storedUrl(id)).toBeUndefined()
    await expect(session.imageUrl(id)).rejects.toMatchObject({ code: 'preview_unbound' })
    await session.attach(true)
    await session.imageUrl(id)
    expect(getImage).toHaveBeenCalledTimes(2)
    session.dispose()
  })

  it('uses a separate 96 MiB stored budget and merges concurrent explicit retries', async (): Promise<void> => {
    const { api, session } = setup()
    api.attach.mockResolvedValue(snapshot([pictureMessage('u', 3)]))
    const getImage = vi.fn().mockResolvedValue(link('a', 48 * 1024 * 1024))
    Object.assign(api, { getImage })
    await session.attach(true)
    const viewer = new AbortController()
    await session.imageUrl('u:1:0', false, viewer.signal)
    await session.imageUrl('u:2:0')
    await session.imageUrl('u:3:0')
    expect(session.storedUrl('u:1:0')).toBeDefined()
    expect(session.storedUrl('u:2:0')).toBeUndefined()
    getImage.mockResolvedValue(link('b'))
    const retry = () => session.imageUrl('u:1:0', true, viewer.signal)
    await Promise.all([retry(), retry()])
    expect(getImage).toHaveBeenCalledTimes(4)
    expect(getImage).toHaveBeenLastCalledWith('ses_1', 'u:1:0', true)
    expect(session.storedUrl('u:1:0')).toBe(link('b').url)
    viewer.abort()
    session.dispose()
  })

  it('reuses cached URLs across 30+ minutes and handles auto-retry', async (): Promise<void> => {
    const { api, session } = setup()
    const message = assistantMessage('m', [textPart('![](a)')], { time_end: 1 })
    api.attach.mockResolvedValue(snapshot([pictureMessage('u'), message]))
    const first = link()
    const second = link('b')
    const getImage = vi.fn().mockResolvedValue(first)
    Object.assign(api, { getImage })
    await session.attach(true)
    const stored = 'u:1:0'
    const preview = markdownImageId('m', 0, 'a')
    const load = () => Promise.all([session.imageUrl(stored), session.markdownImageUrl('m', 0, 'a')])
    await Promise.all([load(), load()])
    expect(getImage).toHaveBeenCalledTimes(2)
    const now = vi.spyOn(performance, 'now').mockReturnValue(performance.now() + 30 * 60_000)
    try {
      expect(await load()).toEqual([first.url, first.url])
      expect(getImage).toHaveBeenCalledTimes(2)
      expect(session.storedFailed(stored, first.url, session.imageGeneration, true)).toBe(true)
      expect(session.storedError(stored)).toBeUndefined()
      getImage.mockResolvedValue(second)
      expect(await session.imageUrl(stored, true)).toBe(second.url)
      expect(getImage).toHaveBeenCalledTimes(3)
      session.storedFailed(stored, first.url, session.imageGeneration)
      expect(session.storedUrl(stored)).toBe(second.url)
      expect(session.storedFailed(stored, second.url, session.imageGeneration, true)).toBe(false)
      await expect(session.imageUrl(stored)).rejects.toMatchObject({ code: 'preview_unavailable' })
      expect(getImage).toHaveBeenCalledTimes(3)
      getImage.mockResolvedValue(link('c'))
      await session.imageUrl(stored, true)
      expect(getImage).toHaveBeenLastCalledWith('ses_1', stored, true)
      expect(session.storedError(stored)).toBeUndefined()
      expect(session.storedUrl(stored)).toBe(link('c').url)
      expect(session.imageRevision(stored)).toBe(0)
      expect(session.imageRevision(preview)).toBe(0)
    } finally {
      now.mockRestore()
      session.dispose()
    }
  })

  it('backs off transient image errors and retains cached viewers', async (): Promise<void> => {
    const now = vi.spyOn(performance, 'now').mockReturnValue(1_000)
    const { api, session } = setup()
    const message = assistantMessage('m', [textPart('![](a)')], { time_end: 1 })
    api.attach.mockResolvedValue(snapshot([pictureMessage('u'), message]))
    const getImage = vi.fn()
    Object.assign(api, { getImage })
    try {
      await session.attach(true)
      const stored = 'u:1:0'
      const preview = markdownImageId('m', 0, 'a')
      const loadPreview = (retry = false) => session.markdownImageUrl('m', 0, 'a', retry)
      getImage
        .mockRejectedValueOnce(new RefError('busy', 'preview_busy'))
        .mockRejectedValueOnce(new RefError('slow', 'preview_timeout'))
        .mockResolvedValueOnce(link('a'))
      await expect(session.imageUrl(stored)).rejects.toMatchObject({ code: 'preview_busy' })
      await expect(session.imageUrl(stored)).rejects.toMatchObject({ code: 'preview_busy' })
      expect(getImage).toHaveBeenCalledTimes(1)

      now.mockReturnValue(2_500)
      await expect(session.imageUrl(stored)).rejects.toMatchObject({ code: 'preview_timeout' })
      expect(getImage).toHaveBeenCalledTimes(2)
      now.mockReturnValue(5_499)
      await expect(session.imageUrl(stored)).rejects.toMatchObject({ code: 'preview_timeout' })
      expect(getImage).toHaveBeenCalledTimes(2)

      now.mockReturnValue(5_500)
      expect(await session.imageUrl(stored)).toBe(link('a').url)
      expect(getImage).toHaveBeenCalledTimes(3)
      const viewer = new AbortController()
      expect(session.retainStoredImage(stored, viewer.signal)).toBe(true)
      now.mockReturnValue(30 * 60_000)
      expect(session.retainStoredImage(stored, new AbortController().signal)).toBe(true)
      viewer.abort()

      getImage.mockRejectedValueOnce(new RefError('missing', 'attachment_missing'))
      await expect(loadPreview()).rejects.toMatchObject({ code: 'attachment_missing' })
      now.mockReturnValue(31 * 60_000)
      await expect(loadPreview()).rejects.toMatchObject({ code: 'attachment_missing' })
      expect(getImage).toHaveBeenCalledTimes(4)
      getImage.mockResolvedValueOnce(link('b'))
      expect(await loadPreview(true)).toBe(link('b').url)
      expect(session.retainPreviewImage(preview, new AbortController().signal)).toBe(true)
    } finally {
      now.mockRestore()
      session.dispose()
    }
  })

  it('invalidates only the affected tool, goal, queued or message links on replacement', async () => {
    const { api, session } = setup()
    const stub = (id: string) => ({ id, mime: 'image/png', data: '', size: 12 })
    const goal = 'm:g:0'
    const tool = 'm:0:0'
    const queued = 'q:1:0'
    const part = { ...toolPart('call'), images: [stub(tool)] }
    const message = assistantMessage('m', [part], { goal_context: { text: 'goal', images: [stub(goal)] } })
    const prompt = userMessage('q', 'queued')
    prompt.parts.push({ type: 'image', name: null, ...stub(queued) })
    api.attach.mockResolvedValue(snapshot([message], { queued: [prompt] }))
    const getImage = vi.fn().mockResolvedValue(link())
    Object.assign(api, { getImage })
    await session.attach(true)
    const { imageGeneration, previewGeneration } = session
    const revision = computed(() => session.imageRevision(tool))
    expect(revision.value).toBe(0)
    await Promise.all([goal, tool, queued].map((id) => session.imageUrl(id)))
    session.applyEvent({ type: 'part', message_id: 'm', index: 0, part })
    expect(session.storedUrl(tool)).toBeUndefined()
    expect(session.storedUrl(goal)).toBeDefined()
    const first = revision.value
    expect(first).toBeGreaterThan(0)
    expect(session.imageRevision(goal)).toBe(0)
    expect(session.imageRevision(queued)).toBe(0)
    session.applyEvent({ type: 'part', message_id: 'm', index: 0, part: { ...part } })
    expect(revision.value).toBeGreaterThan(first)
    const second = revision.value
    session.applyEvent({ type: 'part', message_id: 'm', index: 0, part: toolPart('call') })
    expect(revision.value).toBe(0)
    session.applyEvent({ type: 'part', message_id: 'm', index: 0, part })
    const restored = revision.value
    expect(restored).toBeGreaterThan(second)
    session.applyEvent({ type: 'queue', messages: [] })
    expect(session.storedUrl(queued)).toBeUndefined()
    await session.imageUrl(tool)
    session.applyEvent({ type: 'queue', messages: [prompt] })
    session.applyEvent({ type: 'message', message: prompt })
    const promoted = session.imageRevision(queued)
    expect(promoted).toBeGreaterThan(0)
    session.applyEvent({ type: 'queue', messages: [] })
    expect(session.imageRevision(queued)).toBeGreaterThan(promoted)
    await session.imageUrl(queued)
    session.applyEvent({ type: 'removed', message_id: 'q' })
    expect(session.storedUrl(queued)).toBeUndefined()
    expect(session.imageRevision(queued)).toBe(0)
    expect(revision.value).toBe(restored)
    expect(session.imageRevision(goal)).toBe(0)
    expect(session.storedUrl(goal)).toBeDefined()
    expect(session.storedUrl(tool)).toBeDefined()
    session.applyEvent({ type: 'message', message })
    expect(session.storedUrl(tool)).toBeUndefined()
    expect(session.storedUrl(goal)).toBeUndefined()
    expect(revision.value).toBeGreaterThan(restored)
    expect(session.imageRevision(goal)).toBeGreaterThan(0)
    expect(session.imageGeneration).toBe(imageGeneration)
    expect(session.previewGeneration).toBe(previewGeneration)
    await session.imageUrl(goal)
    session.applyEvent({ type: 'removed', message_id: 'm' })
    expect(session.storedUrl(goal)).toBeUndefined()
    expect(revision.value).toBe(0)
    expect(session.imageRevision(goal)).toBe(0)
    session.dispose()
  })

  it('revokes in-flight links again when a promoted prompt leaves the queue in a later batch', async () => {
    const id = 'q:1:0'
    const prompt = userMessage('q', 'queued')
    prompt.parts.push({ type: 'image', name: null, id, mime: 'image/png', data: '', size: 12 })
    const attach = vi.fn().mockResolvedValue(snapshot([], { queued: [prompt] }))
    const getImage = vi.fn().mockResolvedValue(link())
    const session = chatSessionWith({ getImage, attach })
    await session.attach(true)
    const { imageGeneration, previewGeneration } = session
    await session.imageUrl(id)
    session.applyEvent({ type: 'queue', messages: [prompt] })
    const queued = session.imageRevision(id)
    expect(queued).toBeGreaterThan(0)
    expect(session.storedUrl(id)).toBeUndefined()
    await session.imageUrl(id)
    session.applyEvent({ type: 'message', message: prompt })
    expect(session.seqOf(prompt.id)).toBe(0)
    const promoted = session.imageRevision(id)
    expect(promoted).toBeGreaterThan(queued)
    expect(session.storedUrl(id)).toBeUndefined()
    let finish!: (image: ImageLink) => void
    getImage.mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
    const stale = session.imageUrl(id)
    await afterFrame()
    session.applyEvent({ type: 'queue', messages: [] })
    expect(session.imageRevision(id)).toBeGreaterThan(promoted)
    const url = await session.imageUrl(id)
    finish(link('c'))
    await expect(stale).rejects.toThrow()
    expect(session.storedUrl(id)).toBe(url)
    expect(session.storedError(id)).toBeUndefined()
    expect(getImage).toHaveBeenCalledTimes(4)
    session.applyEvent({ type: 'removed', message_id: prompt.id })
    expect(session.storedUrl(id)).toBeUndefined()
    expect(session.imageRevision(id)).toBe(0)
    expect(session.imageGeneration).toBe(imageGeneration)
    expect(session.previewGeneration).toBe(previewGeneration)
    session.dispose()
  })

  it('applies reset after attach without restoring revoked images', async (): Promise<void> => {
    const { api, session, respond, event, dispose, assertDrained } = await orderedSession()
    const kept = userMessage('first', 'keep')
    const prompt = userMessage('u', 'pictures')
    const stored = 'u:1:0'
    const pending = 'u:2:0'
    for (const id of [stored, pending]) {
      prompt.parts.push({ type: 'image', name: null, id, mime: 'image/png', data: '', size: 12 })
    }
    const prose = assistantMessage('m', [textPart('![](a) ![](b)')], { time_end: 1 })
    const preview = markdownImageId('m', 0, 'a')
    const pendingPreview = markdownImageId('m', 0, 'b')
    const page = { more_before: true, start_seq: 1 }
    const result = { snapshot: snapshot([kept, prompt, prose], page) }
    const reset: SessionEvent = { type: 'reset', messages: [kept], total_messages: 2, ...page }
    const lateStored = pendingLink()
    const latePreview = pendingLink()
    const getImage = vi.spyOn(api, 'getImage').mockImplementation((_, id) => {
      if (id === pending) return lateStored.promise
      if (id === pendingPreview) return latePreview.promise
      return Promise.resolve(link(id === stored ? '1' : '2', 12))
    })
    try {
      const attaching = Promise.allSettled([session.attach(true)])
      await event(reset) // Old order: ignored until the snapshot, never replayed.
      await respond('attach', result)
      expect(session.seqOf(prompt.id)).toBe(2)
      expect(session.seqOf(prose.id)).toBe(3)
      expect((await attaching)[0].status).toBe('fulfilled')
      const old = await session.imageUrl(stored)
      const oldPreview = await session.markdownImageUrl('m', 0, 'a')
      expect(session.storedUrl(stored) === old && session.previewUrl(preview) === oldPreview).toBe(true)
      const { imageGeneration, previewGeneration } = session
      const inflight = Promise.allSettled([session.imageUrl(pending), session.markdownImageUrl('m', 0, 'b')])
      expect(getImage.mock.calls.length).toBe(4)
      const loading = session.loadOlder()
      expect(session.loadingOlder).toBe(true)
      await event(reset)
      expect(session.loadingOlder).toBe(false)
      expect(session.imageGeneration).toBeGreaterThan(imageGeneration)
      expect(session.previewGeneration).toBeGreaterThan(previewGeneration)
      expect(session.storedUrl(stored) === undefined && session.previewUrl(preview) === undefined).toBe(true)
      // The first id still matches. Neither this page nor a successful late link can rebind the old view.
      await respond('messages', {
        messages: [userMessage('late', 'old')],
        start_seq: 0,
        end_seq: 1,
        more_before: false,
      })
      await loading
      lateStored.resolve(link('3'))
      latePreview.resolve(link('4'))
      expect((await inflight).every(({ status }) => status === 'rejected')).toBe(true)
      session.storedFailed(stored, old, imageGeneration)
      session.previewDecodeFailed(preview, oldPreview, previewGeneration)
      expect(session.storedUrl(pending) === undefined).toBe(true)
      expect(session.previewUrl(pendingPreview) === undefined).toBe(true)
      expect(session.storedError(stored) === undefined && session.previewError(preview) === undefined).toBe(
        true,
      )
      expect(session.seqOf(kept.id)).toBe(1)
      expect(session.seqOf('late') === undefined && session.seqOf(prompt.id) === undefined).toBe(true)
      expect(session.seqOf(prose.id) === undefined).toBe(true)
      expect(session.totalMessages).toBe(2)
      // No fresh request is needed to demonstrate revocation. An unbound Markdown load never leaves the client.
      const [refused] = await Promise.allSettled([session.markdownImageUrl('m', 0, 'a')])
      expect(
        refused.status === 'rejected' &&
          refused.reason instanceof RefError &&
          refused.reason.code === 'preview_unbound',
      ).toBe(true)
      expect(getImage.mock.calls.length).toBe(4)

      const syncing = Promise.allSettled([session.resync()])
      await respond('attach', result)
      expect(session.seqOf(prompt.id)).toBe(2)
      await event(reset)
      expect((await syncing)[0].status).toBe('fulfilled')
      expect(session.seqOf(prompt.id) === undefined && session.seqOf(prose.id) === undefined).toBe(true)
      expect(session.storedUrl(stored) === undefined && session.previewUrl(preview) === undefined).toBe(true)
      expect(getImage.mock.calls.length).toBe(4)
      assertDrained()
    } finally {
      lateStored.resolve(link())
      latePreview.resolve(link())
      getImage.mockRestore()
      dispose()
    }
  })

  it('refuses absent stored bindings before loading or retrying', async (): Promise<void> => {
    const { session, api } = setup()
    const mid = 'a:b:c'
    const stub = (id: string) => ({ id, mime: 'image/png', data: '', size: 1024 })
    const tool = { ...toolPart('call', 'done'), images: [stub('m:0:0'), stub('m:0:1')] }
    const reply = assistantMessage('m', [tool], {
      goal_context: { text: 'goal', images: [stub('m:g:0')] },
    })
    const queued = pictureMessage('q')
    const getImage = vi.fn().mockResolvedValue(link())
    Object.assign(api, { getImage })
    api.attach.mockResolvedValue(snapshot([pictureMessage(mid, 2), reply], { queued: [queued] }))
    const viewer = new AbortController()
    const refuse = async (id: string) => {
      const before = getImage.mock.calls.length
      expect(session.storedImagesEnabled).toBe(true)
      for (const retry of [false, true]) {
        for (const signal of [undefined, viewer.signal]) {
          expect(await unbound(session.imageUrl(id, retry, signal))).toBe(true)
        }
      }
      expect(getImage.mock.calls.length).toBe(before)
      expect(session.storedUrl(id) === undefined && session.storedError(id) === undefined).toBe(true)
    }
    const accept = async (id: string) => {
      const before = getImage.mock.calls.length
      expect((await session.imageUrl(id)).length).toBeGreaterThan(0)
      expect(getImage.mock.calls.length).toBe(before + 1)
    }
    try {
      await session.attach(true)
      expect(session.seqOf(mid)).toBe(0)
      await accept(`${mid}:2:0`)
      session.applyEvent({ type: 'message', message: pictureMessage(mid) })
      await refuse(`${mid}:2:0`)
      await accept(`${mid}:1:0`)
      await refuse('unknown:1:0')
      await refuse(`${mid}:1`)
      await refuse(`${mid}:x:0`)
      const aborted = new AbortController()
      aborted.abort()
      expect(await unbound(session.imageUrl(`${mid}:2:0`, true, aborted.signal))).toBe(true)
      await accept('m:0:1')
      session.applyEvent({
        type: 'part',
        message_id: 'm',
        index: 0,
        part: { ...tool, images: [stub('m:0:0')] },
      })
      await refuse('m:0:1')
      await accept('m:0:0')
      await accept('m:g:0')
      session.applyEvent({ type: 'removed', message_id: 'm' })
      await refuse('m:g:0')
      await refuse('m:0:0')
      await accept('q:1:0')
      session.applyEvent({ type: 'queue', messages: [] })
      await refuse('q:1:0')
      session.applyEvent({ type: 'queue', messages: [queued] })
      session.applyEvent({ type: 'reset', messages: [], start_seq: 0, total_messages: 0, more_before: false })
      await refuse(`${mid}:1:0`)
      await accept('q:1:0')
      session.applyEvent({ type: 'message', message: queued })
      session.applyEvent({ type: 'queue', messages: [] })
      expect(session.seqOf('q')).toBe(0)
      await accept('q:1:0')

      session.setWindowSize(1)
      api.attach.mockResolvedValue(snapshot([pictureMessage('last')], { start_seq: 2, more_before: true }))
      const messagesBefore = vi.fn()
      for (const start of [1, 0]) {
        messagesBefore.mockResolvedValueOnce({
          messages: [pictureMessage(`page${start}`)],
          start_seq: start,
          end_seq: start + 1,
          more_before: start > 0,
        })
      }
      Object.assign(api, { messagesBefore })
      await session.attach(true)
      await accept('last:1:0')
      await session.loadOlder()
      expect(session.seqOf('last')).toBe(2)
      await session.loadOlder()
      expect(session.seqOf('last') === undefined).toBe(true)
      await refuse('last:1:0')
      await accept('page0:1:0')
    } finally {
      viewer.abort()
      session.dispose()
    }
  })

  it('accepts a fresh page at the same anchor', async (): Promise<void> => {
    const wire = await orderedSession()
    const { session } = wire
    const kept = userMessage('first', 'keep')
    const page = { start_seq: 1, more_before: true }
    const older = (mid: string) => ({
      messages: [pictureMessage(mid)],
      start_seq: 0,
      end_seq: 1,
      more_before: false,
    })
    const getImage = vi.spyOn(wire.api, 'getImage').mockResolvedValue(link())
    try {
      const attached = Promise.allSettled([session.attach(true)])
      await wire.respond('attach', { snapshot: snapshot([kept, pictureMessage('u')], page) })
      expect((await attached)[0].status).toBe('fulfilled')
      expect((await session.imageUrl('u:1:0')).length).toBeGreaterThan(0)
      const old = session.loadOlder()
      const first = wire.take('messages')
      await wire.event({ type: 'reset', messages: [kept], total_messages: 2, ...page })
      expect(session.loadingOlder).toBe(false)
      await wire.answer(first, older('late'))
      await old
      expect(session.seqOf('late') === undefined && session.seqOf('u') === undefined).toBe(true)
      expect(session.seqOf(kept.id)).toBe(1)
      expect(session.hasOlder).toBe(true)
      expect(session.storedUrl('u:1:0') === undefined).toBe(true)
      expect(await unbound(session.imageUrl('late:1:0'))).toBe(true)
      expect(await unbound(session.imageUrl('u:1:0'))).toBe(true)
      expect(getImage.mock.calls.length).toBe(1)
      const fresh = session.loadOlder()
      const second = wire.take('messages')
      expect(second !== first).toBe(true)
      await wire.answer(second, older('fresh'))
      await fresh
      expect(session.seqOf('fresh')).toBe(0)
      expect(session.seqOf(kept.id)).toBe(1)
      expect(session.hasOlder).toBe(false)
      expect((await session.imageUrl('fresh:1:0')).length).toBeGreaterThan(0)
      expect(await unbound(session.imageUrl('late:1:0', true))).toBe(true)
      expect(getImage.mock.calls.length).toBe(2)
      expect(getImage.mock.calls[1]?.[1] === 'fresh:1:0').toBe(true)
      wire.assertDrained()
    } finally {
      getImage.mockRestore()
      wire.dispose()
    }
  })

  it('late decode cannot poison identical nonempty renewed links', async (): Promise<void> => {
    const { session, api } = setup()
    const prose = assistantMessage('m', [textPart('![](a)')], { time_end: 1 })
    api.attach.mockResolvedValue(snapshot([pictureMessage('u'), prose]))
    const stored = 'u:1:0'
    const preview = markdownImageId('m', 0, 'a')
    const getImage = vi.fn((_sid: string, id: string) => Promise.resolve(link(id === stored ? '1' : '2')))
    Object.assign(api, { getImage })
    const load = () => Promise.all([session.imageUrl(stored), session.markdownImageUrl('m', 0, 'a')])
    try {
      await session.attach(true)
      const { imageGeneration, previewGeneration } = session
      const [url, markdown] = await load()
      expect(Boolean(url && markdown)).toBe(true)
      await session.resync()
      expect(session.imageGeneration).toBeGreaterThan(imageGeneration)
      expect(session.previewGeneration).toBeGreaterThan(previewGeneration)
      expect(session.storedUrl(stored) === undefined && session.previewUrl(preview) === undefined).toBe(true)
      const [renewed, renewedMarkdown] = await load()
      expect(renewed === url && renewedMarkdown === markdown).toBe(true)
      const intact = () => {
        expect(session.storedUrl(stored) === url && session.previewUrl(preview) === markdown).toBe(true)
        expect(session.storedError(stored) === undefined && session.previewError(preview) === undefined).toBe(
          true,
        )
        expect(getImage.mock.calls.length).toBe(4)
      }
      intact()
      session.storedFailed(stored, url, imageGeneration)
      session.previewDecodeFailed(preview, markdown, previewGeneration)
      intact()
      session.storedFailed(stored, url, session.imageGeneration)
      expect(session.storedUrl(stored) === undefined).toBe(true)
      expect(session.storedError(stored)).toBe('preview_unavailable')
      expect(session.previewUrl(preview) === markdown && session.previewError(preview) === undefined).toBe(
        true,
      )
      session.previewDecodeFailed(preview, markdown, session.previewGeneration)
      expect(session.previewUrl(preview) === undefined).toBe(true)
      expect(session.previewError(preview)).toBe('preview_unavailable')
      expect(session.storedError(stored)).toBe('preview_unavailable')
      expect(getImage.mock.calls.length).toBe(4)
    } finally {
      session.dispose()
    }
  })

  it.each([true, false])(
    'decode guards use only their own generation (stored only: %s)',
    async (storedOnly: boolean): Promise<void> => {
      const { session, api } = setup()
      const prose = assistantMessage('m', [textPart('![](a)')], { time_end: 1 })
      api.attach.mockResolvedValue(snapshot([pictureMessage('u'), prose]))
      const stored = 'u:1:0'
      const preview = markdownImageId('m', 0, 'a')
      const getImage = vi.fn((_sid: string, id: string) => Promise.resolve(link(id === stored ? '1' : '2')))
      Object.assign(api, { getImage })
      const loadPreview = () => session.markdownImageUrl('m', 0, 'a')
      try {
        await session.attach(true)
        const { generation, imageGeneration, previewGeneration } = session
        expect(imageGeneration).toBe(previewGeneration)
        const [url, markdown] = await Promise.all([session.imageUrl(stored), loadPreview()])
        expect(Boolean(url && markdown && url !== markdown)).toBe(true)
        const caches = (hasStored: boolean, hasPreview: boolean) => {
          expect(session.storedUrl(stored) === (hasStored ? url : undefined)).toBe(true)
          expect(session.previewUrl(preview) === (hasPreview ? markdown : undefined)).toBe(true)
          expect(
            session.storedError(stored) === undefined && session.previewError(preview) === undefined,
          ).toBe(true)
        }
        caches(true, true)
        expect(getImage.mock.calls.length).toBe(2)
        if (storedOnly) session.invalidateStoredImages()
        else session.invalidateImagePreviews()
        expect(session.generation).toBe(generation)
        expect(session.imageGeneration).toBe(imageGeneration + (storedOnly ? 1 : 0))
        expect(session.previewGeneration).toBe(previewGeneration + (storedOnly ? 0 : 1))
        expect(session.imageGeneration !== session.previewGeneration).toBe(true)
        caches(!storedOnly, storedOnly)
        if (storedOnly) expect((await session.imageUrl(stored)) === url).toBe(true)
        else expect((await loadPreview()) === markdown).toBe(true)
        expect(getImage.mock.calls.length).toBe(3)
        expect(getImage.mock.calls[2]?.[1] === (storedOnly ? stored : preview)).toBe(true)
        caches(true, true)

        // The stale generation is still current for the other kind of picture.
        if (storedOnly) session.storedFailed(stored, url, imageGeneration)
        else session.previewDecodeFailed(preview, markdown, previewGeneration)
        caches(true, true)
        if (storedOnly) {
          session.storedFailed(stored, url, session.imageGeneration)
          expect(session.storedUrl(stored) === undefined).toBe(true)
          expect(session.storedError(stored)).toBe('preview_unavailable')
          expect(
            session.previewUrl(preview) === markdown && session.previewError(preview) === undefined,
          ).toBe(true)
          session.previewDecodeFailed(preview, markdown, previewGeneration)
        } else {
          session.previewDecodeFailed(preview, markdown, session.previewGeneration)
          expect(session.previewUrl(preview) === undefined).toBe(true)
          expect(session.previewError(preview)).toBe('preview_unavailable')
          expect(session.storedUrl(stored) === url && session.storedError(stored) === undefined).toBe(true)
          session.storedFailed(stored, url, imageGeneration)
        }
        expect(session.storedUrl(stored) === undefined && session.previewUrl(preview) === undefined).toBe(
          true,
        )
        expect(session.storedError(stored)).toBe('preview_unavailable')
        expect(session.previewError(preview)).toBe('preview_unavailable')
        expect(getImage.mock.calls.length).toBe(3)
      } finally {
        session.dispose()
      }
    },
  )

  it('rejects a late response on reset and ignores stale errors on the same URL after resync', async (): Promise<void> => {
    const { api, session } = setup()
    const late = pendingLink()
    const getImage = vi.fn().mockResolvedValue(link()).mockReturnValueOnce(late.promise)
    Object.assign(api, { getImage })
    api.attach.mockResolvedValue(snapshot([pictureMessage('u1')]))
    try {
      await session.attach(true)
      const id = 'u1:1:0'
      const old = Promise.allSettled([session.imageUrl(id)])
      expect(getImage.mock.calls.length).toBe(1)
      session.applyEvent({ type: 'reset', messages: [], more_before: false, total_messages: 0, start_seq: 0 })
      late.resolve(link('d'))
      expect((await old)[0].status).toBe('rejected')
      expect(session.storedUrl(id) === undefined).toBe(true)
      expect(await unbound(session.imageUrl(id))).toBe(true)
      expect(await unbound(session.imageUrl(id, true))).toBe(true)
      expect(getImage.mock.calls.length).toBe(1)
      await session.resync()
      const url = await session.imageUrl(id)
      expect(url.length).toBeGreaterThan(0)
      const generation = session.imageGeneration
      await session.resync()
      expect(session.storedUrl(id) === undefined).toBe(true)
      expect((await session.imageUrl(id)) === url).toBe(true)
      expect(session.imageGeneration).toBeGreaterThan(generation)
      session.storedFailed(id, url, generation)
      expect(session.storedUrl(id) === url).toBe(true)
      expect(getImage.mock.calls.length).toBe(3)
      session.applyEvent({ type: 'closed' })
      expect(session.storedUrl(id) === undefined).toBe(true)
      expect(session.storedImagesEnabled).toBe(false)
    } finally {
      late.resolve(link())
      session.dispose()
    }
  })

  it('fetches goal files fresh without caching', async () => {
    const { api, session } = setup()
    const file = { type: 'text' as const, path: '/repo/plan.md', bytes: 5, text: 'hello' }
    const getGoalFile = vi.fn().mockResolvedValue(file)
    Object.assign(api, { getGoalFile })
    expect(await session.goalFile('msg_1', 'call_1', '/repo/plan.md')).toEqual(file)
    await session.goalFile('msg_1', 'call_1', '/repo/plan.md')
    expect(getGoalFile).toHaveBeenCalledTimes(2)
    expect(getGoalFile).toHaveBeenLastCalledWith('ses_1', 'msg_1', 'call_1', '/repo/plan.md')
  })

  it('toggles the default folds', () => {
    const { session } = setup()
    session.toggleReasoning()
    session.toggleDetails()
    expect([session.thinkingExpanded, session.detailsExpanded]).toEqual([true, true])
  })
  it('passes windowSize-derived pageSize to attach/resync/loadOlder/loadNewer and trims on detach', async (): Promise<void> => {
    const { api, session } = setup()
    session.setWindowSize(50)
    const messages = Array.from({ length: 50 }, (_, i) => ({
      ...userMessage(`m${150 + i}`, `text ${150 + i}`),
      parts: [
        { type: 'text' as const, text: `text ${150 + i}`, time: 0 },
        { type: 'image' as const, name: null, mime: 'image/png', data: '', id: `m${150 + i}:1:0`, size: 10 },
      ],
    }))
    api.attach.mockResolvedValue(
      snapshot(messages, { more_before: true, start_seq: 150, total_messages: 200 }),
    )
    const getImage = vi.fn().mockResolvedValue(link())
    const messagesBefore = vi.fn().mockResolvedValue({
      messages: Array.from({ length: 50 }, (_, i) => ({
        ...userMessage(`m${100 + i}`, `text ${100 + i}`),
        parts: [
          { type: 'text' as const, text: `text ${100 + i}`, time: 0 },
          {
            type: 'image' as const,
            name: null,
            mime: 'image/png',
            data: '',
            id: `m${100 + i}:1:0`,
            size: 10,
          },
        ],
      })),
      more_before: true,
      start_seq: 100,
      end_seq: 150,
    })
    Object.assign(api, { getImage, messagesBefore })
    await session.attach(true)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, 50)
    await session.imageUrl('m199:1:0')
    expect(getImage).toHaveBeenCalledTimes(1)

    await session.loadOlder()
    expect(messagesBefore).toHaveBeenCalledWith('ses_1', 'm150', 50)
    expect(session.loadedStart).toBe(100)
    expect(session.loadedEnd).toBe(200)
    expect(session.residentCount).toBe(100) // 2 * windowSize = 100

    // Detach trims back to newest pageSize (50) and drops image caches.
    await session.detach()
    expect(session.residentCount).toBe(50)
    expect(session.loadedStart).toBe(150)
    expect(session.storedUrl('m199:1:0')).toBeUndefined()
    await session.attach(true)
    await session.imageUrl('m199:1:0')
    expect(getImage).toHaveBeenCalledTimes(2)
  })

  it('setWindowSize(0) fetches 100 per page without auto-loading all history or evicting', async () => {
    const { api, session } = setup()
    session.setWindowSize(0)
    const messagesRange = vi.fn()
    Object.assign(api, { messagesRange })
    api.attach.mockResolvedValue(
      snapshot([userMessage('m500', 'latest')], { more_before: true, total_messages: 501, start_seq: 500 }),
    )
    await session.attach(true)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, 100)
    expect(messagesRange).not.toHaveBeenCalled()
    expect(session.residentCount).toBe(1)
    await session.detach()
    expect(session.residentCount).toBe(1)
  })

  it('jumps to a message, loads newer pages with head-trimming, and jumps to latest', async () => {
    const { api, session } = setup()
    session.setWindowSize(4) // pageSize=4, effectiveWindow=8
    const tail = Array.from({ length: 4 }, (_, i) => userMessage(`m${16 + i}`, `msg ${16 + i}`))
    api.attach.mockResolvedValue(snapshot(tail, { more_before: true, start_seq: 16, total_messages: 20 }))
    const messagesRange = vi.fn(async (_sid: string, startSeq: number, endSeq: number) => ({
      messages: Array.from({ length: endSeq - startSeq }, (_, i) =>
        userMessage(`m${startSeq + i}`, `msg ${startSeq + i}`),
      ),
      more_before: startSeq > 0,
      start_seq: startSeq,
      end_seq: endSeq,
    }))
    Object.assign(api, { messagesRange })
    await session.attach(true)

    // Target already in window -> zero network calls.
    await session.jumpToMessage(18)
    expect(messagesRange).not.toHaveBeenCalled()

    // Jump to message 5 (0-based seq 4) -> window [2, 6).
    await session.jumpToMessage(5)
    expect(messagesRange).toHaveBeenLastCalledWith('ses_1', 2, 6, 4)
    expect(session.loadedStart).toBe(2)
    expect(session.loadedEnd).toBe(6)
    expect(session.hasOlder).toBe(true)
    expect(session.hasNewer).toBe(true)
    expect(session.seqOf('m4')).toBe(4)

    // Load newer twice: [6, 10) keeps 8; [10, 14) trims head [2, 6).
    expect(await session.loadNewer()).toEqual({ trimmedCount: 0 })
    expect(session.loadedEnd).toBe(10)
    expect(await session.loadNewer()).toEqual({ trimmedCount: 4 })
    expect(session.loadedStart).toBe(6)
    expect(session.loadedEnd).toBe(14)

    // Jump to latest -> [16, 20).
    await session.jumpToLatest()
    expect(api.attach).toHaveBeenLastCalledWith('ses_1', true, 4)
    expect(session.loadedStart).toBe(16)
    expect(session.loadedEnd).toBe(20)
    expect(session.hasNewer).toBe(false)
  })

  it('cancels in-flight jump/newer loads when undo or attach supersedes them', async () => {
    const { api, session } = setup()
    session.setWindowSize(2)
    api.attach.mockResolvedValue(
      snapshot([userMessage('m4', 'tail'), userMessage('m5', 'tail2')], {
        more_before: true,
        start_seq: 4,
        total_messages: 6,
      }),
    )
    let resolveSlow!: (v: unknown) => void
    const messagesRange = vi.fn().mockReturnValue(new Promise((resolve) => (resolveSlow = resolve)))
    const undo = vi.fn().mockResolvedValue({ text: '', images: [] })
    Object.assign(api, { messagesRange, undo })
    await session.attach(true)

    const jumping = session.jumpToMessage(1)
    await session.undo('m5')
    resolveSlow({ messages: [userMessage('m0', 'stale')], more_before: false, start_seq: 0, end_seq: 2 })
    await jumping
    expect(session.loadedStart).toBe(4)
    expect(session.jumping).toBe(false)
  })

  it('retries jumpToMessage from targetSeq when the first range page is byte-truncated before targetSeq', async () => {
    const { api, session } = setup()
    session.setWindowSize(200)
    const tail = Array.from({ length: 10 }, (_, i) => userMessage(`m${4990 + i}`, `msg ${4990 + i}`))
    api.attach.mockResolvedValue(snapshot(tail, { more_before: true, start_seq: 4990, total_messages: 5000 }))

    let resolveFirst!: (v: unknown) => void
    let resolveRetry!: (v: unknown) => void
    const messagesRange = vi
      .fn()
      .mockReturnValueOnce(new Promise((resolve) => (resolveFirst = resolve)))
      .mockReturnValueOnce(new Promise((resolve) => (resolveRetry = resolve)))
    Object.assign(api, { messagesRange })
    await session.attach(true)

    const jumping = session.jumpToMessage(4259)
    expect(session.jumping).toBe(true)
    expect(messagesRange).toHaveBeenCalledTimes(1)
    expect(messagesRange).toHaveBeenNthCalledWith(1, 'ses_1', 4158, 4358, 200)

    // Simulate server PAGE_BYTES truncation: returns only [4158, 4167), omitting targetSeq = 4258.
    resolveFirst({
      messages: Array.from({ length: 9 }, (_, i) => userMessage(`m${4158 + i}`, `msg ${4158 + i}`)),
      more_before: true,
      start_seq: 4158,
      end_seq: 4167,
    })
    await vi.waitFor(() => expect(messagesRange).toHaveBeenCalledTimes(2))
    expect(session.jumping).toBe(true)
    expect(messagesRange).toHaveBeenNthCalledWith(2, 'ses_1', 4258, 4458, 200)

    resolveRetry({
      messages: Array.from({ length: 10 }, (_, i) => userMessage(`m${4258 + i}`, `msg ${4258 + i}`)),
      more_before: true,
      start_seq: 4258,
      end_seq: 4268,
    })
    await jumping

    expect(session.jumping).toBe(false)
    expect(session.loadedStart).toBe(4258)
    expect(session.loadedEnd).toBe(4268)
    expect(session.seqOf('m4258')).toBe(4258)
  })

  it('keeps totalMessages and hasNewer when loadNewer gets a byte-truncated page before endSeq', async () => {
    const { api, session } = setup()
    session.setWindowSize(4) // pageSize=4, effectiveWindow=8
    const tail = Array.from({ length: 4 }, (_, i) => userMessage(`m${8 + i}`, `msg ${8 + i}`))
    api.attach.mockResolvedValue(snapshot(tail, { more_before: true, start_seq: 8, total_messages: 12 }))
    const messagesRange = vi
      .fn()
      // Initial jumpToMessage(1) -> [0, 4)
      .mockResolvedValueOnce({
        messages: Array.from({ length: 4 }, (_, i) => userMessage(`m${i}`, `msg ${i}`)),
        more_before: false,
        start_seq: 0,
        end_seq: 4,
      })
      // First loadNewer [4, 8): 1 MiB byte cap returns only 2 messages [4, 6), end_seq = 6 < 8
      .mockResolvedValueOnce({
        messages: [userMessage('m4', 'msg 4'), userMessage('m5', 'msg 5')],
        more_before: true,
        start_seq: 4,
        end_seq: 6,
      })
      // Second loadNewer [6, 10): returns [6, 10)
      .mockResolvedValueOnce({
        messages: Array.from({ length: 4 }, (_, i) => userMessage(`m${6 + i}`, `msg ${6 + i}`)),
        more_before: true,
        start_seq: 6,
        end_seq: 10,
      })
      // Final loadNewer [10, 12): returns [10, 12)
      .mockResolvedValueOnce({
        messages: [userMessage('m10', 'msg 10'), userMessage('m11', 'msg 11')],
        more_before: true,
        start_seq: 10,
        end_seq: 12,
      })
    Object.assign(api, { messagesRange })
    await session.attach(true)

    await session.jumpToMessage(1)
    expect(session.loadedStart).toBe(0)
    expect(session.loadedEnd).toBe(4)
    expect(session.totalMessages).toBe(12)
    expect(session.hasNewer).toBe(true)

    await session.loadNewer()
    expect(messagesRange).toHaveBeenNthCalledWith(2, 'ses_1', 4, 8, 4)
    expect(session.loadedEnd).toBe(6)
    expect(session.totalMessages).toBe(12)
    expect(session.hasNewer).toBe(true)

    await session.loadNewer()
    expect(messagesRange).toHaveBeenNthCalledWith(3, 'ses_1', 6, 10, 4)
    expect(session.loadedEnd).toBe(10)
    expect(session.totalMessages).toBe(12)
    expect(session.hasNewer).toBe(true)

    await session.loadNewer()
    expect(messagesRange).toHaveBeenNthCalledWith(4, 'ses_1', 10, 12, 2)
    expect(session.loadedEnd).toBe(12)
    expect(session.totalMessages).toBe(12)
    expect(session.hasNewer).toBe(false)
  })

  it('clamps totalMessages to loadedEnd when loadNewer receives an empty page', async () => {
    const { api, session } = setup()
    session.setWindowSize(4)
    const tail = Array.from({ length: 4 }, (_, i) => userMessage(`m${8 + i}`, `msg ${8 + i}`))
    api.attach.mockResolvedValue(snapshot(tail, { more_before: true, start_seq: 8, total_messages: 12 }))
    const messagesRange = vi
      .fn()
      .mockResolvedValueOnce({
        messages: Array.from({ length: 4 }, (_, i) => userMessage(`m${i}`, `msg ${i}`)),
        more_before: false,
        start_seq: 0,
        end_seq: 4,
      })
      .mockResolvedValueOnce({
        messages: [],
        more_before: true,
        start_seq: 4,
        end_seq: 4,
      })
    Object.assign(api, { messagesRange })
    await session.attach(true)
    await session.jumpToMessage(1)
    expect(session.hasNewer).toBe(true)

    await session.loadNewer()
    expect(session.loadedEnd).toBe(4)
    expect(session.totalMessages).toBe(4)
    expect(session.hasNewer).toBe(false)
  })

  it('jumpToLatest fetches authoritative attach snapshot and drops superseded responses', async () => {
    const { api, session } = setup()
    session.setWindowSize(4)
    api.attach.mockResolvedValueOnce(
      snapshot(
        Array.from({ length: 4 }, (_, i) => userMessage(`m${6 + i}`, `msg ${6 + i}`)),
        { more_before: true, start_seq: 6, total_messages: 10 },
      ),
    )
    const messagesRange = vi.fn().mockResolvedValueOnce({
      messages: Array.from({ length: 4 }, (_, i) => userMessage(`m${i}`, `msg ${i}`)),
      more_before: false,
      start_seq: 0,
      end_seq: 4,
    })
    Object.assign(api, { messagesRange })
    await session.attach(true)
    await session.jumpToMessage(1)
    expect(session.totalMessages).toBe(10)
    expect(session.hasNewer).toBe(true)
    const prevGeneration = session.generation

    // Server has grown to 15 messages and attach returns a byte-capped 2-message tail [13, 15).
    api.attach.mockResolvedValueOnce(
      snapshot([userMessage('m13', 'msg 13'), userMessage('m14', 'msg 14')], {
        more_before: true,
        start_seq: 13,
        total_messages: 15,
      }),
    )
    await session.jumpToLatest()
    expect(api.attach).toHaveBeenLastCalledWith('ses_1', true, 4)
    expect(messagesRange).toHaveBeenCalledTimes(1) // jumpToLatest did not call messagesRange
    expect(session.loadedStart).toBe(13)
    expect(session.loadedEnd).toBe(15)
    expect(session.totalMessages).toBe(15)
    expect(session.hasNewer).toBe(false)
    expect(session.jumping).toBe(false)
    expect(session.generation).toBe(prevGeneration + 1)
    expect(session.seqOf('m14')).toBe(14)

    // Concurrent cancellation: supersede in-flight jumpToLatest with undo.
    messagesRange.mockResolvedValueOnce({
      messages: Array.from({ length: 4 }, (_, i) => userMessage(`m${i}`, `msg ${i}`)),
      more_before: false,
      start_seq: 0,
      end_seq: 4,
    })
    await session.jumpToMessage(1)
    let resolveStaleAttach!: (v: unknown) => void
    api.attach.mockReturnValueOnce(new Promise((resolve) => (resolveStaleAttach = resolve)))
    const undo = vi.fn().mockResolvedValue({ text: '', images: [] })
    Object.assign(api, { undo })
    const jumping = session.jumpToLatest()
    expect(session.jumping).toBe(true)
    await session.undo('m3')
    expect(session.jumping).toBe(false)
    resolveStaleAttach(
      snapshot([userMessage('stale', 'stale')], { more_before: false, start_seq: 0, total_messages: 999 }),
    )
    await jumping
    expect(session.totalMessages).toBe(15)
    expect(session.loadedStart).toBe(0)
    expect(session.jumping).toBe(false)
  })

  it('records newerError and clears jumping when jumpToLatest fails', async () => {
    const { api, session } = setup()
    session.setWindowSize(4)
    api.attach.mockResolvedValueOnce(
      snapshot(
        Array.from({ length: 4 }, (_, i) => userMessage(`m${6 + i}`, `msg ${6 + i}`)),
        { more_before: true, start_seq: 6, total_messages: 10 },
      ),
    )
    const messagesRange = vi.fn().mockResolvedValueOnce({
      messages: Array.from({ length: 4 }, (_, i) => userMessage(`m${i}`, `msg ${i}`)),
      more_before: false,
      start_seq: 0,
      end_seq: 4,
    })
    Object.assign(api, { messagesRange })
    await session.attach(true)
    await session.jumpToMessage(1)

    api.attach.mockRejectedValueOnce(new Error('offline'))
    await session.jumpToLatest()
    expect(session.newerError).toBe('offline')
    expect(session.jumping).toBe(false)
    expect(session.hasNewer).toBe(true)
  })

  it('does not call api.attach when jumpToLatest is called while detached', async () => {
    const { api, session } = setup()
    session.setWindowSize(4)
    api.attach.mockResolvedValueOnce(
      snapshot(
        Array.from({ length: 4 }, (_, i) => userMessage(`m${6 + i}`, `msg ${6 + i}`)),
        { more_before: true, start_seq: 6, total_messages: 10 },
      ),
    )
    const messagesRange = vi.fn().mockResolvedValueOnce({
      messages: Array.from({ length: 4 }, (_, i) => userMessage(`m${i}`, `msg ${i}`)),
      more_before: false,
      start_seq: 0,
      end_seq: 4,
    })
    Object.assign(api, { messagesRange })
    await session.attach(true)
    await session.jumpToMessage(1)
    await session.detach()
    expect(session.attachment).toBe('detached')
    expect(session.hasNewer).toBe(true)
    expect(api.attach).toHaveBeenCalledTimes(1)

    await session.jumpToLatest()
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(session.jumping).toBe(false)
    expect(session.hasNewer).toBe(true)
  })

  it('tracks pendingScrollSeq across jumpToMessage and clears it on attach, resync, jumpToLatest, and dispose', async () => {
    const { api, session } = setup()
    const messagesRange = vi.fn().mockResolvedValue({
      messages: [userMessage('m0', 'zero')],
      more_before: false,
      start_seq: 0,
      end_seq: 1,
    })
    Object.assign(api, { messagesRange })
    session.setWindowSize(2)
    api.attach.mockResolvedValue(
      snapshot([userMessage('m2', 'two'), userMessage('m3', 'three')], {
        more_before: true,
        start_seq: 2,
        total_messages: 4,
      }),
    )
    await session.attach(true)

    session.requestScrollToSeq(0)
    expect(session.pendingScrollSeq).toBe(0)
    await session.jumpToMessage(1)
    expect(session.pendingScrollSeq).toBe(0)
    expect(session.consumePendingScrollSeq()).toBe(0)
    expect(session.pendingScrollSeq).toBeUndefined()

    session.requestScrollToSeq(1)
    await session.jumpToLatest()
    expect(session.pendingScrollSeq).toBeUndefined()

    session.requestScrollToSeq(2)
    await session.resync()
    expect(session.pendingScrollSeq).toBeUndefined()

    session.requestScrollToSeq(3)
    await session.attach(true)
    expect(session.pendingScrollSeq).toBeUndefined()

    session.requestScrollToSeq(1)
    session.dispose()
    expect(session.pendingScrollSeq).toBeUndefined()
  })

  it('resolveMessageSeq resolves seq, messageId, and toolMatch via in-window, olderMeta, and legacy scans', async () => {
    const { api, session } = setup()
    session.setWindowSize(4)
    const layoutMeta = (seq: number, id: string, tool?: string): MessageLayoutMeta => ({
      seq,
      id,
      role: tool ? 'assistant' : 'user',
      source_kind: 'human',
      has_error: false,
      parts: tool
        ? [
            {
              kind: 'tool',
              chars: 0,
              lines: 0,
              code_blocks: 0,
              code_lines: 0,
              tables: 0,
              tool,
              tool_lines: 0,
            },
          ]
        : [{ kind: 'text', chars: 2, lines: 1, code_blocks: 0, code_lines: 0, tables: 0, tool_lines: 0 }],
    })
    const peerTool = (name: string, meta: Record<string, string>, output: string): Part => ({
      ...toolPart('c1', 'done'),
      name,
      meta,
      output,
    })

    api.attach.mockResolvedValueOnce(
      snapshot(
        [
          userMessage('m4', 'four'),
          assistantMessage('m5', [peerTool('send_message', { message_id: 'msg_in_window' }, 'ok')]),
        ],
        {
          more_before: true,
          start_seq: 4,
          total_messages: 6,
          layout_metas: [
            layoutMeta(0, 'm0'),
            layoutMeta(1, 'm1', 'create_session'),
            layoutMeta(2, 'm2', 'send_message'),
            layoutMeta(3, 'm3', 'resume_session'),
          ],
        },
      ),
    )
    const messagesRange = vi.fn(async (_id: string, start: number, end: number) => {
      if (start <= 3 && end > 3) {
        return {
          messages: [
            assistantMessage('m3', [peerTool('resume_session', {}, 'Resumed (message id msg_older)')]),
          ],
          more_before: true,
          start_seq: 3,
          end_seq: 4,
        }
      }
      return {
        messages: [
          assistantMessage('m1', [peerTool('create_session', { session_id: 'ses_child' }, 'Created')]),
          assistantMessage('m2', [peerTool('send_message', { message_id: 'msg_two' }, 'Delivered')]),
        ],
        more_before: true,
        start_seq: 1,
        end_seq: 3,
      }
    })
    Object.assign(api, { messagesRange })
    await session.attach(true)

    await expect(session.resolveMessageSeq({ seq: 2 })).resolves.toBe(2)
    await expect(session.resolveMessageSeq({ messageId: 'm4' })).resolves.toBe(4)
    await expect(session.resolveMessageSeq({ messageId: 'm1' })).resolves.toBe(1)
    await expect(
      session.resolveMessageSeq({ toolMatch: { kind: 'peer_msg', needle: 'msg_in_window' } }),
    ).resolves.toBe(5)
    expect(messagesRange).not.toHaveBeenCalled()

    await expect(
      session.resolveMessageSeq({ toolMatch: { kind: 'peer_msg', needle: 'msg_older' } }),
    ).resolves.toBe(3)
    expect(messagesRange).toHaveBeenCalledTimes(1)
    await expect(
      session.resolveMessageSeq({ toolMatch: { kind: 'spawn_child', needle: 'ses_child' } }),
    ).resolves.toBe(1)
    expect(messagesRange).toHaveBeenCalledTimes(2) // probes candidate 1 (0, 2)
    await expect(
      session.resolveMessageSeq({ toolMatch: { kind: 'peer_msg', needle: 'missing' } }),
    ).resolves.toBeUndefined()

    // Legacy backend without layout_metas falls back to bounded backward scan (max 8 requests).
    api.attach.mockResolvedValueOnce(
      snapshot([userMessage('m40', 'forty')], { more_before: true, start_seq: 40, total_messages: 41 }),
    )
    messagesRange.mockReset().mockImplementation(async (_id: string, start: number, end: number) => ({
      messages: Array.from({ length: end - start }, (_, i) =>
        userMessage(`m${start + i}`, `msg ${start + i}`),
      ),
      more_before: start > 0,
      start_seq: start,
      end_seq: end,
    }))
    await session.attach(true)
    await expect(session.resolveMessageSeq({ messageId: 'm0' })).resolves.toBeUndefined()
    expect(messagesRange).toHaveBeenCalledTimes(8)
  })

  it('forces foreground=false and makes write actions no-ops in readonly mode', async () => {
    const sessionInfo = info({ id: 'ses_ro' })
    const api = {
      attach: vi.fn().mockResolvedValue(snapshot([userMessage('u1', 'hi')], { info: sessionInfo })),
      detach: vi.fn().mockResolvedValue(undefined),
      prompt: vi.fn().mockResolvedValue({ queued: false, message_id: 'm1' }),
      undo: vi.fn().mockResolvedValue({ text: '', images: [] }),
      abort: vi.fn().mockResolvedValue(undefined),
      retryNow: vi.fn().mockResolvedValue(true),
      runToolNow: vi.fn().mockResolvedValue(true),
      permissionReply: vi.fn().mockResolvedValue(undefined),
      questionReply: vi.fn().mockResolvedValue(undefined),
      getGoalFile: vi.fn().mockResolvedValue({
        type: 'text',
        path: '/repo/plan.md',
        bytes: 4,
        text: 'plan',
      }),
    }
    const session = new ChatSession(
      'ses_ro',
      { api: () => api as unknown as RefApi, notify: vi.fn(), draftRestored: vi.fn(), readonly: () => true },
      sessionInfo,
    )
    await session.attach(true)
    expect(api.attach).toHaveBeenCalledWith('ses_ro', false, DEFAULT_MESSAGE_WINDOW_SIZE)
    expect(session.attachment).toBe('watching')

    await session.setForeground(true)
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.detach).not.toHaveBeenCalled()
    expect(session.attachment).toBe('watching')

    await session.resync()
    expect(api.attach).toHaveBeenLastCalledWith('ses_ro', false, DEFAULT_MESSAGE_WINDOW_SIZE)

    await session.send('hello')
    await session.undo('u1')
    await session.stop()
    await expect(session.retryNow()).resolves.toBe(false)
    await expect(session.runDelayedTool('c1')).resolves.toBe(false)
    await session.answerPermission('p1', true, false)
    await session.answerQuestion('q1', [['A']])
    expect(api.prompt).not.toHaveBeenCalled()
    expect(api.undo).not.toHaveBeenCalled()
    expect(api.abort).not.toHaveBeenCalled()
    expect(api.retryNow).not.toHaveBeenCalled()
    expect(api.runToolNow).not.toHaveBeenCalled()
    expect(api.permissionReply).not.toHaveBeenCalled()
    expect(api.questionReply).not.toHaveBeenCalled()

    await expect(session.goalFile('msg_1', 'call_1', '/repo/plan.md')).resolves.toEqual({
      type: 'text',
      path: '/repo/plan.md',
      bytes: 4,
      text: 'plan',
    })
    expect(api.getGoalFile).toHaveBeenCalledWith('ses_ro', 'msg_1', 'call_1', '/repo/plan.md')
  })

  it('stops RAF flushing on empty deltas, detach, dispose, and ignores detached chat deltas', async () => {
    const callbacks = new Map<number, FrameRequestCallback>()
    let nextRafId = 1
    const rafSpy = vi.spyOn(globalThis, 'requestAnimationFrame').mockImplementation((cb) => {
      const id = nextRafId++
      callbacks.set(id, cb)
      return id
    })
    const cafSpy = vi.spyOn(globalThis, 'cancelAnimationFrame').mockImplementation((id) => {
      callbacks.delete(id)
    })
    const step = async (now: number) => {
      await nextTick()
      const batch = [...callbacks.entries()]
      callbacks.clear()
      for (const [, cb] of batch) cb(now)
      await nextTick()
    }
    const textDelta = (message_id: string, text: string): SessionEvent => ({
      type: 'delta',
      message_id,
      index: 0,
      delta: { type: 'text', text },
    })
    const busyInfo = info({ id: 'ses_1', status: { state: 'busy' } })
    const { api, session } = setup(busyInfo)
    const { session: other } = setup(info({ id: 'ses_other', status: { state: 'busy' } }))
    api.attach.mockResolvedValue(
      snapshot([userMessage('u1', 'hi'), assistantMessage('a1', [textPart('')])], { info: busyInfo }),
    )
    try {
      const baseNow = performance.now()
      // Snapshot flushes synchronously without scheduling an extra RAF frame.
      await session.attach(true)
      await nextTick()
      expect(callbacks.size).toBe(0)

      // Empty delta on an existing part schedules zero frames.
      session.applyEvent(textDelta('a1', ''))
      await nextTick()
      expect(callbacks.size).toBe(0)

      // Empty delta creating a new part allows one structural frame, then pending drops to 0.
      session.applyEvent({
        type: 'delta',
        message_id: 'a1',
        index: 1,
        delta: { type: 'reasoning', text: '' },
      })
      await nextTick()
      expect(callbacks.size).toBe(1)
      await step(baseNow + 100)
      expect(callbacks.size).toBe(0)

      // Non-empty delta drives frames until drained, then pending drops to 0.
      session.applyEvent(textDelta('a1', 'hello'))
      await nextTick()
      expect(callbacks.size).toBe(1)
      await step(baseNow + 1_000)
      await step(baseNow + 2_000)
      expect(callbacks.size).toBe(0)
      expect(session.blocks.some((b) => b.kind === 'markdown' && b.text === 'hello')).toBe(true)

      // Failed detach keeps attachment and event processing intact.
      api.detach.mockRejectedValueOnce(new Error('detach failed'))
      await expect(session.detach()).rejects.toThrow('detach failed')
      expect(session.attachment).toBe('foreground')

      // Successful detach settles, stops flushing, ignores detached chat deltas, keeps info/closed.
      session.applyEvent(textDelta('a1', ' world'))
      await session.detach()
      await nextTick()
      expect(session.attachment).toBe('detached')
      expect(callbacks.size).toBe(0)
      expect(session.blocks.some((b) => b.kind === 'markdown' && b.text === 'hello world')).toBe(true)

      session.applyEvent(textDelta('a1', ' ignored'))
      await nextTick()
      expect(callbacks.size).toBe(0)
      expect(session.blocks.some((b) => b.kind === 'markdown' && b.text === 'hello world')).toBe(true)

      session.applyEvent({ type: 'info', info: info({ id: 'ses_1', status: { state: 'idle' } }) })
      await nextTick()
      expect(session.busy).toBe(false)
      expect(callbacks.size).toBe(0)
      session.applyEvent({ type: 'closed' })
      await nextTick()
      expect(callbacks.size).toBe(0)

      // Re-attaching resumes normal playback; disposing one session leaves another playing.
      await session.attach(true)
      await other.attach(true)
      session.applyEvent(textDelta('a1', 'first'))
      other.applyEvent({ type: 'message', message: assistantMessage('b1', [textPart('')]) })
      other.applyEvent(textDelta('b1', 'second'))
      await nextTick()
      expect(callbacks.size).toBe(1)
      session.dispose()
      await nextTick()
      expect(callbacks.size).toBe(1)
      await step(baseNow + 5_000)
      await step(baseNow + 10_000)
      expect(callbacks.size).toBe(0)
      expect(other.blocks.some((b) => b.kind === 'markdown' && b.text === 'second')).toBe(true)
    } finally {
      session.dispose()
      other.dispose()
      callbacks.clear()
      rafSpy.mockRestore()
      cafSpy.mockRestore()
    }
  })

  it('honors stillWanted during resolve/jump and propagates navigation range errors', async () => {
    const { api, notify, session } = setup()
    session.setWindowSize(2)
    api.attach.mockResolvedValueOnce(
      snapshot([userMessage('m10', 'ten'), userMessage('m11', 'eleven')], {
        more_before: true,
        start_seq: 10,
        total_messages: 12,
      }),
    )
    let wanted = true
    const messagesRange = vi.fn(async (_id: string, start: number, end: number) => {
      wanted = false
      return {
        messages: [userMessage(`m${start}`, 'msg')],
        more_before: start > 0,
        start_seq: start,
        end_seq: end,
      }
    })
    Object.assign(api, { messagesRange })
    await session.attach(true)

    // Backward scan stops after the single in-flight page once stillWanted turns false.
    await expect(session.resolveMessageSeq({ messageId: 'm0' }, () => wanted)).resolves.toBeUndefined()
    expect(messagesRange).toHaveBeenCalledTimes(1)

    // Jump stops before installing window when stillWanted turns false in flight.
    messagesRange.mockClear()
    wanted = true
    const beforeGen = session.generation
    await session.jumpToMessage(2, () => wanted)
    expect(messagesRange).toHaveBeenCalledTimes(1)
    expect(session.generation).toBe(beforeGen)

    // Navigation jump (with stillWanted) propagates errors without calling notify; manual jump notifies.
    messagesRange.mockRejectedValueOnce(new Error('nav range failed'))
    await expect(session.jumpToMessage(2, () => true)).rejects.toThrow('nav range failed')
    expect(notify).not.toHaveBeenCalled()

    messagesRange.mockRejectedValueOnce(new Error('manual range failed'))
    await expect(session.jumpToMessage(2)).resolves.toBeUndefined()
    expect(notify).toHaveBeenCalledWith('error', 'manual range failed')
    session.dispose()
  })

  it('releaseAfterDisconnect detaches locally without RPC and blocks stale attach replies', async () => {
    const { api, session } = setup()
    await session.attach(true)
    api.detach.mockClear()

    let finishAttach!: (value: SessionSnapshot) => void
    api.attach.mockReturnValueOnce(
      new Promise<SessionSnapshot>((resolve) => {
        finishAttach = resolve
      }),
    )
    const pendingResync = session.resync()
    session.releaseAfterDisconnect()
    expect(api.detach).not.toHaveBeenCalled()
    expect(session.attachment).toBe('detached')

    finishAttach(snapshot([userMessage('u_late', 'late')], { info: info({ id: 'ses_1' }) }))
    await pendingResync
    expect(session.attachment).toBe('detached')
    expect(session.seqOf('u_late')).toBeUndefined()
    session.dispose()
  })

  it('readImageForExport reads direct blobs without fetch and checks fetch options in bridge mode', async () => {
    const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4])
    const directBlob = new Blob([pngBytes], { type: 'image/png' })
    const { api, session } = setup()
    const prompt = pictureMessage('u1')
    const prose = assistantMessage('a1', [textPart('![pic](https://example.test/p.png)')], { time_end: 1 })
    const storedId = 'u1:1:0'
    const previewId = markdownImageId('a1', 0, 'https://example.test/p.png')
    const bridgeUrl = `${location.origin}/api/image/v1/${'c'.repeat(64)}`
    const getImage = vi.fn(async (_sid: string, key: string): Promise<ImageLink> => {
      if (key === storedId) {
        return { url: 'blob:direct-stored', mime: 'image/png', size: directBlob.size, blob: directBlob }
      }
      return { url: bridgeUrl, mime: 'image/png', size: pngBytes.byteLength }
    })
    Object.assign(api, { getImage })
    api.attach.mockResolvedValueOnce(snapshot([prompt, prose], { info: info({ id: 'ses_1' }) }))
    await session.attach(true)

    const storedUrl = await session.imageUrl(storedId)
    const previewUrl = await session.markdownImageUrl('a1', 0, 'https://example.test/p.png')
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async () => {
      return new Response(pngBytes, {
        status: 200,
        headers: { 'content-type': 'image/png', 'content-length': String(pngBytes.byteLength) },
      })
    })
    try {
      // Direct mode returns original blob without calling fetch.
      const directResult = await session.readImageForExport(storedId, storedUrl, new AbortController().signal)
      expect(directResult).toBe(directBlob)
      expect(fetchSpy).not.toHaveBeenCalled()

      // Bridge mode sends explicit same-origin export GET with no-store and X-Ref-Image-Export: 1.
      const exportController = new AbortController()
      const bridgeResult = await session.readImageForExport(previewId, previewUrl, exportController.signal)
      expect(fetchSpy).toHaveBeenCalledTimes(1)
      const [reqUrl, reqInit] = fetchSpy.mock.calls[0]!
      expect(reqUrl).toBe(bridgeUrl)
      expect(reqInit).toMatchObject({
        method: 'GET',
        mode: 'same-origin',
        credentials: 'same-origin',
        redirect: 'error',
        cache: 'no-store',
        headers: { 'X-Ref-Image-Export': '1' },
      })
      expect(reqInit?.signal).toBeInstanceOf(AbortSignal)
      expect(reqInit?.signal).not.toBe(exportController.signal)
      expect(bridgeResult.type).toBe('image/png')
      expect(bridgeResult.size).toBe(pngBytes.byteLength)
      expect(new Uint8Array(await bridgeResult.arrayBuffer())).toEqual(pngBytes)
    } finally {
      fetchSpy.mockRestore()
      session.dispose()
    }
  })

  it('readImageForExport retains temporary viewer, honors abort, and rejects revoked or replaced images', async () => {
    const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 9, 8, 7, 6])
    const size48MiB = 48 * 1024 * 1024
    const { api, session } = setup()
    const m1 = pictureMessage('m1')
    const m2 = pictureMessage('m2')
    const m3 = pictureMessage('m3')
    const m4 = pictureMessage('m4')
    const prose = assistantMessage('a1', [textPart('![p](https://example.test/x.png)')], { time_end: 1 })
    const id1 = 'm1:1:0'
    const id2 = 'm2:1:0'
    const id3 = 'm3:1:0'
    const id4 = 'm4:1:0'
    const previewId = markdownImageId('a1', 0, 'https://example.test/x.png')
    const url1 = `${location.origin}/api/image/v1/${'1'.repeat(64)}`
    const url2 = `${location.origin}/api/image/v1/${'2'.repeat(64)}`
    const url3 = `${location.origin}/api/image/v1/${'3'.repeat(64)}`
    const url4 = `${location.origin}/api/image/v1/${'4'.repeat(64)}`
    const urlP = `${location.origin}/api/image/v1/${'5'.repeat(64)}`
    const getImage = vi.fn(async (_sid: string, key: string): Promise<ImageLink> => {
      if (key === id1) return { url: url1, mime: 'image/png', size: size48MiB }
      if (key === id2) return { url: url2, mime: 'image/png', size: size48MiB }
      if (key === id3) return { url: url3, mime: 'image/png', size: size48MiB }
      if (key === id4) return { url: url4, mime: 'image/png', size: pngBytes.byteLength }
      return { url: urlP, mime: 'image/png', size: pngBytes.byteLength }
    })
    Object.assign(api, { getImage })
    api.attach.mockResolvedValueOnce(snapshot([m1, m2, m3, m4, prose], { info: info({ id: 'ses_1' }) }))
    await session.attach(true)

    const fetchSpy = vi.spyOn(globalThis, 'fetch')
    try {
      // Unbound or mismatched URL rejects with preview_unbound without calling fetch.
      await expect(
        session.readImageForExport(id1, url1, new AbortController().signal),
      ).rejects.toMatchObject({ code: 'preview_unbound' })
      expect(fetchSpy).not.toHaveBeenCalled()

      // Load m1 (48 MiB) + m2 (48 MiB = full 96 MiB capacity); start export of m1 with pending fetch.
      await session.imageUrl(id1)
      const m2Viewer = new AbortController()
      await session.imageUrl(id2, false, m2Viewer.signal)
      await expect(
        session.readImageForExport(id1, `${url1}bad`, new AbortController().signal),
      ).rejects.toMatchObject({ code: 'preview_unbound' })
      fetchSpy.mockImplementationOnce(
        (_input, init) =>
          new Promise<Response>((_resolve, reject) => {
            const reqSignal = init?.signal
            reqSignal?.addEventListener(
              'abort',
              () => reject(reqSignal.reason ?? new DOMException('Aborted', 'AbortError')),
              { once: true },
            )
          }),
      )
      const exportController = new AbortController()
      const exporting = session.readImageForExport(id1, url1, exportController.signal)
      await vi.waitFor(() => expect(fetchSpy).toHaveBeenCalledTimes(1))

      // While exporting, m1 is retained by its temporary viewer so m3 (48 MiB) cannot evict m1.
      await expect(session.imageUrl(id3)).rejects.toMatchObject({ code: 'preview_limit' })
      expect(session.storedUrl(id1)).toBe(url1)

      // Aborting exportController aborts export cleanly without aborting m2Viewer and releases m1's viewer.
      exportController.abort(new DOMException('Cancelled', 'AbortError'))
      await expect(exporting).rejects.toThrow('Cancelled')
      expect(m2Viewer.signal.aborted).toBe(false)
      // Now m1 has no active viewer, so retrying m3 (48 MiB) can evict m1 cleanly.
      await expect(session.imageUrl(id3, true)).resolves.toBe(url3)
      expect(session.storedUrl(id1)).toBeUndefined()
      m2Viewer.abort()

      // Replacement of the same stored id (revision bump) during fetch rejects even if same URL reloads.
      await session.imageUrl(id4)
      let resolveReplacementFetch!: (response: Response) => void
      fetchSpy.mockImplementationOnce(
        () =>
          new Promise<Response>((resolve) => {
            resolveReplacementFetch = resolve
          }),
      )
      const replacedExport = session.readImageForExport(id4, url4, new AbortController().signal)
      await vi.waitFor(() => expect(fetchSpy).toHaveBeenCalledTimes(2))
      session.applyEvent({ type: 'message', message: pictureMessage('m4') })
      await session.imageUrl(id4)
      resolveReplacementFetch(
        new Response(pngBytes, {
          status: 200,
          headers: { 'content-type': 'image/png', 'content-length': String(pngBytes.byteLength) },
        }),
      )
      await expect(replacedExport).rejects.toMatchObject({ code: 'preview_unbound' })

      // Disconnect / preview suspension during an in-flight bridge fetch rejects with preview_unbound.
      const previewUrl = await session.markdownImageUrl('a1', 0, 'https://example.test/x.png')
      let resolvePreviewFetch!: (response: Response) => void
      fetchSpy.mockImplementationOnce(
        () =>
          new Promise<Response>((resolve) => {
            resolvePreviewFetch = resolve
          }),
      )
      const previewExport = session.readImageForExport(previewId, previewUrl, new AbortController().signal)
      await vi.waitFor(() => expect(fetchSpy).toHaveBeenCalledTimes(3))
      session.suspendImagePreviews()
      resolvePreviewFetch(
        new Response(pngBytes, {
          status: 200,
          headers: { 'content-type': 'image/png', 'content-length': String(pngBytes.byteLength) },
        }),
      )
      await expect(previewExport).rejects.toMatchObject({ code: 'preview_unbound' })
    } finally {
      fetchSpy.mockRestore()
      session.dispose()
    }
  })
})
