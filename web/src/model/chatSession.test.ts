import { describe, expect, it, vi } from 'vitest'
import type { RefApi } from '../net/api.ts'
import { RefError } from '../net/connection.ts'
import { ChatSession } from './chatSession.ts'
import { assistantMessage, info, snapshot, userMessage } from './testMessages.ts'
import { DEFAULT_MESSAGE_WINDOW_SIZE } from './transcript.ts'

const FRAME_WAIT_MS = 60 // the session shows changes on the next animation frame
const afterFrame = () => new Promise((resolve) => setTimeout(resolve, FRAME_WAIT_MS))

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

describe('ChatSession', () => {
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

  it('asks for a picture once, and again after the session was detached', async () => {
    const { api, session } = setup()
    const getImage = vi.fn().mockResolvedValue({ mime: 'image/png', data: 'AAAA' })
    Object.assign(api, { getImage })
    expect(await session.imageUrl('img_1')).toBe('data:image/png;base64,AAAA')
    await session.imageUrl('img_1')
    expect(getImage).toHaveBeenCalledTimes(1)
    await session.detach()
    await session.imageUrl('img_1')
    expect(getImage).toHaveBeenCalledTimes(2)
  })

  it('toggles the default folds', () => {
    const { session } = setup()
    session.toggleReasoning()
    session.toggleDetails()
    expect([session.thinkingExpanded, session.detailsExpanded]).toEqual([true, true])
  })
  it('passes windowSize-derived pageSize to attach/resync/loadOlder/loadNewer and trims on detach', async () => {
    const { api, session } = setup()
    session.setWindowSize(50)
    const messages = Array.from({ length: 50 }, (_, i) => ({
      ...userMessage(`m${150 + i}`, `text ${150 + i}`),
      parts: [
        { type: 'text' as const, text: `text ${150 + i}`, time: 0 },
        { type: 'image' as const, name: null, mime: 'image/png', data: '', id: `img_${150 + i}`, size: 10 },
      ],
    }))
    api.attach.mockResolvedValue(
      snapshot(messages, { more_before: true, start_seq: 150, total_messages: 200 }),
    )
    const getImage = vi
      .fn()
      .mockImplementation((_sid: string, imgId: string) =>
        Promise.resolve({ mime: 'image/png', data: imgId }),
      )
    const messagesBefore = vi.fn().mockResolvedValue({
      messages: Array.from({ length: 50 }, (_, i) => ({
        ...userMessage(`m${100 + i}`, `text ${100 + i}`),
        parts: [
          { type: 'text' as const, text: `text ${100 + i}`, time: 0 },
          { type: 'image' as const, name: null, mime: 'image/png', data: '', id: `img_${100 + i}`, size: 10 },
        ],
      })),
      more_before: true,
      start_seq: 100,
      end_seq: 150,
    })
    Object.assign(api, { getImage, messagesBefore })
    await session.attach(true)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, 50)
    await session.imageUrl('img_199')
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
    await session.imageUrl('img_199')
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
    expect(messagesRange).toHaveBeenLastCalledWith('ses_1', 16, 20, 4)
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
})
