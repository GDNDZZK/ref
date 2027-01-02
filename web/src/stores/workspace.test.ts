import { flushPromises } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick, ref } from 'vue'
import { createAppI18n, translate } from '../i18n/index.ts'
import { assistantMessage, info, snapshot, toolPart, userMessage } from '../model/testMessages.ts'
import { PROTOCOL_VERSION } from '../proto/generated'
import type { RestoreOffer, SessionInfo, SessionSnapshot } from '../proto/generated'
import type { ImageLink } from '../net/imageGet.ts'
import { RefApi } from '../net/api.ts'
import type { RestoreAnswer } from '../net/api.ts'
import { RefConnection, RefError } from '../net/connection.ts'
import type { ConnectionState } from '../net/connection.ts'
import type { TransportHandlers } from '../net/transport.ts'
import { STORAGE_KEY } from '../settings/model.ts'
import { useNoticesStore } from './notices.ts'
import { useSettingsStore } from './settings.ts'
import { errorToast, sortHistory, sortLive, useWorkspaceStore } from './workspace.ts'
const api = {
  attach: vi.fn(),
  getImage: vi.fn(),
  detach: vi.fn(),
  close: vi.fn(),
  deleteSession: vi.fn(),
  createSession: vi.fn(),
  listSessions: vi.fn(),
  listHistory: vi.fn(),
  listHistoryPage: vi.fn(),
  watchAll: vi.fn(),
  setAgent: vi.fn(),
  setCwd: vi.fn(),
  listGroups: vi.fn(),
  restoreGroupMember: vi.fn(),
  setPinned: vi.fn(),
  setTitle: vi.fn(),
  setGoal: vi.fn(),
  peerCommand: vi.fn(),
  messagesRange: vi.fn(),
  resolveSessions: vi.fn(),
  answerRestore: vi.fn(),
}
let connectionState = ref<ConnectionState>('open')
const connection = {
  getApi: () => api,
  get state() {
    return connectionState.value
  },
  hello: { cwd: '/server' } as { cwd?: string; restore_offer?: RestoreOffer | null } | undefined,
  config: undefined as unknown,
  loadConfig: vi.fn().mockResolvedValue(undefined),
  readonly: false,
}

// The real module stays for the rest (RefError); only the store is replaced.
vi.mock('./connection.ts', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./connection.ts')>()),
  useConnectionStore: () => connection,
}))

const session = (id: string, overrides: Partial<SessionInfo> = {}) =>
  info({ id, name: id, created_at: Number(id.replace(/\D/g, '')), ...overrides })

function setup(sessions: SessionInfo[]) {
  const workspace = useWorkspaceStore()
  workspace.onFrame({ kind: 'sessions', sessions })
  api.watchAll.mockImplementation(() => Promise.resolve(sessions)) // the backend answers with the live sessions
  api.attach.mockImplementation((id: string) => {
    const known = sessions.find((entry) => entry.id === id) ?? session(id)
    return Promise.resolve(snapshot([userMessage('u1', 'hi')], { info: known }))
  })
  return workspace
}

// ChatSession publishes blocks on the frame after Vue subscribes the dirty transcript.
async function painted(): Promise<void> {
  await nextTick()
  await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
  await nextTick()
}

beforeEach(() => {
  createAppI18n(['en'])
  localStorage.clear()
  setActivePinia(createPinia())
  for (const fn of Object.values(api)) fn.mockReset().mockResolvedValue(undefined)
  api.listSessions.mockResolvedValue([])
  api.listHistory.mockResolvedValue([])
  api.listHistoryPage.mockResolvedValue({ sessions: [], total: 0 })
  api.listGroups.mockResolvedValue([])
  api.resolveSessions.mockResolvedValue({})
  api.answerRestore.mockResolvedValue({ restored_ids: [], failed: [] })
  connectionState = ref<ConnectionState>('open')
  connection.config = { agents: [{ name: 'build' }, { name: 'plan' }, { name: 'review' }] }
  connection.loadConfig.mockReset().mockResolvedValue(undefined)
  connection.readonly = false
  connection.hello = { cwd: '/server' }
})

describe('workspace image leases', () => {
  it('drops a late image reply after Closed even when the same session and image ids reopen', async () => {
    const live = session('ses_1')
    const workspace = setup([live])
    const prompt = userMessage('u', 'image')
    const id = 'u:1:0'
    prompt.parts.push({ type: 'image', name: null, id, mime: 'image/png', data: '', size: 12 })
    api.attach.mockResolvedValue(snapshot([prompt], { info: live }))
    let finish!: (value: ImageLink) => void
    api.getImage.mockReturnValueOnce(new Promise<ImageLink>((resolve) => (finish = resolve)))
    await workspace.openSession(live.id)
    const previous = workspace.chat(live.id)
    const pending = Promise.allSettled([previous.imageUrl(id)])
    expect(api.getImage.mock.calls.length).toBe(1)
    workspace.onFrame({ kind: 'event', session_id: live.id, event: { type: 'closed' } })
    await flushPromises()
    expect(previous.storedImagesEnabled).toBe(false)
    workspace.onFrame({ kind: 'sessions', sessions: [live] })
    await flushPromises()
    await workspace.openSession(live.id)
    const reopened = workspace.chat(live.id)
    expect(reopened !== previous && reopened.seqOf(prompt.id) === 0).toBe(true)
    finish({
      url: `${location.origin}/api/image/v1/${'b'.repeat(64)}`,
      size: 12,
      mime: 'image/png',
    })
    expect((await pending)[0].status).toBe('rejected')
    expect(previous.storedUrl(id) === undefined && reopened.storedUrl(id) === undefined).toBe(true)
    expect(api.getImage.mock.calls.length).toBe(1)
    workspace.resetForBackendSwitch()
  })

  it('clears both caches on config changes and requires a new snapshot after connection loss', async () => {
    const workspace = setup([session('ses_1')])
    const chat = workspace.chat('ses_1')
    const id = 'u1:1:0'
    const prompt = userMessage('u1', 'image')
    prompt.parts.push({ type: 'image', name: null, mime: 'image/png', data: '', id, size: 12 })
    const prose = assistantMessage('m', [{ type: 'text', text: '![](a)', time: 0 }], { time_end: 1 })
    api.attach.mockResolvedValue(snapshot([prompt, prose]))
    api.getImage.mockResolvedValue({
      url: `${location.origin}/api/image/v1/${'b'.repeat(64)}`,
      size: 12,
      mime: 'image/png',
    })
    await chat.attach(true)
    const load = () => Promise.all([chat.imageUrl(id), chat.markdownImageUrl('m', 0, 'a')])
    await load()
    const generation = chat.previewGeneration
    workspace.invalidateImagePreviews()
    expect(chat.storedUrl(id)).toBeUndefined()
    expect(chat.previewGeneration).toBeGreaterThan(generation)
    await load()
    expect(api.getImage).toHaveBeenCalledTimes(4)
    connectionState.value = 'connecting'
    expect(chat.storedUrl(id)).toBeUndefined()
    expect(chat.previewsEnabled).toBe(false)
    connectionState.value = 'open'
    expect(chat.storedImagesEnabled).toBe(false)
    await chat.resync()
    await load()
    expect(api.getImage).toHaveBeenCalledTimes(6)
    workspace.resetForBackendSwitch()
    expect(chat.storedUrl(id)).toBeUndefined()
    expect(chat.storedImagesEnabled).toBe(false)
  })
})

describe('sortLive', () => {
  it('orders by creation time, then id', () => {
    const sorted = sortLive([session('ses_3'), session('ses_1'), session('b', { created_at: 3 })])
    expect(sorted.map((entry) => entry.id)).toEqual(['ses_1', 'b', 'ses_3'])
  })

  it('places ordered sessions first using first occurrence, then falls back for new ones', () => {
    const sorted = sortLive(
      [session('ses_1'), session('ses_2'), session('ses_3'), session('ses_4')],
      ['ses_3', 'ses_1', 'ses_3'],
    )
    expect(sorted.map((entry) => entry.id)).toEqual(['ses_3', 'ses_1', 'ses_2', 'ses_4'])
  })

  it('puts pinned sessions first (pinned_at DESC) ahead of manual order and unpinned sessions', () => {
    const sorted = sortLive(
      [
        session('ses_1'),
        session('ses_2', { pinned_at: 100 }),
        session('ses_3', { pinned_at: 200 }),
        session('ses_4'),
      ],
      ['ses_1', 'ses_4'],
    )
    expect(sorted.map((entry) => entry.id)).toEqual(['ses_3', 'ses_2', 'ses_1', 'ses_4'])
  })

  it('preserves manual order within pinned and unpinned groups separately', () => {
    const sorted = sortLive(
      [
        session('ses_1', { pinned_at: 100 }),
        session('ses_2', { pinned_at: 200 }),
        session('ses_3'),
        session('ses_4'),
      ],
      ['ses_4', 'ses_1', 'ses_2', 'ses_3'],
    )
    expect(sorted.map((entry) => entry.id)).toEqual(['ses_1', 'ses_2', 'ses_4', 'ses_3'])
  })
})
describe('sortHistory', () => {
  it('orders pinned_at DESC first, then (closed_at ?? updated_at) DESC, then id DESC', () => {
    const sorted = sortHistory([
      session('h_updated_only_a', { live: false, updated_at: 300 }),
      session('h_closed_newer', { live: false, updated_at: 100, closed_at: 400 }),
      session('h_updated_only_b', { live: false, updated_at: 300 }),
      session('h_closed_older', { live: false, updated_at: 500, closed_at: 200 }),
      session('h_pin_low', { live: false, updated_at: 50, closed_at: 60, pinned_at: 1000 }),
      session('h_pin_high', { live: false, updated_at: 10, closed_at: 20, pinned_at: 2000 }),
    ])
    expect(sorted.map((entry) => entry.id)).toEqual([
      'h_pin_high',
      'h_pin_low',
      'h_closed_newer',
      'h_updated_only_b',
      'h_updated_only_a',
      'h_closed_older',
    ])
  })
  it('tie-breaks equal timestamps by UTF-16 codepoint descending instead of locale order', () => {
    const sorted = sortHistory([
      session('ses_Z', { live: false, updated_at: 100 }),
      session('ses_a', { live: false, updated_at: 100 }),
    ])
    expect(sorted.map((entry) => entry.id)).toEqual(['ses_a', 'ses_Z'])
  })
})

describe('running session order', () => {
  it('reorders sessions, persists to localStorage, and keeps order across updates', () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    workspace.moveRunningSession('ses_3', 0)
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_3', 'ses_1', 'ses_2'])
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({
      sidebarRunningOrder: ['ses_3', 'ses_1', 'ses_2'],
    })

    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('ses_1'), session('ses_2'), session('ses_3'), session('ses_4')],
    })
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_3', 'ses_1', 'ses_2', 'ses_4'])
  })

  it('prunes closed sessions from sidebarRunningOrder only when needed', () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    workspace.moveRunningSession('ses_3', 0)
    const updateSpy = vi.spyOn(useSettingsStore(), 'update')
    workspace.onFrame({ kind: 'sessions', sessions: [session('ses_1'), session('ses_2'), session('ses_3')] })
    expect(updateSpy).not.toHaveBeenCalled()

    workspace.onFrame({ kind: 'sessions', sessions: [session('ses_1'), session('ses_3')] })
    expect(updateSpy).toHaveBeenCalledTimes(1)
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({
      sidebarRunningOrder: ['ses_3', 'ses_1'],
    })
    updateSpy.mockRestore()
  })
  it('re-sorts live sessions when another tab updates sidebarRunningOrder', () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    window.dispatchEvent(
      new StorageEvent('storage', {
        key: STORAGE_KEY,
        newValue: JSON.stringify({ sidebarRunningOrder: ['ses_2', 'ses_3', 'ses_1'] }),
      }),
    )
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_2', 'ses_3', 'ses_1'])
  })

  it('clamps moveRunningSession strictly inside pinned and unpinned groups', () => {
    const workspace = setup([
      session('ses_1', { pinned_at: 200 }),
      session('ses_2', { pinned_at: 100 }),
      session('ses_3'),
      session('ses_4'),
    ])
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_1', 'ses_2', 'ses_3', 'ses_4'])

    workspace.moveRunningSession('ses_1', 3)
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_2', 'ses_1', 'ses_3', 'ses_4'])

    workspace.moveRunningSession('ses_4', 0)
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_2', 'ses_1', 'ses_4', 'ses_3'])
  })
})
describe('errorToast', () => {
  it('names the session and puts the whole error on one line, as the TUI does', () => {
    expect(errorToast('parser', 'rate limited\n\n  retry\tlater \n')).toBe('parser: rate limited retry later')
  })

  it('cuts long text at 200 characters', () => {
    const toast = errorToast('x', 'e'.repeat(500))
    expect(toast).toHaveLength(200)
    expect(toast).toBe(`x: ${'e'.repeat(196)}…`)
  })

  it('counts characters, not UTF-16 units', () => {
    const toast = errorToast('x', '😀'.repeat(500))
    expect(Array.from(toast)).toHaveLength(200)
    expect(toast.endsWith('😀…')).toBe(true)
  })
})

describe('opening sessions', () => {
  it('attaches in the foreground and detaches the one shown before', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    await workspace.openSession('ses_2')
    expect(api.attach).toHaveBeenLastCalledWith('ses_2', true, 50)
    expect(api.detach).toHaveBeenCalledWith('ses_1')
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.visibleSessionIds).toEqual(['ses_2'])
  })

  // The backend counts the attached clients: a session left attached keeps counting this window.
  it.each([
    ['the first answer comes first', 5, 20],
    ['the second answer comes first', 20, 5],
  ])('leaves only the last of two quick clicks attached when %s', async (_name, slowMs, fastMs) => {
    const sessions = [session('ses_1'), session('ses_2'), session('ses_3')]
    const workspace = setup(sessions)
    const attached = new Set<string>()
    const delays: Record<string, number> = { ses_1: 0, ses_2: slowMs, ses_3: fastMs }
    api.attach.mockImplementation(
      (id: string) =>
        new Promise((resolve) =>
          setTimeout(() => {
            attached.add(id)
            resolve(snapshot([userMessage('u1', 'hi')], { info: sessions.find((entry) => entry.id === id)! }))
          }, delays[id]),
        ),
    )
    api.detach.mockImplementation((id: string) => {
      attached.delete(id)
      return Promise.resolve()
    })
    await workspace.openSession('ses_1')

    await Promise.all([workspace.openSession('ses_2'), workspace.openSession('ses_3')])

    expect(workspace.currentId).toBe('ses_3')
    expect([...attached]).toEqual(['ses_3'])
  })

  it('keeps the open session when attaching fails', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    api.attach.mockRejectedValueOnce(new Error('gone'))
    await expect(workspace.openSession('ses_9')).rejects.toThrow('gone')
    expect(workspace.currentId).toBe('ses_1')
  })

  it('makes a new session, updates workspace cwd, and opens it', async () => {
    const workspace = setup([])
    workspace.cwd = '/work'
    api.createSession.mockResolvedValue(session('ses_5', { cwd: '/chosen/dir' }))
    expect(await workspace.newSession({ cwd: '/chosen/dir' })).toBe('ses_5')
    expect(api.createSession).toHaveBeenCalledWith('/chosen/dir', { cwd: '/chosen/dir' })
    expect(workspace.cwd).toBe('/chosen/dir')
    expect(workspace.currentId).toBe('ses_5')
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_5'])
  })
})

describe('startup onConnected', () => {
  it('does not auto-create a session when sessionId is undefined', async () => {
    const workspace = useWorkspaceStore()
    api.listSessions.mockResolvedValue([session('ses_1', { attached: 0 })])
    await workspace.onConnected(false, {
      url: 'ws://x/ws',
      cwd: '/home/user',
      sessionId: undefined,
      split: false,
    })
    expect(api.createSession).not.toHaveBeenCalled()
    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.currentId).toBeUndefined()
    expect(workspace.cwd).toBe('/home/user')
    expect(workspace.mode).toBe('single')
  })

  it('enters split view without auto-creating a session when split is true and sessionId is undefined', async () => {
    const s1 = session('ses_1', { attached: 0 })
    const workspace = setup([s1])
    api.listSessions.mockResolvedValue([s1])
    await workspace.onConnected(false, { url: 'ws://x/ws', cwd: '/work', sessionId: undefined, split: true })
    expect(api.createSession).not.toHaveBeenCalled()
    expect(workspace.currentId).toBeUndefined()
    expect(workspace.mode).toBe('split')
    expect(workspace.tileIds).toEqual(['ses_1'])
  })

  it('pushes an error notice and leaves currentId undefined when requested sessionId fails to open', async () => {
    const workspace = useWorkspaceStore()
    api.listSessions.mockResolvedValue([])
    api.attach.mockRejectedValueOnce(new Error('session missing'))
    await workspace.onConnected(false, {
      url: 'ws://x/ws',
      cwd: '/work',
      sessionId: 'ses_dead',
      split: false,
    })
    expect(api.createSession).not.toHaveBeenCalled()
    expect(workspace.currentId).toBeUndefined()
    expect(useNoticesStore().notices.map((n) => n.text)).toEqual(['session missing'])
  })
})

describe('reconnecting', () => {
  const startup = { url: 'ws://x/ws', cwd: '/work', sessionId: undefined, split: false }

  it('moves on from a session that was closed while the connection was down', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    api.listSessions.mockResolvedValue([session('ses_2')])

    await workspace.onConnected(true, startup)

    expect(connection.loadConfig).toHaveBeenCalled()
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_2'])
    expect(workspace.currentId).toBe('ses_2')
  })

  it('reloads config when setSessionCwd changes the working directory', async () => {
    const workspace = setup([session('ses_1', { cwd: '/old' })])
    connection.loadConfig.mockClear()
    api.setCwd.mockResolvedValue(session('ses_1', { cwd: '/new' }))
    await workspace.setSessionCwd('ses_1', '/new')
    expect(workspace.cwd).toBe('/new')
    expect(connection.loadConfig).toHaveBeenCalledTimes(1)
  })
})

describe('restore offer', () => {
  const startup = { url: 'ws://x/ws', cwd: '/work', sessionId: undefined, split: false }
  const helloWith = (restore_offer: RestoreOffer) => ({ cwd: '/server', restore_offer })
  const offerOf = (...ids: string[]): RestoreOffer => ({
    sessions: ids.map((id) => ({ info: session(id, { live: false }), interrupted: false })),
  })

  // The offer is gone (`offer: null`); `restoredIds` names the sessions that came back.
  const answered = (workspace: ReturnType<typeof useWorkspaceStore>, restoredIds: string[]) => {
    workspace.onFrame({ kind: 'restore_offer', offer: null, restored_ids: restoredIds })
    return flushPromises()
  }

  it('keeps the views of offered sessions across a reconnect until the offer is answered', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    await workspace.openSession('ses_2')
    api.attach.mockClear()
    api.listSessions.mockResolvedValue([]) // nothing is live again before the answer
    connection.hello = helloWith(offerOf('ses_1', 'ses_2'))

    await workspace.onConnected(true, startup)

    expect(workspace.restoreOffer).toEqual(offerOf('ses_1', 'ses_2'))
    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.currentId).toBe('ses_2')

    // The restored session is attached again; a dropped one loses its view and stays in history.
    await answered(workspace, ['ses_2'])

    expect(workspace.restoreOffer).toBeUndefined()
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_2', true, expect.any(Number))
    expect(workspace.currentId).toBe('ses_2')
  })

  it('closes the views of offered sessions once the offer is dropped', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    api.listSessions.mockResolvedValue([])
    connection.hello = helloWith(offerOf('ses_1'))
    await workspace.onConnected(true, startup)

    await answered(workspace, [])

    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.currentId).toBeUndefined()
  })

  it('closes offered views when the offer is answered while this window reconnects', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    connection.hello = helloWith(offerOf('ses_1'))
    api.listSessions.mockResolvedValue([])
    connection.loadConfig.mockImplementation(async () => {
      // Another window answers the offer before this one has finished reconnecting.
      workspace.onFrame({ kind: 'restore_offer', offer: null, restored_ids: [] })
    })

    await workspace.onConnected(true, startup)

    expect(workspace.restoreOffer).toBeUndefined()
    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.currentId).toBeUndefined()
  })

  it('opens the requested session after a reconnect that brings no offer', async () => {
    const workspace = setup([])
    connection.hello = helloWith(offerOf('ses_1'))
    history.replaceState(null, '', '?session=ses_1')
    await workspace.onConnected(false, { ...startup, sessionId: 'ses_1' })
    expect(api.attach).not.toHaveBeenCalled()

    connection.hello = { cwd: '/server' }
    await workspace.onConnected(true, startup)

    expect(api.attach).toHaveBeenCalledWith('ses_1', true, expect.any(Number))
    expect(workspace.currentId).toBe('ses_1')
    history.replaceState(null, '', location.pathname)
  })

  it('opens the requested session of an offer only once it is restored', async () => {
    const workspace = setup([])
    connection.hello = helloWith(offerOf('ses_1'))
    history.replaceState(null, '', '?session=ses_1')

    await workspace.onConnected(false, { ...startup, sessionId: 'ses_1', split: true })
    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.mode).toBe('single')

    await answered(workspace, ['ses_1'])

    expect(api.attach).toHaveBeenCalledWith('ses_1', true, expect.any(Number))
    expect(workspace.currentId).toBe('ses_1')
    expect(workspace.mode).toBe('split')
    history.replaceState(null, '', location.pathname)
  })

  it('drops the requested session from the address when it is not restored', async () => {
    const workspace = setup([])
    connection.hello = helloWith(offerOf('ses_1'))
    history.replaceState(null, '', '?session=ses_1')
    await workspace.onConnected(false, { ...startup, sessionId: 'ses_1' })

    await answered(workspace, [])

    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.currentId).toBeUndefined()
    expect(location.search).toBe('')
    history.replaceState(null, '', location.pathname)
  })

  it('opens the session that was last in front when the window had no view', async () => {
    const workspace = setup([])
    connection.hello = helloWith({ ...offerOf('ses_1', 'ses_2'), viewed: 'ses_2' })
    await workspace.onConnected(false, startup)

    await answered(workspace, ['ses_1', 'ses_2'])

    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_2', true, expect.any(Number))
    expect(workspace.currentId).toBe('ses_2')
  })

  it('opens the requested session rather than the one that was last in front', async () => {
    const workspace = setup([])
    connection.hello = helloWith({ ...offerOf('ses_1', 'ses_2'), viewed: 'ses_2' })
    history.replaceState(null, '', '?session=ses_1')
    await workspace.onConnected(false, { ...startup, sessionId: 'ses_1' })

    await answered(workspace, ['ses_1', 'ses_2'])

    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, expect.any(Number))
    expect(workspace.currentId).toBe('ses_1')
    history.replaceState(null, '', location.pathname)
  })

  it('answers the offer and reports the sessions that could not be restored', async () => {
    const workspace = setup([])
    api.answerRestore.mockResolvedValue({
      restored_ids: ['ses_1'],
      failed: [{ session_id: 'ses_2', name: 'docs', error: 'Directory does not exist:\n/x' }],
    })

    await workspace.answerRestore(true)

    expect(api.answerRestore).toHaveBeenCalledWith(true)
    expect(useNoticesStore().notices.map((notice) => notice.text)).toEqual([
      '1 session could not be restored: docs: Directory does not exist: /x',
    ])
  })

  it('stays quiet when another window answered first, and tells about other failures', async () => {
    const workspace = setup([])

    api.answerRestore.mockRejectedValueOnce(new RefError('no offer', 'no_restore_offer'))
    await workspace.answerRestore(false)
    expect(useNoticesStore().notices).toEqual([])

    api.answerRestore.mockRejectedValueOnce(new Error('backend down'))
    await workspace.answerRestore(false)
    expect(useNoticesStore().notices.map((notice) => notice.text)).toEqual(['backend down'])
  })

  it('sends one answer at a time, and none on a read-only connection', async () => {
    const workspace = setup([])
    let finish!: (answer: RestoreAnswer) => void
    api.answerRestore.mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))

    const first = workspace.answerRestore(true)
    expect(workspace.answeringRestore).toBe(true)
    await workspace.answerRestore(false)
    expect(api.answerRestore).toHaveBeenCalledTimes(1)

    finish({ restored_ids: [], failed: [] })
    await first
    expect(workspace.answeringRestore).toBe(false)

    connection.readonly = true
    await workspace.answerRestore(true)
    expect(api.answerRestore).toHaveBeenCalledTimes(1)
  })

  it('attaches a waiting view before a prompt in it, and keeps it when the offer drops', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    await workspace.openSession('ses_2')
    api.attach.mockClear()
    api.listSessions.mockResolvedValue([])
    connection.hello = helloWith(offerOf('ses_1', 'ses_2'))
    await workspace.onConnected(true, startup)
    const gone: string[] = []
    workspace.onGone((id) => {
      gone.push(id)
    })

    await workspace.attachIfDeferred('ses_2')
    await workspace.attachIfDeferred('ses_2')

    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_2', true, expect.any(Number))

    // The attach made the session live, which drops the offer as a session opened from history does.
    await answered(workspace, [])

    expect(workspace.restoreOffer).toBeUndefined()
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(workspace.currentId).toBe('ses_2')
    expect(gone).toEqual(['ses_1'])
  })

  it('keeps a view waiting when the attach before its prompt fails', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    api.listSessions.mockResolvedValue([])
    connection.hello = helloWith(offerOf('ses_1'))
    await workspace.onConnected(true, startup)
    api.attach.mockRejectedValueOnce(new Error('Directory does not exist: /gone'))

    await expect(workspace.attachIfDeferred('ses_1')).rejects.toThrow('Directory does not exist: /gone')

    // The backend keeps the offer while the session does not load: the view still closes on Ignore.
    await answered(workspace, [])

    expect(workspace.restoreOffer).toBeUndefined()
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(workspace.currentId).toBeUndefined()
  })

  it('opens a waiting session from the history as any other, kept open when the offer drops', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    await workspace.openSession('ses_2')
    api.attach.mockClear()
    api.detach.mockClear()
    api.listSessions.mockResolvedValue([])
    connection.hello = helloWith(offerOf('ses_1', 'ses_2'))
    await workspace.onConnected(true, startup)
    const gone: string[] = []
    workspace.onGone((id) => {
      gone.push(id)
    })
    // Making the session live drops the offer before the backend answers the attach.
    api.attach.mockImplementation(async (id: string) => {
      workspace.onFrame({ kind: 'restore_offer', offer: null, restored_ids: [] })
      return snapshot([userMessage('u1', 'hi')], { info: session(id) })
    })

    await workspace.openSession('ses_1')

    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, expect.any(Number))
    expect(api.detach).not.toHaveBeenCalled()
    expect(workspace.currentId).toBe('ses_1')
    expect(workspace.chat('ses_1').attachment).toBe('foreground')
    expect(workspace.restoreOffer).toBeUndefined()
    expect(gone).toEqual(['ses_2'])
  })

  it('keeps a session waiting when opening it from the history fails', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    await workspace.openSession('ses_2')
    api.attach.mockClear()
    api.listSessions.mockResolvedValue([])
    connection.hello = helloWith(offerOf('ses_1', 'ses_2'))
    await workspace.onConnected(true, startup)
    const gone: string[] = []
    workspace.onGone((id) => {
      gone.push(id)
    })
    api.attach.mockRejectedValueOnce(new Error('Directory does not exist: /gone'))

    await expect(workspace.openSession('ses_1')).rejects.toThrow('Directory does not exist: /gone')

    // The offer stands, so both views still close when it is dropped.
    await answered(workspace, [])

    expect(workspace.restoreOffer).toBeUndefined()
    expect(workspace.currentId).toBeUndefined()
    expect(gone.sort()).toEqual(['ses_1', 'ses_2'])
  })

  it('opens a waiting session from the history in split view with a fresh load', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    await workspace.enterSplit()
    api.watchAll.mockResolvedValue([])
    connection.hello = helloWith(offerOf('ses_1'))
    await workspace.onConnected(true, startup)
    api.attach.mockClear()
    api.attach.mockImplementation(async (id: string) => {
      workspace.onFrame({ kind: 'restore_offer', offer: null, restored_ids: [] })
      return snapshot([userMessage('u1', 'hi')], { info: session(id) })
    })

    await workspace.openSession('ses_1')
    await nextTick()

    expect(api.attach).toHaveBeenCalledWith('ses_1', true, expect.any(Number))
    expect(api.detach).not.toHaveBeenCalled()
    expect(workspace.chat('ses_1').attachment).toBe('foreground')
    expect(workspace.mode).toBe('single')
    expect(workspace.currentId).toBe('ses_1')
    expect(workspace.restoreOffer).toBeUndefined()
  })

  it('shows waiting views as the backend left them: idle, with nothing to answer', async () => {
    const request = {
      session_id: 'ses_1',
      message_id: 'a1',
      call_id: 'c1',
      tool: 'bash',
      purpose: '',
      input: {},
      time: 1,
    }
    const workspace = setup([session('ses_1')])
    api.attach.mockImplementation(async () => {
      return snapshot([assistantMessage('a1', [toolPart('c1', 'awaiting_permission')])], {
        info: session('ses_1', { status: { state: 'waiting_permission' } }),
        pending_permissions: [request],
        queued: [userMessage('u2', 'next')],
      })
    })
    await workspace.openSession('ses_1')
    expect(workspace.chat('ses_1').busy).toBe(true)

    api.listSessions.mockResolvedValue([])
    connection.hello = helloWith(offerOf('ses_1'))
    await workspace.onConnected(true, startup)

    const view = workspace.chat('ses_1')
    expect(view.busy).toBe(false)
    expect(view.permissions).toEqual([])
    expect(view.queued).toEqual([])
    expect(view.info).toMatchObject({ live: false })
  })
})

describe('closing sessions', () => {
  it('goes to the oldest live session when the open one is closed', async () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    await workspace.openSession('ses_3')
    await workspace.closeSession('ses_3')
    expect(workspace.currentId).toBe('ses_1')
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_1', 'ses_2'])
  })

  it('leaves currentId undefined in single mode without creating a session when the last one is closed', async () => {
    const workspace = setup([session('ses_1', { cwd: '/proj' })])
    await workspace.openSession('ses_1')
    await workspace.closeSession('ses_1')
    expect(api.createSession).not.toHaveBeenCalled()
    expect(workspace.currentId).toBeUndefined()
    expect(workspace.mode).toBe('single')
  })

  it('clears currentId in split mode without stealing the next background tile or leaving split mode', async () => {
    const workspace = setup([session('ses_1'), session('ses_2', { attached: 0 })])
    await workspace.openSession('ses_1')
    await workspace.enterSplit()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('ses_1', { attached: 1 }), session('ses_2', { attached: 0 })],
    })
    expect(workspace.tileIds).toEqual(['ses_2'])

    await workspace.closeSession('ses_1')
    expect(workspace.mode).toBe('split')
    expect(workspace.currentId).toBeUndefined()
    expect(workspace.tileIds).toEqual(['ses_2'])
    expect(api.createSession).not.toHaveBeenCalled()

    await workspace.closeSession('ses_2')
    expect(workspace.mode).toBe('split')
    expect(workspace.currentId).toBeUndefined()
    expect(workspace.tileIds).toEqual([])
    expect(api.createSession).not.toHaveBeenCalled()
  })

  it('does not act twice when the closed event comes before the response', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    api.close.mockImplementation(() => {
      workspace.onFrame({ kind: 'event', session_id: 'ses_1', event: { type: 'closed' } })
      return Promise.resolve()
    })
    await workspace.closeSession('ses_1')
    await vi.waitFor(() => expect(workspace.currentId).toBe('ses_2'))
    expect(api.attach).toHaveBeenCalledTimes(1)
  })
})

describe('detachCurrent', () => {
  it('detaches the foreground session in single mode and clears currentId', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    api.detach.mockClear()
    await workspace.detachCurrent()
    expect(workspace.currentId).toBeUndefined()
    expect(workspace.current).toBeUndefined()
    expect(workspace.visibleSessionIds).toEqual([])
    expect(api.detach).toHaveBeenCalledWith('ses_1')
  })

  it('cancels an in-flight openSession so it detaches immediately upon settling', async () => {
    const workspace = setup([session('ses_1')])
    let resolveAttach!: () => void
    api.attach.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveAttach = () => resolve(snapshot([userMessage('u1', 'hi')], { info: session('ses_1') }))
        }),
    )
    const opening = workspace.openSession('ses_1')
    await Promise.resolve() // let openChain begin attach
    await workspace.detachCurrent()
    resolveAttach()
    await opening
    expect(workspace.currentId).toBeUndefined()
    expect(api.detach).toHaveBeenCalledWith('ses_1')
  })

  it('unzooms and returns the hidden foreground session to background tiles in split mode', async () => {
    const workspace = setup([session('ses_1'), session('ses_2', { attached: 0 })])
    await workspace.openSession('ses_1')
    await workspace.enterSplit()
    workspace.zoomTile('ses_2')
    api.attach.mockClear()
    api.detach.mockImplementationOnce(async () => {
      workspace.onFrame({
        kind: 'sessions',
        sessions: [session('ses_1', { attached: 0 }), session('ses_2', { attached: 0 })],
      })
    })
    await workspace.detachCurrent()
    expect(workspace.zoomedId).toBeUndefined()
    expect(workspace.currentId).toBeUndefined()
    expect(workspace.tileIds).toEqual(['ses_1', 'ses_2'])
    expect(api.attach).toHaveBeenCalledWith('ses_1', false, 50)
  })
})

describe('the history list', () => {
  it('tells the user when it cannot be refreshed after a session is closed', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    await workspace.openSession('ses_1')
    api.listHistory.mockRejectedValue(new Error('history unavailable'))
    await workspace.closeSession('ses_2')
    await vi.waitFor(() =>
      expect(useNoticesStore().notices.map((notice) => notice.text)).toEqual(['history unavailable']),
    )
  })

  it('keeps workspace.history unfiltered while refreshSidebarHistory forwards filters and drops stale responses', async () => {
    const workspace = setup([])
    api.listHistory.mockResolvedValueOnce([session('ses_all_1'), session('ses_all_2', { cwd: '/other' })])
    await workspace.refreshHistory()
    expect(workspace.history.map((entry) => entry.id)).toEqual(['ses_all_1', 'ses_all_2'])

    let resolveSlow!: (value: { sessions: SessionInfo[]; total: number }) => void
    let resolveFast!: (value: { sessions: SessionInfo[]; total: number }) => void
    api.listHistoryPage
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveSlow = resolve
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveFast = resolve
          }),
      )

    const slow = workspace.refreshSidebarHistory({ cwd: '/a', creator: 'user', query: 'first' })
    const fast = workspace.refreshSidebarHistory({ cwd: '/b', creator: 'ses_lead', query: 'second' })
    expect(api.listHistoryPage).toHaveBeenNthCalledWith(1, {
      cwd: '/a',
      creator: 'user',
      query: 'first',
      limit: 50,
      offset: 0,
      excludeLive: true,
    })
    expect(api.listHistoryPage).toHaveBeenNthCalledWith(2, {
      cwd: '/b',
      creator: 'ses_lead',
      query: 'second',
      limit: 50,
      offset: 0,
      excludeLive: true,
    })

    resolveFast({ sessions: [session('ses_2')], total: 1 })
    await fast
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['ses_2'])
    expect(workspace.sidebarHistoryTotal).toBe(1)
    expect(workspace.sidebarHistoryLoaded).toBe(true)
    // Unfiltered workspace.history stays untouched so SessionsDialog and /session always see everything.
    expect(workspace.history.map((entry) => entry.id)).toEqual(['ses_all_1', 'ses_all_2'])

    resolveSlow({ sessions: [session('ses_1')], total: 1 })
    await slow
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['ses_2'])
    expect(workspace.history.map((entry) => entry.id)).toEqual(['ses_all_1', 'ses_all_2'])
  })

  it('preserves active sidebar filters across background refreshes while keeping history unfiltered', async () => {
    const workspace = setup([session('ses_1', { cwd: '/proj' }), session('ses_2', { cwd: '/proj' })])
    await workspace.openSession('ses_1')
    const settings = useSettingsStore()
    settings.update((draft) => {
      draft.sidebarHistoryCreatorFilter = 'user'
      draft.sidebarHistoryCurrentDir = true
    })
    workspace.historyQuery = 'alpha'
    workspace.historyCreator = 'ses_lead'
    api.listHistory.mockClear()
    api.listHistoryPage.mockClear()
    api.listHistory.mockResolvedValue([session('ses_all'), session('ses_filtered')])
    api.listHistoryPage.mockImplementation((options?: { query?: string }) =>
      Promise.resolve({
        sessions: options?.query ? [session('ses_filtered')] : [session('ses_all'), session('ses_filtered')],
        total: options?.query ? 1 : 2,
      }),
    )

    await workspace.closeSession('ses_2')
    await vi.waitFor(() => {
      expect(api.listHistory).toHaveBeenCalledWith({ cwd: undefined, limit: 200 })
      expect(api.listHistoryPage).toHaveBeenCalledWith({
        cwd: '/proj',
        creator: 'ses_lead',
        query: 'alpha',
        limit: 50,
        offset: 0,
        excludeLive: true,
      })
      expect(workspace.history.map((entry) => entry.id)).toEqual(['ses_all', 'ses_filtered'])
      expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['ses_filtered'])
    })
  })

  it('paginates sidebar history with sparse slots, dedupes in-flight pages, and drops stale page fetches', async () => {
    const workspace = setup([])
    const makePage = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => session(`h_${offset + idx}`, { live: false }))

    api.listHistoryPage.mockResolvedValueOnce({ sessions: makePage(0, 50), total: 250 })
    await workspace.refreshSidebarHistory()
    expect(api.listHistoryPage).toHaveBeenCalledTimes(1)
    expect(api.listHistoryPage).toHaveBeenLastCalledWith({
      cwd: undefined,
      creator: undefined,
      query: undefined,
      limit: 50,
      offset: 0,
      excludeLive: true,
    })
    expect(workspace.sidebarHistoryTotal).toBe(250)
    expect(workspace.sidebarHistorySlots).toHaveLength(250)
    expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_0')
    expect(workspace.sidebarHistorySlots[49]?.id).toBe('h_49')
    expect(workspace.sidebarHistorySlots[50]).toBeUndefined()
    expect(workspace.sidebarHistory).toHaveLength(50)

    // Already loaded page 0 triggers zero requests.
    api.listHistoryPage.mockClear()
    await workspace.ensureSidebarHistoryRange(0, 30)
    expect(api.listHistoryPage).not.toHaveBeenCalled()

    // Concurrent range calls covering page 4 dedupe into one offset=200 request.
    let resolvePage4!: (value: { sessions: SessionInfo[]; total: number }) => void
    api.listHistoryPage.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolvePage4 = resolve
        }),
    )
    const reqA = workspace.ensureSidebarHistoryRange(200, 220)
    const reqB = workspace.ensureSidebarHistoryRange(210, 240)
    expect(api.listHistoryPage).toHaveBeenCalledTimes(1)
    expect(api.listHistoryPage).toHaveBeenLastCalledWith({
      cwd: undefined,
      creator: undefined,
      query: undefined,
      limit: 50,
      offset: 200,
      excludeLive: true,
    })
    resolvePage4({ sessions: makePage(200, 50), total: 250 })
    await Promise.all([reqA, reqB])
    expect(workspace.sidebarHistorySlots[200]?.id).toBe('h_200')
    expect(workspace.sidebarHistorySlots[249]?.id).toBe('h_249')
    expect(workspace.sidebarHistorySlots[100]).toBeUndefined()
    expect(workspace.sidebarHistory).toHaveLength(100)

    // In-flight page 2 response arriving after a filter refresh must be discarded.
    let resolveStalePage2!: (value: { sessions: SessionInfo[]; total: number }) => void
    api.listHistoryPage.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveStalePage2 = resolve
        }),
    )
    const stalePage2 = workspace.ensureSidebarHistoryRange(100, 120)
    api.listHistoryPage.mockResolvedValueOnce({
      sessions: [session('filtered_0', { live: false })],
      total: 1,
    })
    await workspace.refreshSidebarHistory({ query: 'filtered' })
    resolveStalePage2({ sessions: makePage(100, 50), total: 250 })
    await stalePage2
    expect(workspace.sidebarHistoryTotal).toBe(1)
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['filtered_0'])
  })

  it('falls back to api.listHistory when api.listHistoryPage is unavailable', async () => {
    const workspace = setup([])
    const saved = api.listHistoryPage
    ;(api as { listHistoryPage?: unknown }).listHistoryPage = undefined
    try {
      api.listHistory.mockResolvedValueOnce([session('legacy_1', { live: false })])
      await workspace.refreshSidebarHistory({ query: 'leg' })
      expect(api.listHistory).toHaveBeenCalledWith({
        cwd: undefined,
        creator: undefined,
        query: 'leg',
        limit: 50,
        excludeLive: true,
      })
      expect(workspace.sidebarHistoryTotal).toBe(1)
      expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['legacy_1'])
    } finally {
      api.listHistoryPage = saved
    }
  })

  it('blocks ensureSidebarHistoryRange while refreshSidebarHistory is in flight and avoids permanent holes across concurrent refreshes', async () => {
    const workspace = setup([])
    const makePage = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => session(`h_${offset + idx}`, { live: false }))

    api.listHistoryPage.mockResolvedValueOnce({ sessions: makePage(0, 50), total: 250 })
    await workspace.refreshSidebarHistory()

    // Start page 2 fetch, then start a refresh while page 2 is still in flight.
    let resolvePage2!: (value: { sessions: SessionInfo[]; total: number }) => void
    let resolveRefresh2!: (value: { sessions: SessionInfo[]; total: number }) => void
    api.listHistoryPage
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolvePage2 = resolve
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveRefresh2 = resolve
          }),
      )
    const inFlightPage2 = workspace.ensureSidebarHistoryRange(100, 120)
    const refresh2 = workspace.refreshSidebarHistory()

    // While refresh is in flight, existing slots remain intact and ensureSidebarHistoryRange is a no-op.
    expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_0')
    await workspace.ensureSidebarHistoryRange(200, 220)
    expect(api.listHistoryPage).toHaveBeenCalledTimes(3)

    // Stale page 2 resolves before refresh completes -> discarded, no hole in loadedPages.
    resolvePage2({ sessions: makePage(100, 50), total: 250 })
    await inFlightPage2
    expect(workspace.sidebarHistorySlots[100]).toBeUndefined()

    resolveRefresh2({ sessions: makePage(0, 50), total: 250 })
    await refresh2

    api.listHistoryPage.mockResolvedValueOnce({ sessions: makePage(100, 50), total: 250 })
    await workspace.ensureSidebarHistoryRange(100, 120)
    expect(workspace.sidebarHistorySlots[100]?.id).toBe('h_100')

    // Pre-existing page 3 resolving AFTER a newer refresh finished must also be discarded without blocking retries.
    let resolveStalePage3!: (value: { sessions: SessionInfo[]; total: number }) => void
    api.listHistoryPage.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveStalePage3 = resolve
        }),
    )
    const stalePage3 = workspace.ensureSidebarHistoryRange(150, 170)
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makePage(0, 50), total: 250 })
    await workspace.refreshSidebarHistory()
    resolveStalePage3({ sessions: makePage(150, 50), total: 250 })
    await stalePage3
    expect(workspace.sidebarHistorySlots[150]).toBeUndefined()

    api.listHistoryPage.mockResolvedValueOnce({ sessions: makePage(150, 50), total: 250 })
    await workspace.ensureSidebarHistoryRange(150, 170)
    expect(workspace.sidebarHistorySlots[150]?.id).toBe('h_150')
  })

  it('invalidates shifted loaded pages after deleteHistory when page-boundary gaps appear', async () => {
    const workspace = setup([])
    const makePage = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => session(`h_${offset + idx}`, { live: false }))

    api.listHistoryPage.mockResolvedValueOnce({ sessions: makePage(0, 50), total: 100 })
    await workspace.refreshSidebarHistory()
    expect(workspace.sidebarHistorySlots[49]?.id).toBe('h_49')
    expect(workspace.sidebarHistorySlots[50]).toBeUndefined()

    await workspace.deleteHistory('h_10')
    expect(api.deleteSession).toHaveBeenCalledWith('h_10')
    expect(workspace.sidebarHistoryTotal).toBe(99)
    expect(workspace.sidebarHistorySlots[49]).toBeUndefined()

    // Page 0 now has an undefined tail slot, so ensureSidebarHistoryRange must reload page 0.
    api.listHistoryPage.mockClear()
    const shiftedPage0 = [...makePage(0, 10), ...makePage(11, 40)]
    api.listHistoryPage.mockResolvedValueOnce({ sessions: shiftedPage0, total: 99 })
    await workspace.ensureSidebarHistoryRange(40, 50)
    expect(api.listHistoryPage).toHaveBeenCalledTimes(1)
    expect(api.listHistoryPage).toHaveBeenLastCalledWith({
      cwd: undefined,
      creator: undefined,
      query: undefined,
      limit: 50,
      offset: 0,
      excludeLive: true,
    })
    expect(workspace.sidebarHistorySlots[49]?.id).toBe('h_50')

    // When page 1 is also loaded (no undefined gaps), deleting an entry keeps both pages loaded.
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makePage(51, 49), total: 99 })
    await workspace.ensureSidebarHistoryRange(50, 99)
    await workspace.deleteHistory('h_12')
    api.listHistoryPage.mockClear()
    await workspace.ensureSidebarHistoryRange(0, 98)
    expect(api.listHistoryPage).not.toHaveBeenCalled()
  })

  it('removes a resumed history session from history and sidebarHistory in-place without extra RPCs and does not reload on gone sessions frames', async () => {
    const workspace = setup([session('s_live')])
    const h1 = session('h_1', { live: false, updated_at: 200 })
    const h2 = session('h_2', { live: false, updated_at: 100 })
    api.listHistory.mockResolvedValueOnce([h1, h2])
    api.listHistoryPage.mockResolvedValueOnce({ sessions: [h1, h2], total: 2 })
    await Promise.all([workspace.refreshHistory(), workspace.refreshSidebarHistory()])
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h_1', 'h_2'])

    api.listHistory.mockClear()
    api.listHistoryPage.mockClear()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('s_live'), session('h_1', { live: true })],
    })
    expect(api.listHistory).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
    expect(workspace.history.map((entry) => entry.id)).toEqual(['h_2'])
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h_2'])
    expect(workspace.sidebarHistoryTotal).toBe(1)

    // A live session disappearing in a sessions frame waits for history_changed rather than reloading history.
    workspace.onFrame({ kind: 'sessions', sessions: [session('s_live')] })
    expect(api.listHistory).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
  })

  it('upgrades legacy listHistoryPage responses without total to limit 200 and keeps local filtering', async () => {
    const workspace = setup([])
    const makePage = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => session(`leg_${offset + idx}`, { live: false }))

    api.listHistoryPage
      .mockResolvedValueOnce({ sessions: makePage(0, 50), total: 50, legacy: true })
      .mockResolvedValueOnce({ sessions: makePage(0, 120), total: 120, legacy: true })
    await workspace.refreshSidebarHistory()
    expect(api.listHistoryPage).toHaveBeenCalledTimes(2)
    expect(api.listHistoryPage).toHaveBeenNthCalledWith(1, {
      cwd: undefined,
      creator: undefined,
      query: undefined,
      limit: 50,
      offset: 0,
      excludeLive: true,
    })
    expect(api.listHistoryPage).toHaveBeenNthCalledWith(2, {
      cwd: undefined,
      creator: undefined,
      query: undefined,
      limit: 200,
      offset: 0,
      excludeLive: true,
    })
    expect(workspace.sidebarHistory).toHaveLength(120)
    expect(workspace.sidebarHistoryTotal).toBe(120)
    expect(workspace.sidebarHistoryLoaded).toBe(true)
    expect(workspace.sidebarHistorySynced).toBe(false)
  })
})

describe('agents', () => {
  it('cycles forward and backward through the configured agents, wrapping around', async () => {
    const workspace = setup([session('ses_1', { agent: 'build' })])
    api.setAgent.mockImplementation((id: string, agent: string) => Promise.resolve(session(id, { agent })))
    await workspace.cycleAgent('ses_1', -1)
    expect(api.setAgent).toHaveBeenLastCalledWith('ses_1', 'review')
    await workspace.cycleAgent('ses_1', 1)
    expect(api.setAgent).toHaveBeenLastCalledWith('ses_1', 'build')
  })
})

describe('split view', () => {
  async function inSplit(extraSessions: ReturnType<typeof session>[] = []) {
    const workspace = setup([
      session('ses_1'),
      session('ses_2', { attached: 0 }),
      session('ses_3', { attached: 2 }),
      ...extraSessions,
    ])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    api.detach.mockClear()
    await workspace.enterSplit()
    // The hidden foreground session stays attached (attached: 1).
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        session('ses_1', { attached: 1 }),
        session('ses_2', { attached: 0 }),
        session('ses_3', { attached: 2 }),
        ...extraSessions,
      ],
    })
    return workspace
  }

  it('keeps the current foreground session attached (hidden), watches only background tiles, and starts unfocused', async () => {
    const workspace = await inSplit()
    expect(api.watchAll).toHaveBeenCalledWith(true)
    expect(api.detach).not.toHaveBeenCalled()
    expect(api.attach).toHaveBeenCalledWith('ses_2', false, 50)
    expect(workspace.tileIds).toEqual(['ses_2']) // ses_1 is hidden foreground, ses_3 is in another window
    expect(workspace.visibleSessionIds).toEqual(['ses_2'])
    expect(workspace.focusedId).toBeUndefined()
    expect(workspace.chat('ses_1').attachment).toBe('foreground')
    expect(workspace.chat('ses_2').attachment).toBe('watching')
  })

  it('focuses a tile and allows deselecting it', async () => {
    const workspace = await inSplit()
    workspace.focusTile('ses_2')
    expect(workspace.focusedId).toBe('ses_2')
    workspace.focusTile(undefined)
    expect(workspace.focusedId).toBeUndefined()
  })

  it('zooms a tile and returns to the grid', async () => {
    const workspace = await inSplit()
    workspace.zoomTile('ses_2')
    expect(workspace.visibleSessionIds).toEqual(['ses_2'])
    expect(workspace.focusedId).toBe('ses_2')
    expect(workspace.currentId).toBe('ses_1')
    workspace.unzoom()
    expect(workspace.visibleSessionIds).toEqual(['ses_2'])
  })

  it('leaving brings the zoomed tile (or original open session) back to the foreground and detaches the previous foreground session', async () => {
    const workspace = await inSplit()
    workspace.zoomTile('ses_2')
    api.attach.mockClear()
    api.detach.mockClear()
    await workspace.leaveSplit()
    expect(api.watchAll).toHaveBeenLastCalledWith(false)
    expect(api.attach).toHaveBeenCalledWith('ses_2', true, 50)
    expect(api.detach).toHaveBeenCalledWith('ses_1')
    expect(workspace.chat('ses_1').attachment).toBe('detached')
    expect(workspace.chat('ses_2').attachment).toBe('foreground')
    expect(workspace.mode).toBe('single')
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.zoomedId).toBeUndefined()
    expect(workspace.tileFocusId).toBeUndefined()
  })

  it('leaving without zoom keeps the hidden foreground session attached without re-attaching and detaches tiles', async () => {
    const workspace = await inSplit()
    api.attach.mockClear()
    api.detach.mockClear()
    await workspace.leaveSplit()
    expect(api.attach).not.toHaveBeenCalled()
    expect(api.detach).toHaveBeenCalledWith('ses_2')
    expect(workspace.chat('ses_1').attachment).toBe('foreground')
    expect(workspace.chat('ses_2').attachment).toBe('detached')
    expect(workspace.currentId).toBe('ses_1')
  })

  it('handles an empty split view when only the foreground session is live', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    await workspace.enterSplit()
    expect(workspace.tileIds).toEqual([])
    expect(workspace.focusedId).toBeUndefined()
    expect(workspace.chat('ses_1').attachment).toBe('foreground')
    api.attach.mockClear()
    await workspace.leaveSplit()
    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.chat('ses_1').attachment).toBe('foreground')
  })

  it('moves the focus to the neighbouring tile', async () => {
    const workspace = await inSplit([session('ses_4', { attached: 0 })])
    workspace.setTileRects([
      { x: 0, y: 0, width: 100, height: 100 },
      { x: 110, y: 0, width: 100, height: 100 },
    ])
    workspace.moveTileFocus(1, 0)
    expect(workspace.focusedId).toBe('ses_2')
    workspace.moveTileFocus(1, 0)
    expect(workspace.focusedId).toBe('ses_4')
    workspace.moveTileFocus(1, 0)
    expect(workspace.focusedId).toBe('ses_4')
  })

  it('leaves split view and opens the requested live or history session even when another tile is zoomed', async () => {
    const workspace = await inSplit([session('ses_4', { attached: 0 })])
    workspace.zoomTile('ses_2')
    api.attach.mockClear()
    api.detach.mockClear()
    const resumedHistory = session('ses_hist', { live: true, attached: 1 })
    api.attach.mockImplementationOnce(() =>
      Promise.resolve(snapshot([userMessage('u1', 'old')], { info: resumedHistory })),
    )

    await workspace.openSession('ses_hist')
    await nextTick()
    expect(workspace.mode).toBe('single')
    expect(workspace.currentId).toBe('ses_hist')
    expect(workspace.zoomedId).toBeUndefined()
    expect(workspace.live.some((entry) => entry.id === 'ses_hist')).toBe(true)
    expect(workspace.chat('ses_hist').attachment).toBe('foreground')
    expect(api.watchAll).toHaveBeenLastCalledWith(false)
    expect(api.attach).toHaveBeenCalledWith('ses_hist', true, 50)
    expect(api.detach).not.toHaveBeenCalledWith('ses_hist')
    const detached = api.detach.mock.calls.map(([id]) => id as string).sort()
    expect(detached).toEqual(['ses_1', 'ses_2', 'ses_4'])

    // Subsequent live events keep updating ses_hist, and reconnect re-attaches it in foreground.
    workspace.onFrame({
      kind: 'event',
      session_id: 'ses_hist',
      event: { type: 'message', message: userMessage('u2', 'after open') },
    })
    await painted()
    expect(workspace.chat('ses_hist').seqOf('u2')).toBe(1)

    api.attach.mockClear()
    api.listSessions.mockResolvedValue([resumedHistory])
    await workspace.onConnected(true, { url: 'ws://x/ws', cwd: '/work', sessionId: undefined, split: false })
    expect(api.attach).toHaveBeenCalledWith('ses_hist', true, 50)
    expect(workspace.chat('ses_hist').attachment).toBe('foreground')
  })

  it('clears zoomedId when the zoomed tile session is closed or gone', async () => {
    const workspace = await inSplit([session('ses_4', { attached: 0 })])
    workspace.zoomTile('ses_2')
    expect(workspace.zoomedId).toBe('ses_2')
    await workspace.closeSession('ses_2')
    expect(workspace.zoomedId).toBeUndefined()
  })
})

describe('stash groups and splitFilter', () => {
  it('updates groups on groups_changed, supports stash RPCs, and filters split tileIds by parent', async () => {
    const group1 = { id: 'g1', name: 'Batch', locked: false, created_at: 1, updated_at: 1, members: [] }
    Object.assign(api, {
      listGroups: vi.fn().mockResolvedValue([group1]),
      stashAll: vi.fn().mockResolvedValue({ group: group1, groups: [group1] }),
      restoreGroup: vi.fn().mockResolvedValue({ restored_ids: ['ses_1'], groups: [] }),
      renameGroup: vi.fn().mockResolvedValue([{ ...group1, name: 'Renamed' }]),
      setGroupLocked: vi.fn().mockResolvedValue([{ ...group1, locked: true }]),
      deleteGroup: vi.fn().mockResolvedValue([]),
    })
    const workspace = setup([
      session('ses_1', { attached: 0, parent: null }),
      session('ses_2', { attached: 0, parent: 'ses_1' }),
      session('ses_3', { attached: 0, parent: 'ses_other' }),
    ])
    expect(workspace.tileIds).toEqual(['ses_1', 'ses_2', 'ses_3'])
    workspace.setSplitFilter('user')
    expect(workspace.tileIds).toEqual(['ses_1'])
    workspace.setSplitFilter('ses_1')
    expect(workspace.tileIds).toEqual(['ses_2'])
    workspace.setSplitFilter('all')
    expect(workspace.tileIds).toEqual(['ses_1', 'ses_2', 'ses_3'])

    workspace.onFrame({ kind: 'groups_changed', groups: [group1] })
    expect(workspace.groups).toEqual([group1])
    await workspace.renameGroup('g1', 'Renamed')
    expect(workspace.groups[0]?.name).toBe('Renamed')
    await workspace.setGroupLocked('g1', true)
    expect(workspace.groups[0]?.locked).toBe(true)
    await workspace.deleteGroup('g1')
    expect(workspace.groups).toEqual([])
    await workspace.stashAll('Batch')
    expect(workspace.groups).toEqual([group1])
    await workspace.restoreGroup('g1')
    expect(workspace.groups).toEqual([])
  })

  it('groups split tiles by root task, following closed ancestors through the history', async () => {
    const workspace = setup([
      session('ses_root', { created_at: 0, attached: 1 }), // open in another window: no tile
      session('ses_u', { created_at: 6, attached: 0, parent: null }),
      session('ses_d1', { created_at: 10, attached: 0, parent: 'ses_root' }),
      session('ses_d2', { created_at: 8, attached: 0, parent: 'ses_mid' }),
      session('ses_d3', { created_at: 4, attached: 0, parent: 'ses_root' }),
    ])
    // Until the history tells otherwise, the chain of ses_d2 ends at the closed ses_mid.
    expect(workspace.tileIds).toEqual(['ses_d3', 'ses_d1', 'ses_u', 'ses_d2'])

    api.listHistory.mockResolvedValue([
      session('ses_mid', { created_at: 2, attached: 0, live: false, parent: 'ses_root' }),
    ])
    await workspace.refreshHistory()
    // The closed ses_mid (2) comes before its sibling ses_d3 (4) under ses_root, so ses_d2 leads
    // the group, which comes before the older user-created ses_u.
    expect(workspace.tileIds).toEqual(['ses_d2', 'ses_d3', 'ses_d1', 'ses_u'])
  })

  it('restores a group member at targetIndex, protects pending order across setLive, clamps pins, and rolls back on failure', async () => {
    let resolveRestore!: (value: { restored: boolean; groups: unknown[] }) => void
    const restorePromise = new Promise<{ restored: boolean; groups: unknown[] }>((resolve) => {
      resolveRestore = resolve
    })
    const workspace = setup([session('ses_p1', { pinned_at: 100 }), session('ses_1'), session('ses_2')])
    const settingsStore = useSettingsStore()
    const restoredSession = session('ses_stashed', { created_at: 999 })
    api.listSessions.mockResolvedValue([
      session('ses_p1', { pinned_at: 100 }),
      session('ses_1'),
      session('ses_2'),
      restoredSession,
    ])
    api.restoreGroupMember.mockReturnValueOnce(restorePromise)

    // Optimistic insert at index 2 (between ses_1 and ses_2).
    const pendingCall = workspace.restoreGroupMember('g1', 'ses_stashed', {
      targetIndex: 2,
      pinned: false,
    })
    expect(settingsStore.settings.sidebarRunningOrder).toEqual(['ses_p1', 'ses_1', 'ses_stashed', 'ses_2'])

    // Intermediate sessions broadcast before restore settles must not prune ses_stashed.
    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('ses_p1', { pinned_at: 100 }), session('ses_1'), session('ses_2')],
    })
    expect(settingsStore.settings.sidebarRunningOrder).toEqual(['ses_p1', 'ses_1', 'ses_stashed', 'ses_2'])

    // Concurrent second restore and live reorder while ses_stashed is pending preserve ses_stashed's slot.
    let resolveSecond!: (value: { restored: boolean; groups: unknown[] }) => void
    const secondPromise = new Promise<{ restored: boolean; groups: unknown[] }>((resolve) => {
      resolveSecond = resolve
    })
    const unpinnedInserted = session('ses_unpinned', { created_at: 1000 })
    api.restoreGroupMember.mockReturnValueOnce(secondPromise)
    api.listSessions.mockResolvedValue([
      session('ses_p1', { pinned_at: 100 }),
      session('ses_1'),
      session('ses_2'),
      restoredSession,
      unpinnedInserted,
    ])
    const secondCall = workspace.restoreGroupMember('g1', 'ses_unpinned', {
      targetIndex: 1,
      pinned: false,
    })
    expect(settingsStore.settings.sidebarRunningOrder).toEqual([
      'ses_p1',
      'ses_unpinned',
      'ses_1',
      'ses_stashed',
      'ses_2',
    ])
    workspace.moveRunningSession('ses_2', 1)
    expect(settingsStore.settings.sidebarRunningOrder).toEqual([
      'ses_p1',
      'ses_unpinned',
      'ses_2',
      'ses_1',
      'ses_stashed',
    ])

    resolveRestore({ restored: true, groups: [] })
    resolveSecond({ restored: true, groups: [] })
    await expect(pendingCall).resolves.toBe(true)
    await expect(secondCall).resolves.toBe(true)
    expect(workspace.live.map((entry) => entry.id)).toEqual([
      'ses_p1',
      'ses_unpinned',
      'ses_2',
      'ses_1',
      'ses_stashed',
    ])

    // Pin boundary clamping: unpinned cannot precede pinned; pinned cannot follow unpinned.
    const unpinnedClamped = session('ses_unpinned_2', { created_at: 1002 })
    api.restoreGroupMember.mockResolvedValueOnce({ restored: true, groups: [] })
    api.listSessions.mockResolvedValueOnce([
      session('ses_p1', { pinned_at: 100 }),
      unpinnedClamped,
      unpinnedInserted,
      session('ses_2'),
      session('ses_1'),
      restoredSession,
    ])
    await workspace.restoreGroupMember('g1', 'ses_unpinned_2', { targetIndex: 0, pinned: false })
    expect(workspace.live.map((entry) => entry.id)).toEqual([
      'ses_p1',
      'ses_unpinned_2',
      'ses_unpinned',
      'ses_2',
      'ses_1',
      'ses_stashed',
    ])

    const pinnedInserted = session('ses_p2', { pinned_at: 50, created_at: 1001 })
    api.restoreGroupMember.mockResolvedValueOnce({ restored: true, groups: [] })
    api.listSessions.mockResolvedValueOnce([
      session('ses_p1', { pinned_at: 100 }),
      pinnedInserted,
      unpinnedClamped,
      unpinnedInserted,
      session('ses_2'),
      session('ses_1'),
      restoredSession,
    ])
    await workspace.restoreGroupMember('g1', 'ses_p2', { targetIndex: 99, pinned: true })
    expect(workspace.live.map((entry) => entry.id)).toEqual([
      'ses_p1',
      'ses_p2',
      'ses_unpinned_2',
      'ses_unpinned',
      'ses_2',
      'ses_1',
      'ses_stashed',
    ])

    // Failure rollback and restored=false rollback.
    api.restoreGroupMember.mockRejectedValueOnce(new Error('rpc failed'))
    await expect(
      workspace.restoreGroupMember('g1', 'ses_fail', { targetIndex: 2, pinned: false }),
    ).rejects.toThrow('rpc failed')
    expect(settingsStore.settings.sidebarRunningOrder).not.toContain('ses_fail')

    api.restoreGroupMember.mockResolvedValueOnce({ restored: false, groups: [] })
    api.listSessions.mockResolvedValueOnce(workspace.live)
    await expect(
      workspace.restoreGroupMember('g1', 'ses_missing', { targetIndex: 2, pinned: false }),
    ).resolves.toBe(false)
    expect(settingsStore.settings.sidebarRunningOrder).not.toContain('ses_missing')

    // Already-live member moves directly without rolling back when restored=false.
    api.restoreGroupMember.mockResolvedValueOnce({ restored: false, groups: [] })
    api.listSessions.mockResolvedValueOnce(workspace.live)
    await expect(
      workspace.restoreGroupMember('g1', 'ses_2', { targetIndex: 2, pinned: false }),
    ).resolves.toBe(false)
    expect(workspace.live.map((entry) => entry.id)).toEqual([
      'ses_p1',
      'ses_p2',
      'ses_2',
      'ses_unpinned_2',
      'ses_unpinned',
      'ses_1',
      'ses_stashed',
    ])
  })

  it('keeps background sessions attached across splitFilter switches until leaving split', async () => {
    const workspace = setup([
      session('ses_cur', { attached: 0, parent: null }),
      session('ses_1', { attached: 0, parent: null }),
      session('ses_2', { attached: 0, parent: 'ses_1' }),
      session('ses_3', { attached: 0, parent: 'ses_other' }),
    ])
    await workspace.openSession('ses_cur')
    await workspace.enterSplit()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        session('ses_cur', { attached: 1, parent: null }),
        session('ses_1', { attached: 0, parent: null }),
        session('ses_2', { attached: 0, parent: 'ses_1' }),
        session('ses_3', { attached: 0, parent: 'ses_other' }),
      ],
    })
    expect(workspace.allSplitTileIds).toEqual(['ses_1', 'ses_2', 'ses_3'])
    expect(workspace.tileIds).toEqual(['ses_1', 'ses_2', 'ses_3'])
    expect(workspace.chat('ses_1').attachment).toBe('watching')
    expect(workspace.chat('ses_2').attachment).toBe('watching')
    expect(workspace.chat('ses_3').attachment).toBe('watching')

    api.attach.mockClear()
    api.detach.mockClear()

    workspace.setSplitFilter('user')
    await nextTick()
    await Promise.resolve()
    expect(workspace.tileIds).toEqual(['ses_1'])
    expect(workspace.allSplitTileIds).toEqual(['ses_1', 'ses_2', 'ses_3'])
    expect(api.detach).not.toHaveBeenCalled()
    expect(api.attach).not.toHaveBeenCalled()

    workspace.setSplitFilter('ses_1')
    await nextTick()
    await Promise.resolve()
    expect(workspace.tileIds).toEqual(['ses_2'])
    expect(api.detach).not.toHaveBeenCalled()
    expect(api.attach).not.toHaveBeenCalled()

    workspace.setSplitFilter('all')
    await nextTick()
    await Promise.resolve()
    expect(workspace.tileIds).toEqual(['ses_1', 'ses_2', 'ses_3'])
    expect(api.detach).not.toHaveBeenCalled()
    expect(api.attach).not.toHaveBeenCalled()

    await workspace.leaveSplit()
    expect(api.detach).toHaveBeenCalledWith('ses_1')
    expect(api.detach).toHaveBeenCalledWith('ses_2')
    expect(api.detach).toHaveBeenCalledWith('ses_3')
  })
})

describe('cross-directory config sync', () => {
  it('reloads config silently when switching focus to a session in a different directory', async () => {
    const workspace = setup([
      session('ses_1', { cwd: '/proj-a', attached: 0 }),
      session('ses_2', { cwd: '/proj-b', attached: 0 }),
      session('ses_3', { cwd: '/proj-b', attached: 0 }),
    ])
    await workspace.openSession('ses_1')
    expect(connection.loadConfig).toHaveBeenLastCalledWith('/proj-a', { silentWarnings: true })

    connection.loadConfig.mockClear()
    await workspace.openSession('ses_2')
    expect(connection.loadConfig).toHaveBeenCalledTimes(1)
    expect(connection.loadConfig).toHaveBeenCalledWith('/proj-b', { silentWarnings: true })

    connection.loadConfig.mockClear()
    await workspace.openSession('ses_3')
    expect(connection.loadConfig).not.toHaveBeenCalled()

    await workspace.enterSplit()
    connection.loadConfig.mockClear()
    workspace.focusTile('ses_1')
    await vi.waitFor(() => {
      expect(connection.loadConfig).toHaveBeenCalledTimes(1)
      expect(connection.loadConfig).toHaveBeenCalledWith('/proj-a', { silentWarnings: true })
    })
  })

  it('loads config once on initial startup onConnected without duplicate watcher calls', async () => {
    const workspace = useWorkspaceStore()
    api.listSessions.mockResolvedValue([])
    await workspace.onConnected(false, {
      url: 'ws://x/ws',
      cwd: '/home/user',
      sessionId: undefined,
      split: false,
    })
    await nextTick()
    expect(connection.loadConfig).toHaveBeenCalledTimes(1)
    expect(connection.loadConfig).toHaveBeenCalledWith('/home/user')
  })
})

describe('session pinning', () => {
  it('pins and unpins a live session, promoting newly pinned sessions ahead of existing manual order', async () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    workspace.moveRunningSession('ses_2', 0)
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_2', 'ses_1', 'ses_3'])

    api.setPinned.mockResolvedValueOnce(session('ses_3', { pinned_at: 500 }))
    await workspace.setSessionPinned('ses_3', true)
    expect(api.setPinned).toHaveBeenCalledWith('ses_3', true)
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_3', 'ses_2', 'ses_1'])
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({
      sidebarRunningOrder: ['ses_3', 'ses_2', 'ses_1'],
    })

    api.setPinned.mockResolvedValueOnce(session('ses_1', { pinned_at: 600 }))
    await workspace.setSessionPinned('ses_1', true)
    expect(workspace.live.map((entry) => entry.id)).toEqual(['ses_1', 'ses_3', 'ses_2'])

    api.setPinned.mockResolvedValueOnce(session('ses_1', { pinned_at: null }))
    await workspace.setSessionPinned('ses_1', false)
    expect(api.setPinned).toHaveBeenLastCalledWith('ses_1', false)
    expect(workspace.live[0]?.id).toBe('ses_3')
  })

  it('pins and unpins history sessions and re-sorts history lists', async () => {
    const workspace = setup([])
    const initialHistory = [
      session('h1', { live: false, updated_at: 200 }),
      session('h2', { live: false, updated_at: 100 }),
    ]
    api.listHistory.mockResolvedValueOnce(initialHistory)
    api.listHistoryPage.mockResolvedValueOnce({ sessions: initialHistory, total: 2 })
    await Promise.all([workspace.refreshHistory(), workspace.refreshSidebarHistory()])
    expect(workspace.history.map((entry) => entry.id)).toEqual(['h1', 'h2'])
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h1', 'h2'])

    api.setPinned.mockResolvedValueOnce(session('h2', { live: false, updated_at: 100, pinned_at: 900 }))
    await workspace.setSessionPinned('h2', true)
    expect(workspace.history.map((entry) => entry.id)).toEqual(['h2', 'h1'])
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h2', 'h1'])

    api.setPinned.mockResolvedValueOnce(session('h2', { live: false, updated_at: 100, pinned_at: null }))
    await workspace.setSessionPinned('h2', false)
    expect(workspace.history.map((entry) => entry.id)).toEqual(['h1', 'h2'])
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h1', 'h2'])
  })

  it('tie-breaks equal updated_at in sortHistory by id descending', async () => {
    const workspace = setup([])
    const initialHistory = [
      session('h_b', { live: false, updated_at: 100 }),
      session('h_a', { live: false, updated_at: 100 }),
    ]
    api.listHistory.mockResolvedValueOnce(initialHistory)
    api.listHistoryPage.mockResolvedValueOnce({ sessions: initialHistory, total: 2 })
    await Promise.all([workspace.refreshHistory(), workspace.refreshSidebarHistory()])

    api.setPinned.mockResolvedValueOnce(session('h_a', { live: false, updated_at: 100, pinned_at: 500 }))
    await workspace.setSessionPinned('h_a', true)
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h_a', 'h_b'])

    api.setPinned.mockResolvedValueOnce(session('h_a', { live: false, updated_at: 100, pinned_at: null }))
    await workspace.setSessionPinned('h_a', false)
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h_b', 'h_a'])
  })
  it('refreshes history when a history_changed frame arrives', async () => {
    const workspace = setup([])
    const changed = [session('h1', { live: false, pinned_at: 500 })]
    api.listHistory.mockResolvedValueOnce(changed)
    api.listHistoryPage.mockResolvedValueOnce({ sessions: changed, total: 1 })
    workspace.onFrame({ kind: 'history_changed' })
    await vi.waitFor(() => {
      expect(api.listHistory).toHaveBeenCalledWith({ cwd: undefined, limit: 200 })
      expect(api.listHistoryPage).toHaveBeenCalledWith({
        cwd: undefined,
        creator: undefined,
        query: undefined,
        limit: 50,
        offset: 0,
        excludeLive: true,
      })
      expect(workspace.history.map((entry) => entry.id)).toEqual(['h1'])
      expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h1'])
    })
  })
  it('triggers full refresh on reload history_changed change kind', async () => {
    const workspace = setup([])
    const changed = [session('h_reloaded', { live: false, closed_at: 900 })]
    api.listHistory.mockResolvedValueOnce(changed)
    api.listHistoryPage.mockResolvedValueOnce({ sessions: changed, total: 1 })
    workspace.onFrame({ kind: 'history_changed', change: { kind: 'reload' }, total: 1 })
    await vi.waitFor(() => {
      expect(api.listHistory).toHaveBeenCalledWith({ cwd: undefined, limit: 200 })
      expect(api.listHistoryPage).toHaveBeenCalledWith({
        cwd: undefined,
        creator: undefined,
        query: undefined,
        limit: 50,
        offset: 0,
        excludeLive: true,
      })
      expect(workspace.history.map((entry) => entry.id)).toEqual(['h_reloaded'])
      expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h_reloaded'])
    })
  })

  it('applies incremental history_changed (upserted/pinned/deleted) at top without extra RPCs and preserves cached pages', async () => {
    const workspace = setup([])
    const makeBatch = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => {
        const n = offset + idx
        return session(`h_${n}`, { live: false, closed_at: 10_000 - n, updated_at: 10_000 - n })
      })
    const page0 = makeBatch(0, 50)
    const page1 = makeBatch(50, 50)
    api.listHistory.mockResolvedValueOnce([...page0, ...page1])
    api.listHistoryPage.mockResolvedValueOnce({ sessions: page0, total: 100 })
    await Promise.all([workspace.refreshHistory(), workspace.refreshSidebarHistory()])
    api.listHistoryPage.mockResolvedValueOnce({ sessions: page1, total: 100 })
    await workspace.ensureSidebarHistoryRange(50, 100)
    expect(workspace.sidebarHistory).toHaveLength(100)

    api.listHistory.mockClear()
    api.listHistoryPage.mockClear()

    const closed = session('h_new', { live: false, closed_at: 20_000, updated_at: 15_000 })
    workspace.onFrame({ kind: 'history_changed', change: { kind: 'upserted', session: closed }, total: 101 })
    expect(api.listHistory).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
    expect(workspace.history[0]?.id).toBe('h_new')
    expect(workspace.sidebarHistoryTotal).toBe(101)
    expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_new')
    expect(workspace.sidebarHistorySlots[1]?.id).toBe('h_0')
    expect(workspace.sidebarHistorySlots[50]?.id).toBe('h_49')
    expect(workspace.sidebarHistorySlots[100]?.id).toBe('h_99')
    // Subsequent cached page 1 stays valid with zero extra RPCs.
    await workspace.ensureSidebarHistoryRange(50, 100)
    expect(api.listHistoryPage).not.toHaveBeenCalled()

    const pinned = session('h_5', { live: false, closed_at: 9_995, updated_at: 9_995, pinned_at: 30_000 })
    workspace.onFrame({ kind: 'history_changed', change: { kind: 'pinned', session: pinned }, total: 101 })
    expect(api.listHistory).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
    expect(workspace.history[0]?.id).toBe('h_5')
    expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_5')
    expect(workspace.sidebarHistorySlots[1]?.id).toBe('h_new')
    expect(workspace.sidebarHistory.filter((entry) => entry.id === 'h_5')).toHaveLength(1)

    workspace.onFrame({
      kind: 'history_changed',
      change: { kind: 'deleted', session_id: 'h_new' },
      total: 100,
    })
    expect(api.listHistory).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
    expect(workspace.history.some((entry) => entry.id === 'h_new')).toBe(false)
    expect(workspace.sidebarHistoryTotal).toBe(100)
    expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_5')
    expect(workspace.sidebarHistorySlots[1]?.id).toBe('h_0')
    await workspace.ensureSidebarHistoryRange(0, 100)
    expect(api.listHistoryPage).not.toHaveBeenCalled()
  })

  it('defers visible updates when not at top, updates total and historyStaleTop, and silently refreshes page 0 on return to top', async () => {
    const workspace = setup([])
    const makeBatch = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => {
        const n = offset + idx
        return session(`h_${n}`, { live: false, closed_at: 10_000 - n, updated_at: 10_000 - n })
      })
    api.listHistory.mockResolvedValueOnce(makeBatch(0, 50))
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makeBatch(0, 50), total: 250 })
    await Promise.all([workspace.refreshHistory(), workspace.refreshSidebarHistory()])
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makeBatch(200, 50), total: 250 })
    await workspace.ensureSidebarHistoryRange(200, 250)

    workspace.setHistoryAtTop(false)
    expect(workspace.historyAtTop).toBe(false)
    api.listHistory.mockClear()
    api.listHistoryPage.mockClear()

    const fresh = session('h_fresh', { live: false, closed_at: 20_000, updated_at: 20_000 })
    workspace.onFrame({ kind: 'history_changed', change: { kind: 'upserted', session: fresh }, total: 251 })
    expect(api.listHistory).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
    expect(workspace.history[0]?.id).toBe('h_fresh')
    expect(workspace.historyStaleTop).toBe(true)
    expect(workspace.sidebarHistoryTotal).toBe(251)
    expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_0')
    expect(workspace.sidebarHistorySlots[200]?.id).toBe('h_200')

    // Returning to top clears historyStaleTop and silently refreshes page 0 without calling listHistory(200).
    api.listHistoryPage.mockResolvedValueOnce({ sessions: [fresh, ...makeBatch(0, 49)], total: 251 })
    workspace.setHistoryAtTop(true)
    expect(workspace.historyAtTop).toBe(true)
    expect(workspace.historyStaleTop).toBe(false)
    await vi.waitFor(() => {
      expect(api.listHistoryPage).toHaveBeenCalledTimes(1)
      expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_fresh')
    })
    expect(api.listHistory).not.toHaveBeenCalled()
  })

  it('resets historyStaleTop when history filters or search query change and ignores unfiltered total on filtered changes', async () => {
    const workspace = setup([])
    const matched = session('h_match', { live: false, cwd: '/proj', title: 'Match', closed_at: 500 })
    api.listHistoryPage.mockResolvedValueOnce({ sessions: [matched], total: 1 })
    workspace.historyQuery = 'Match'
    await workspace.refreshSidebarHistory()

    workspace.setHistoryAtTop(false)
    api.listHistory.mockClear()
    api.listHistoryPage.mockClear()
    const unmatched = session('h_other', { live: false, cwd: '/other', title: 'Other', closed_at: 900 })
    workspace.onFrame({
      kind: 'history_changed',
      change: { kind: 'upserted', session: unmatched },
      total: 99,
    })
    expect(workspace.historyStaleTop).toBe(true)
    expect(workspace.sidebarHistoryTotal).toBe(1)
    expect(api.listHistory).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()

    // Changing search query resets historyStaleTop synchronously.
    workspace.historyQuery = 'Next'
    expect(workspace.historyStaleTop).toBe(false)
    workspace.setHistoryAtTop(true)
    expect(api.listHistoryPage).not.toHaveBeenCalled()

    // At top with an active filter, non-matching upserted updates cost 0 RPCs and matching upserted updates in-place.
    api.listHistoryPage.mockResolvedValueOnce({ sessions: [matched], total: 1 })
    workspace.historyQuery = 'Match'
    await workspace.refreshSidebarHistory()
    api.listHistoryPage.mockClear()
    workspace.onFrame({
      kind: 'history_changed',
      change: { kind: 'upserted', session: unmatched },
      total: 100,
    })
    expect(workspace.sidebarHistoryTotal).toBe(1)
    expect(api.listHistoryPage).not.toHaveBeenCalled()

    const matched2 = session('h_match_2', { live: false, cwd: '/proj', title: 'Match 2', closed_at: 1000 })
    workspace.onFrame({
      kind: 'history_changed',
      change: { kind: 'upserted', session: matched2 },
      total: 101,
    })
    expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h_match_2', 'h_match'])
    expect(workspace.sidebarHistoryTotal).toBe(2)
    expect(api.listHistoryPage).not.toHaveBeenCalled()
  })

  it('deduplicates shifted page fetches when historyStaleTop is true without re-fetching that page', async () => {
    const workspace = setup([])
    const makeBatch = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => {
        const n = offset + idx
        return session(`h_${n}`, { live: false, closed_at: 10_000 - n, updated_at: 10_000 - n })
      })
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makeBatch(0, 50), total: 100 })
    await workspace.refreshSidebarHistory()

    workspace.setHistoryAtTop(false)
    const fresh = session('h_fresh', { live: false, closed_at: 20_000, updated_at: 20_000 })
    workspace.onFrame({ kind: 'history_changed', change: { kind: 'upserted', session: fresh }, total: 101 })
    expect(workspace.historyStaleTop).toBe(true)

    // Server shifted page 1 by +1 so h_49 appears at offset 50 as well as slot 49.
    api.listHistoryPage.mockClear()
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makeBatch(49, 50), total: 101 })
    await workspace.ensureSidebarHistoryRange(50, 100)
    expect(api.listHistoryPage).toHaveBeenCalledTimes(1)
    const ids = workspace.sidebarHistory.map((entry) => entry.id)
    expect(new Set(ids).size).toBe(ids.length)
    expect(ids.filter((id) => id === 'h_49')).toHaveLength(1)
    expect(workspace.sidebarHistorySlots[49]?.id).toBe('h_49')
    expect(workspace.sidebarHistorySlots[50]?.id).toBe('h_50')
    expect(workspace.sidebarHistorySlots[98]?.id).toBe('h_98')
    expect(workspace.sidebarHistorySlots[99]).toBeUndefined()

    // Page 1 is marked loaded so scrolling around the boundary does not re-fetch it.
    await workspace.ensureSidebarHistoryRange(50, 100)
    expect(api.listHistoryPage).toHaveBeenCalledTimes(1)
  })

  it('keeps historyStaleTop true when refresh fails so returning to top retries', async () => {
    const workspace = setup([])
    api.listHistoryPage.mockResolvedValueOnce({ sessions: [session('h_0', { live: false })], total: 1 })
    await workspace.refreshSidebarHistory()

    workspace.setHistoryAtTop(false)
    const fresh = session('h_fresh', { live: false, closed_at: 20_000, updated_at: 20_000 })
    workspace.onFrame({ kind: 'history_changed', change: { kind: 'upserted', session: fresh }, total: 2 })
    expect(workspace.historyStaleTop).toBe(true)

    // Direct refreshSidebarHistory failure keeps historyStaleTop true.
    api.listHistoryPage.mockRejectedValueOnce(new Error('network down'))
    await expect(workspace.refreshSidebarHistory()).rejects.toThrow('network down')
    expect(workspace.historyStaleTop).toBe(true)

    // Returning to top when refresh fails restores historyStaleTop so the next return retries.
    api.listHistoryPage.mockRejectedValueOnce(new Error('still down'))
    workspace.setHistoryAtTop(true)
    await vi.waitFor(() => {
      expect(useNoticesStore().notices.map((notice) => notice.text)).toContain('still down')
    })
    expect(workspace.historyStaleTop).toBe(true)

    workspace.setHistoryAtTop(false)
    api.listHistoryPage.mockResolvedValueOnce({
      sessions: [fresh, session('h_0', { live: false })],
      total: 2,
    })
    workspace.setHistoryAtTop(true)
    await vi.waitFor(() => {
      expect(workspace.sidebarHistory.map((entry) => entry.id)).toEqual(['h_fresh', 'h_0'])
    })
    expect(workspace.historyStaleTop).toBe(false)
  })

  it('invalidates cached non-first pages and refreshes when authoritativeTotal jumps by more than 1', async () => {
    const workspace = setup([])
    const makeBatch = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => {
        const n = offset + idx
        return session(`h_${n}`, { live: false, closed_at: 10_000 - n, updated_at: 10_000 - n })
      })
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makeBatch(0, 50), total: 150 })
    await workspace.refreshSidebarHistory()
    api.listHistoryPage.mockResolvedValueOnce({ sessions: makeBatch(100, 50), total: 150 })
    await workspace.ensureSidebarHistoryRange(100, 150)
    expect(workspace.sidebarHistorySlots[100]?.id).toBe('h_100')

    const batchA = session('h_batch_a', { live: false, closed_at: 20_000, updated_at: 20_000 })
    const batchB = session('h_batch_b', { live: false, closed_at: 21_000, updated_at: 21_000 })
    api.listHistoryPage.mockClear()
    api.listHistoryPage.mockResolvedValueOnce({
      sessions: [batchB, batchA, ...makeBatch(0, 48)],
      total: 152,
    })
    workspace.onFrame({ kind: 'history_changed', change: { kind: 'upserted', session: batchB }, total: 152 })
    expect(workspace.sidebarHistoryTotal).toBe(152)
    expect(workspace.sidebarHistorySlots[100]).toBeUndefined()

    await vi.waitFor(() => {
      expect(api.listHistoryPage).toHaveBeenCalledTimes(1)
      expect(workspace.sidebarHistorySlots[0]?.id).toBe('h_batch_b')
      expect(workspace.sidebarHistorySlots[1]?.id).toBe('h_batch_a')
    })
  })
})

describe('renameSession, setPeerName, and background error toast', () => {
  it('shows a current single-window error only at the tail, without a background notice', async () => {
    const live = session('ses_1')
    const workspace = setup([live])
    await workspace.openSession(live.id)
    await flushPromises()
    expect(workspace.mode).toBe('single')
    expect(workspace.currentId === live.id).toBe(true)
    const text = 'Session error' // Full Attach warnings are Toast frames, not session errors.
    workspace.onFrame({ kind: 'event', session_id: live.id, event: { type: 'error', text } })
    await painted()
    const last = workspace.chat(live.id).blocks.at(-1)
    expect(last?.kind === 'error' && last.text === text).toBe(true)
    expect(useNoticesStore().notices.length).toBe(0)
    workspace.resetForBackendSwitch()
  })

  it('renameSession calls api.setTitle, updates local state, and shows a toast', async () => {
    const initial = session('ses_1', { title: 'Old title', name: 'worker' })
    const updated = session('ses_1', { title: 'New title', name: 'worker' })
    const workspace = setup([initial])
    await workspace.openSession('ses_1')
    workspace.history = [initial]
    workspace.sidebarHistory = [initial]
    api.setTitle.mockResolvedValueOnce(updated)

    await workspace.renameSession('ses_1', 'New title')
    expect(api.setTitle).toHaveBeenCalledWith('ses_1', 'New title')
    expect(workspace.infoOf('ses_1')?.title).toBe('New title')
    expect(workspace.history[0]?.title).toBe('New title')
    expect(workspace.sidebarHistory[0]?.title).toBe('New title')
    expect(useNoticesStore().notices.map((n) => [n.level, n.text])).toEqual([
      ['info', 'Session renamed to "New title"'],
    ])
  })

  it('setPeerName calls peerCommand peers-name and toasts the result', async () => {
    const workspace = setup([session('ses_1')])
    api.peerCommand.mockResolvedValueOnce('Renamed to "alice".')
    await workspace.setPeerName('ses_1', 'alice')
    expect(api.peerCommand).toHaveBeenCalledWith('ses_1', 'peers-name', 'alice')
    expect(useNoticesStore().notices.map((n) => [n.level, n.text])).toEqual([['info', 'Renamed to "alice".']])
  })

  it('uses unified sessionLabel in background error toasts with id fallback', () => {
    const workspace = setup([
      session('ses_1', { title: 'Foreground', name: 'fg' }),
      session('ses_2', { title: 'Titled bg', name: 'peer-bg' }),
      session('ses_3', { title: '', name: 'named-bg' }),
    ])
    workspace.currentId = 'ses_1'
    workspace.onFrame({ kind: 'event', session_id: 'ses_2', event: { type: 'error', text: 'bad one' } })
    workspace.onFrame({ kind: 'event', session_id: 'ses_3', event: { type: 'error', text: 'bad two' } })
    workspace.onFrame({
      kind: 'event',
      session_id: 'ses_missing',
      event: { type: 'error', text: 'bad three' },
    })
    expect(useNoticesStore().notices.map((n) => n.text)).toEqual([
      'Titled bg: bad one',
      'named-bg: bad two',
      'ses_missing: bad three',
    ])
  })
})

describe('session resolution and target jumps', () => {
  it('resolves session ids and unique names prioritizing live over history and checks hasSession', async () => {
    const workspace = setup([
      session('ses_live', { name: 'worker' }),
      session('ses_dup1', { name: 'dup' }),
      session('ses_dup2', { name: 'dup' }),
    ])
    workspace.history = [
      session('ses_hist_same', { name: 'worker', live: false }),
      session('ses_hist', { name: 'helper', live: false }),
      session('ses_hdup1', { name: 'hdup', live: false }),
      session('ses_hdup2', { name: 'hdup', live: false }),
    ]
    // Touch a chat cache entry for a deleted session to verify it is ignored.
    workspace.chat('ses_deleted')

    expect(workspace.hasSession('ses_live')).toBe(true)
    expect(workspace.hasSession('ses_hist')).toBe(true)
    expect(workspace.hasSession('ses_deleted')).toBe(false)
    expect(workspace.hasSession('')).toBe(false)

    expect(workspace.resolveSessionId('ses_hist')).toBe('ses_hist')
    expect(workspace.resolveSessionId('worker')).toBe('ses_live')
    expect(workspace.resolveSessionId('helper')).toBe('ses_hist')
    expect(workspace.resolveSessionId('dup')).toBeUndefined()
    expect(workspace.resolveSessionId('hdup')).toBeUndefined()
    expect(workspace.resolveSessionId('ses_deleted')).toBeUndefined()
  })

  it('resolves reactive sessionLabel by id or unique name and syncs SessionEvent::Info', () => {
    const liveWorker = session('ses_live', { name: 'worker', title: 'Live Title' })
    const workspace = setup([
      liveWorker,
      session('ses_dup1', { name: 'dup', title: 'Dup 1' }),
      session('ses_dup2', { name: 'dup', title: 'Dup 2' }),
    ])
    workspace.history = [
      session('ses_live', { name: 'worker', title: 'Stale History Title', live: false }),
      session('ses_hist', { name: 'helper', title: 'History Title', live: false }),
    ]

    expect(workspace.sessionLabelById('ses_live')).toBe('Live Title')
    expect(workspace.sessionLabelById('ses_hist')).toBe('History Title')
    expect(workspace.sessionLabelById('ses_missing')).toBeUndefined()
    expect(workspace.sessionLabelById('')).toBeUndefined()

    expect(workspace.resolveSessionLabel('ses_live')).toBe('Live Title')
    expect(workspace.resolveSessionLabel('worker')).toBe('Live Title')
    expect(workspace.resolveSessionLabel('helper')).toBe('History Title')
    expect(workspace.resolveSessionLabel('dup')).toBeUndefined()
    expect(workspace.resolveSessionLabel('ses_missing')).toBeUndefined()

    workspace.onFrame({
      kind: 'event',
      session_id: 'ses_live',
      event: { type: 'info', info: { ...liveWorker, title: 'Updated Live Title' } },
    })
    expect(workspace.sessionLabelById('ses_live')).toBe('Updated Live Title')
    expect(workspace.resolveSessionLabel('worker')).toBe('Updated Live Title')
  })

  it('openSession resolves target message, jumps and sets pendingScrollSeq across switches and in-session jumps', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    api.attach.mockImplementation((id: string) => {
      if (id === 'ses_2') {
        return Promise.resolve(
          snapshot(
            [
              userMessage('u_old', 'zero'),
              assistantMessage('a_target', [
                {
                  ...toolPart('c1', 'done'),
                  name: 'send_message',
                  meta: { message_id: 'msg_9' },
                  output: 'ok',
                },
              ]),
              userMessage('u_new', 'two'),
            ],
            { info: session('ses_2') },
          ),
        )
      }
      return Promise.resolve(snapshot([userMessage('u1', 'hi')], { info: session(id) }))
    })

    await workspace.openSession('ses_1')
    api.attach.mockClear()
    await workspace.openSession('ses_2', { toolMatch: { kind: 'peer_msg', needle: 'msg_9' } })
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.chat('ses_2').pendingScrollSeq).toBe(1)
    expect(workspace.chat('ses_2').consumePendingScrollSeq()).toBe(1)

    // Already current foreground session jumps in place without re-attaching.
    api.attach.mockClear()
    await workspace.openSession('ses_2', { seq: 0 })
    expect(api.attach).not.toHaveBeenCalled()
    expect(workspace.chat('ses_2').pendingScrollSeq).toBe(0)
    expect(workspace.chat('ses_2').consumePendingScrollSeq()).toBe(0)
  })

  it('clears pendingScrollSeq when jumpToMessage fails or openSession is superseded', async () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    api.attach.mockImplementation((id: string) => {
      if (id === 'ses_2' || id === 'ses_3') {
        return Promise.resolve(
          snapshot([userMessage('u4', 'four'), userMessage('u5', 'five')], {
            info: session(id),
            more_before: true,
            start_seq: 4,
            total_messages: 6,
          }),
        )
      }
      return Promise.resolve(snapshot([userMessage('u1', 'hi')], { info: session(id) }))
    })
    await workspace.openSession('ses_1')
    api.detach.mockClear()

    // 1a. Non-timeout jump error rolls back uncommitted foreground and clears pendingScrollSeq.
    api.messagesRange.mockRejectedValueOnce(new Error('range failed'))
    await expect(workspace.openSession('ses_2', { seq: 1 })).rejects.toThrow('range failed')
    expect(workspace.currentId).toBe('ses_1')
    expect(workspace.chat('ses_2').attachment).toBe('detached')
    expect(workspace.chat('ses_2').pendingScrollSeq).toBeUndefined()
    expect(api.detach).toHaveBeenCalledWith('ses_2')

    // 1b. Pagination timeout opens target with existing snapshot, clears pendingScrollSeq, and notifies.
    api.messagesRange.mockRejectedValueOnce(new RefError('Session request timed out', 'session_rpc_timeout'))
    await workspace.openSession('ses_2', { seq: 1 })
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.chat('ses_2').pendingScrollSeq).toBeUndefined()
    expect(useNoticesStore().notices.map((n) => n.text)).toContain(translate('connection.sessionRpcTimeout'))

    // 2. openSession is superseded while jumpToMessage is in flight -> pendingScrollSeq cleared & detached.
    let resolveRange!: (value: unknown) => void
    api.messagesRange.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveRange = resolve
        }),
    )
    const openingTwo = workspace.openSession('ses_3', { seq: 1 })
    await vi.waitFor(() => expect(api.messagesRange).toHaveBeenCalledTimes(3))
    const openingOne = workspace.openSession('ses_1')
    resolveRange({
      messages: [userMessage('u0', 'zero'), userMessage('u1b', 'one')],
      more_before: false,
      start_seq: 0,
      end_seq: 2,
    })
    await Promise.all([openingTwo, openingOne])
    expect(workspace.currentId).toBe('ses_1')
    expect(workspace.chat('ses_3').attachment).toBe('detached')
    expect(workspace.chat('ses_3').pendingScrollSeq).toBeUndefined()
  })

  it('batches remote resolution via microtask, chunks at 100, and caches null misses safely', async () => {
    const workspace = setup([session('ses_live', { name: 'live-worker' })])
    api.listHistory.mockResolvedValueOnce([session('ses_hist', { name: 'hist-worker', live: false })])
    await workspace.refreshHistory()

    api.resolveSessions.mockResolvedValueOnce({
      ses_old_1: 'ses_old_1',
      'old-worker': 'ses_old_2',
      ses_missing: null,
      __proto__: null,
      constructor: null,
    })

    workspace.ensureSessionResolved('ses_live')
    workspace.ensureSessionResolved('hist-worker')
    workspace.ensureSessionResolved('ses_old_1')
    workspace.ensureSessionResolved('  ses_old_1  ')
    workspace.ensureSessionResolved('old-worker')
    workspace.ensureSessionResolved('ses_missing')
    workspace.ensureSessionResolved('__proto__')
    workspace.ensureSessionResolved('constructor')
    expect(api.resolveSessions).not.toHaveBeenCalled()

    await Promise.resolve()
    await nextTick()
    expect(api.resolveSessions).toHaveBeenCalledTimes(1)
    expect(api.resolveSessions).toHaveBeenCalledWith([
      'ses_old_1',
      'old-worker',
      'ses_missing',
      '__proto__',
      'constructor',
    ])
    expect(workspace.hasSession('ses_old_1')).toBe(true)
    expect(workspace.resolveSessionId('old-worker')).toBe('ses_old_2')
    expect(workspace.hasSession('ses_missing')).toBe(false)
    expect(workspace.resolveSessionId('ses_missing')).toBeUndefined()
    expect(workspace.resolveSessionId('__proto__')).toBeUndefined()
    expect(workspace.hasSession('constructor')).toBe(false)

    // Cached null misses do not trigger duplicate RPCs.
    workspace.ensureSessionResolved('ses_missing')
    await Promise.resolve()
    expect(api.resolveSessions).toHaveBeenCalledTimes(1)

    // More than 100 queries are split into batches of at most 100.
    api.resolveSessions.mockClear()
    api.resolveSessions.mockResolvedValue({})
    for (let i = 0; i < 105; i++) {
      workspace.ensureSessionResolved(`ses_bulk_${i}`)
    }
    await Promise.resolve()
    await nextTick()
    expect(api.resolveSessions).toHaveBeenCalledTimes(2)
    expect(api.resolveSessions.mock.calls[0]?.[0]).toHaveLength(100)
    expect(api.resolveSessions.mock.calls[1]?.[0]).toHaveLength(5)
  })

  it('invalidates resolvedSessions on history_changed, deleteHistory, and live identity changes', async () => {
    const workspace = setup([session('ses_1', { name: 'one', status: { state: 'idle' } })])
    await workspace.refreshHistory()

    api.resolveSessions.mockResolvedValueOnce({ ses_old: 'ses_old' })
    workspace.ensureSessionResolved('ses_old')
    await Promise.resolve()
    await nextTick()
    expect(workspace.hasSession('ses_old')).toBe(true)

    // Status-only sessions frame must NOT invalidate resolved cache.
    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('ses_1', { name: 'one', status: { state: 'running' } })],
    })
    expect(workspace.hasSession('ses_old')).toBe(true)

    // Live name/id set change invalidates resolved cache.
    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('ses_1', { name: 'renamed', status: { state: 'running' } })],
    })
    expect(workspace.hasSession('ses_old')).toBe(false)
    expect(workspace.resolvedSessions).toEqual({})

    // Re-resolve and verify history_changed invalidation.
    api.resolveSessions.mockResolvedValueOnce({ ses_old: 'ses_old' })
    workspace.ensureSessionResolved('ses_old')
    await Promise.resolve()
    await nextTick()
    expect(workspace.hasSession('ses_old')).toBe(true)

    workspace.onFrame({ kind: 'history_changed' })
    expect(workspace.hasSession('ses_old')).toBe(false)
    expect(workspace.resolvedSessions).toEqual({})

    // Re-resolve and verify deleteHistory invalidation.
    api.resolveSessions.mockResolvedValueOnce({ ses_old: 'ses_old' })
    workspace.ensureSessionResolved('ses_old')
    await Promise.resolve()
    await nextTick()
    expect(workspace.hasSession('ses_old')).toBe(true)

    await workspace.deleteHistory('ses_old')
    expect(workspace.hasSession('ses_old')).toBe(false)
    expect(workspace.resolvedSessions).toEqual({})
  })

  it('silently degrades on unknown op errors without toasting and resets support on reconnect', async () => {
    const workspace = setup([])
    await workspace.refreshHistory()

    api.resolveSessions.mockRejectedValueOnce(
      new Error('Invalid request: unknown variant `resolve_sessions`'),
    )
    workspace.ensureSessionResolved('ses_old_1')
    await Promise.resolve()
    await nextTick()
    expect(useNoticesStore().notices).toEqual([])
    expect(workspace.hasSession('ses_old_1')).toBe(false)

    // Marked unsupported until reconnect.
    workspace.ensureSessionResolved('ses_old_2')
    await Promise.resolve()
    expect(api.resolveSessions).toHaveBeenCalledTimes(1)

    await workspace.onConnected(true, { url: 'ws://x/ws', cwd: '/work', sessionId: undefined, split: false })
    api.resolveSessions.mockResolvedValueOnce({ ses_old_2: 'ses_old_2' })
    workspace.ensureSessionResolved('ses_old_2')
    await Promise.resolve()
    await nextTick()
    expect(api.resolveSessions).toHaveBeenCalledTimes(2)
    expect(workspace.hasSession('ses_old_2')).toBe(true)
  })
})

describe('observer mode (readonly)', () => {
  it('keeps observer attach warnings after snapshot and resync', async (): Promise<void> => {
    connection.readonly = true
    const live = session('ses_1', { title: 'Observer' })
    const workspace = setup([live])
    const chat = workspace.chat(live.id)
    const notices = useNoticesStore()
    const start = { url: 'ws://ref-web/ws', cwd: '', sessionId: undefined, split: false }
    const warn = async (text: string) => {
      workspace.onFrame({ kind: 'event', session_id: live.id, event: { type: 'error', text } })
      await painted()
      expect(notices.notices.length).toBe(1)
      const notice = notices.notices[0]!
      expect(notice.level === 'error' && notice.text === errorToast(live.title, text)).toBe(true)
      expect(notice.repeats).toBe(0)
    }
    const hasTail = (text: string) => {
      const last = chat.blocks.at(-1)
      return last?.kind === 'error' && last.text === text
    }
    try {
      for (const reconnect of [false, true]) {
        if (reconnect) {
          connectionState.value = 'connecting'
          connectionState.value = 'open'
        }
        const generation = chat.generation
        let reply!: (value: SessionSnapshot) => void
        api.attach.mockReturnValueOnce(new Promise<SessionSnapshot>((resolve) => (reply = resolve)))
        const connecting = workspace.onConnected(reconnect, start)
        await flushPromises()
        expect(workspace.mode).toBe('split')
        expect(api.attach.mock.calls.length).toBe(reconnect ? 2 : 1)
        expect(api.attach.mock.calls.at(-1)?.[1] === false).toBe(true)
        // A pre-snapshot event can produce a notice even if no tail survives adoption.
        const early = 'Early warning'
        await warn(early)
        expect(hasTail(early)).toBe(reconnect)
        const removed = userMessage(reconnect ? 'second' : 'first', 'suffix')
        reply(snapshot([removed], { info: live }))
        await flushPromises() // next socket message task, not two synchronous listener calls
        expect(chat.generation).toBeGreaterThan(generation)
        expect(chat.seqOf(removed.id)).toBe(0)
        expect(chat.blocks.some((block) => block.kind === 'error')).toBe(false)
        expect(notices.notices.length).toBe(1)
        notices.clear()

        const warning = 'Save conflict. History barrier.'
        await warn(warning)
        await connecting
        expect(chat.attachment).toBe('watching')
        expect(hasTail(warning)).toBe(true)
        notices.clear()
        workspace.onFrame({
          kind: 'event',
          session_id: live.id,
          event: { type: 'reset', messages: [], more_before: false, start_seq: 0, total_messages: 0 },
        })
        await painted()
        expect(chat.totalMessages).toBe(0)
        expect(chat.blocks.some((block) => block.messageId === removed.id)).toBe(false)
      }
    } finally {
      notices.clear()
      workspace.resetForBackendSwitch()
    }
  })

  it('enters split mode on connect, watches all live sessions including owner-attached ones, and skips config/history/groups', async () => {
    connection.readonly = true
    const s1 = session('ses_1', { attached: 2, status: { state: 'busy' } })
    const s2 = session('ses_2', { attached: 0, parent: 'ses_1' })
    const workspace = setup([s1, s2])
    api.watchAll.mockResolvedValueOnce([s1, s2])

    await workspace.onConnected(false, { url: 'ws://ref-web/ws', cwd: '', sessionId: 'ses_1', split: false })
    expect(workspace.mode).toBe('split')
    expect(workspace.tileIds).toEqual(['ses_1', 'ses_2'])
    expect(api.watchAll).toHaveBeenCalledWith(true)
    expect(api.attach).toHaveBeenCalledWith('ses_1', false, expect.any(Number))
    expect(api.attach).toHaveBeenCalledWith('ses_2', false, expect.any(Number))
    expect(api.createSession).not.toHaveBeenCalled()
    expect(connection.loadConfig).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
    expect(api.listGroups).not.toHaveBeenCalled()
  })

  it('unzooms when the zoomed session disappears, ignores sidebarRunningOrder, and stays read-only on mutations', async () => {
    connection.readonly = true
    const s1 = session('ses_1', { attached: 1 })
    const s2 = session('ses_2', { attached: 1 })
    const workspace = setup([s1, s2])
    const settings = useSettingsStore()
    settings.update((draft) => {
      draft.sidebarRunningOrder = ['ses_1', 'ses_missing']
    })
    api.watchAll.mockResolvedValueOnce([s1, s2])
    await workspace.onConnected(false, {
      url: 'ws://ref-web/ws',
      cwd: '',
      sessionId: undefined,
      split: false,
    })
    workspace.zoomTile('ses_1')
    expect(workspace.zoomedId).toBe('ses_1')

    // Removing ses_1 from live unzooms automatically and does not prune sidebarRunningOrder.
    workspace.onFrame({ kind: 'sessions', sessions: [s2] })
    expect(workspace.zoomedId).toBeUndefined()
    expect(settings.settings.sidebarRunningOrder).toEqual(['ses_1', 'ses_missing'])

    // Mutations and history/group frames are no-ops.
    await workspace.leaveSplit()
    await workspace.toggleSplit()
    expect(workspace.mode).toBe('split')
    await workspace.newSession()
    await workspace.closeSession('ses_2')
    await workspace.renameSession('ses_2', 'New')
    await workspace.setSessionPinned('ses_2', true)
    await workspace.deleteHistory('ses_2')
    await workspace.setModel('ses_2', { provider: 'p', model: 'm' })
    await workspace.setAgent('ses_2', 'plan')
    await workspace.compact('ses_2')
    await workspace.stashAll('grp')
    const group = { id: 'g1', name: 'G', locked: false, created_at: 1, updated_at: 1, members: [] }
    workspace.onFrame({ kind: 'groups_changed', groups: [group] })
    workspace.onFrame({ kind: 'history_changed' })
    expect(workspace.groups).toEqual([])
    expect(api.createSession).not.toHaveBeenCalled()
    expect(api.close).not.toHaveBeenCalled()
    expect(api.setTitle).not.toHaveBeenCalled()
    expect(api.setPinned).not.toHaveBeenCalled()
    expect(api.deleteSession).not.toHaveBeenCalled()
    expect(api.setAgent).not.toHaveBeenCalled()
    expect(api.listHistoryPage).not.toHaveBeenCalled()
  })

  it('handles cross-session openSession inside split mode without leaving split or calling resolveSessions', async () => {
    connection.readonly = true
    const root = session('ses_1', { attached: 1, parent: null })
    const child = session('ses_2', { attached: 1, parent: 'ses_1' })
    const workspace = setup([root, child])
    api.watchAll.mockResolvedValueOnce([root, child])
    await workspace.onConnected(false, {
      url: 'ws://ref-web/ws',
      cwd: '',
      sessionId: undefined,
      split: false,
    })
    workspace.setSplitFilter('user')
    expect(workspace.tileIds).toEqual(['ses_1'])

    workspace.ensureSessionResolved('ses_unknown')
    await Promise.resolve()
    expect(api.resolveSessions).not.toHaveBeenCalled()
    expect(workspace.hasSession('ses_2')).toBe(true)
    expect(workspace.hasSession('ses_unknown')).toBe(false)

    await workspace.openSession('ses_2')
    expect(workspace.mode).toBe('split')
    expect(workspace.splitFilter).toBe('all')
    expect(workspace.tileFocusId).toBe('ses_2')
    expect(workspace.zoomedId).toBeUndefined()

    // When zoomed, openSession switches the zoomed tile directly.
    workspace.zoomTile('ses_2')
    await workspace.openSession('ses_1')
    expect(workspace.zoomedId).toBe('ses_1')
    expect(workspace.tileFocusId).toBe('ses_1')
  })

  it('preserves split mode across ordinary backend switches and resets mode only when leaving readonly', () => {
    const workspace = setup([session('ses_1')])
    workspace.mode = 'split'
    workspace.resetForBackendSwitch()
    expect(workspace.mode).toBe('split')

    workspace.resetForBackendSwitch({ resetMode: true })
    expect(workspace.mode).toBe('single')
  })

  it('setGoal calls api.setGoal, updates session info, and is a no-op in readonly mode', async () => {
    const workspace = setup([session('ses_1', { goal: null })])
    const nextGoal = { text: 'Ship goal support', files: ['/repo/README.md'] }
    const updated = session('ses_1', { goal: nextGoal })
    api.setGoal.mockResolvedValueOnce(updated)

    const result = await workspace.setGoal('ses_1', nextGoal)
    expect(api.setGoal).toHaveBeenCalledWith('ses_1', nextGoal)
    expect(result).toEqual(updated)
    expect(workspace.infoOf('ses_1')?.goal).toEqual(nextGoal)

    connection.readonly = true
    const readonlyResult = await workspace.setGoal('ses_1', null)
    expect(readonlyResult).toBeUndefined()
    expect(api.setGoal).toHaveBeenCalledTimes(1)
  })
})

describe('E1/E2b subscription ownership and synchronous switches', () => {
  function deferredPromise<T>() {
    let resolve!: (value: T) => void
    let reject!: (error: unknown) => void
    const promise = new Promise<T>((res, rej) => {
      resolve = res
      reject = rej
    })
    return { promise, resolve, reject }
  }

  it('switches and detaches sessions synchronously without calling startViewTransition', async () => {
    const doc = document as Document & { startViewTransition?: (cb: () => void) => unknown }
    const hadProp = 'startViewTransition' in doc
    const original = doc.startViewTransition
    const startViewTransition = vi.fn()
    doc.startViewTransition = startViewTransition
    try {
      const workspace = setup([session('ses_1'), session('ses_2')])
      await workspace.openSession('ses_1')
      await workspace.openSession('ses_2')
      await workspace.openSession('ses_1')
      await workspace.detachCurrent()
      expect(startViewTransition).not.toHaveBeenCalled()
    } finally {
      if (hadProp) doc.startViewTransition = original
      else delete doc.startViewTransition
    }
  })

  it('protects opening history from split across interleaved frames and delayed jumps', async () => {
    const s1 = session('ses_1', { attached: 0 })
    const s2 = session('ses_2', { attached: 0 })
    const s3 = session('ses_3', { attached: 2 }) // attached in another client, never owned by split
    const s4 = session('ses_4', { attached: 0 })
    const workspace = setup([s1, s2, s3, s4])
    await workspace.openSession('ses_1')
    await workspace.enterSplit()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('ses_1', { attached: 1 }), s2, s3, s4],
    })
    await nextTick()
    workspace.zoomTile('ses_2')
    api.attach.mockClear()
    api.detach.mockClear()

    const resumed = session('ses_hist', { live: true, attached: 1 })
    const rangeGate = deferredPromise<unknown>()
    api.attach.mockResolvedValueOnce(
      snapshot([userMessage('m4', 'four'), userMessage('m5', 'five')], {
        info: resumed,
        more_before: true,
        start_seq: 4,
        total_messages: 6,
      }),
    )
    api.messagesRange.mockReturnValueOnce(rangeGate.promise)

    const opening = workspace.openSession('ses_hist', { seq: 1 })
    await vi.waitFor(() => expect(api.messagesRange).toHaveBeenCalledTimes(1))
    // Interleave sessions & info updates while jump is still pending in split mode.
    workspace.onFrame({
      kind: 'sessions',
      sessions: [session('ses_1', { attached: 1 }), s2, s3, s4, resumed],
    })
    workspace.onFrame({ kind: 'event', session_id: 'ses_hist', event: { type: 'info', info: resumed } })
    await nextTick()
    expect(api.detach).not.toHaveBeenCalledWith('ses_hist')

    rangeGate.resolve({
      messages: [userMessage('m0', 'zero'), userMessage('m1', 'one')],
      more_before: false,
      start_seq: 0,
      end_seq: 2,
    })
    await opening
    await nextTick()
    expect(workspace.mode).toBe('single')
    expect(workspace.currentId).toBe('ses_hist')
    expect(workspace.chat('ses_hist').attachment).toBe('foreground')
    expect(workspace.chat('ses_hist').pendingScrollSeq).toBe(1)
    expect(api.detach).not.toHaveBeenCalledWith('ses_hist')
    expect(api.detach).not.toHaveBeenCalledWith('ses_3')
    expect(api.detach.mock.calls.map(([id]) => id as string).sort()).toEqual(['ses_1', 'ses_2', 'ses_4'])
  })

  it('re-attaches a promoted tile as watching when jump fails and handles in-flight close', async () => {
    const s1 = session('ses_1', { attached: 0 })
    const s2 = session('ses_2', { attached: 0 })
    const workspace = setup([s1, s2])
    await workspace.openSession('ses_1')
    api.attach.mockImplementation((id: string) => {
      if (id === 'ses_2') {
        return Promise.resolve(
          snapshot([userMessage('m4', 'four')], {
            info: s2,
            more_before: true,
            start_seq: 4,
            total_messages: 5,
          }),
        )
      }
      return Promise.resolve(snapshot([userMessage('u1', 'hi')], { info: session(id) }))
    })
    await workspace.enterSplit()
    api.attach.mockClear()
    api.detach.mockClear()

    // Promoting tile ses_2 then failing jump detaches foreground and re-attaches ses_2 as watching.
    api.messagesRange.mockRejectedValueOnce(new Error('jump broke'))
    await expect(workspace.openSession('ses_2', { seq: 1 })).rejects.toThrow('jump broke')
    expect(workspace.mode).toBe('split')
    expect(workspace.currentId).toBe('ses_1')
    expect(api.detach).toHaveBeenCalledWith('ses_2')
    expect(api.attach).toHaveBeenCalledWith('ses_2', false, 50)
    expect(workspace.chat('ses_2').attachment).toBe('watching')
    expect(workspace.chat('ses_2').pendingScrollSeq).toBeUndefined()

    // Closing H while openSession(H) is in flight cancels without sending a stray detach.
    api.detach.mockClear()
    const attachGate = deferredPromise<SessionSnapshot>()
    api.attach.mockReturnValueOnce(attachGate.promise)
    const openingH = workspace.openSession('ses_hist')
    await vi.waitFor(() => expect(api.attach).toHaveBeenLastCalledWith('ses_hist', true, 50))
    workspace.onFrame({ kind: 'event', session_id: 'ses_hist', event: { type: 'closed' } })
    await flushPromises()
    attachGate.resolve(snapshot([userMessage('u1', 'hi')], { info: session('ses_hist') }))
    await openingH
    expect(workspace.currentId).toBe('ses_1')
    expect(api.detach).not.toHaveBeenCalledWith('ses_hist')
  })

  it('handles A->B->C, duplicate H->H, in-flight watch promotion, and reopen during detach', async () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3'), session('ses_h')])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    api.detach.mockClear()

    // Rapid A -> B -> C: B is skipped before attaching; only C remains foreground.
    const gateA = deferredPromise<SessionSnapshot>()
    api.attach.mockReturnValueOnce(gateA.promise)
    const openA = workspace.openSession('ses_2')
    await flushPromises()
    expect(api.attach).toHaveBeenCalledWith('ses_2', true, 50)
    const openB = workspace.openSession('ses_3')
    const openC = workspace.openSession('ses_h')
    gateA.resolve(snapshot([userMessage('u1', 'hi')], { info: session('ses_2') }))
    await Promise.all([openA, openB, openC])
    expect(workspace.currentId).toBe('ses_h')
    expect(api.attach.mock.calls.map(([id]) => id)).toEqual(['ses_2', 'ses_h'])
    expect(api.detach).toHaveBeenCalledWith('ses_2')
    expect(api.detach).toHaveBeenCalledWith('ses_1')
    expect(workspace.chat('ses_h').attachment).toBe('foreground')

    // Duplicate clicks on same uncommitted target H -> H clean up round 1 before round 2 attaches.
    api.attach.mockClear()
    api.detach.mockClear()
    const dupGate = deferredPromise<SessionSnapshot>()
    api.attach.mockReturnValueOnce(dupGate.promise)
    const first = workspace.openSession('ses_2')
    await flushPromises()
    expect(api.attach).toHaveBeenCalledWith('ses_2', true, 50)
    const second = workspace.openSession('ses_2')
    dupGate.resolve(snapshot([userMessage('u1', 'hi')], { info: session('ses_2') }))
    await Promise.all([first, second])
    expect(workspace.currentId).toBe('ses_2')
    expect(api.attach.mock.calls.filter(([id]) => id === 'ses_2')).toHaveLength(2)
    expect(api.detach).toHaveBeenCalledWith('ses_2')
    expect(workspace.chat('ses_2').attachment).toBe('foreground')

    // Reopening during an in-flight detachCurrent waits for detach and never clears the new currentId.
    api.attach.mockClear()
    api.detach.mockClear()
    const detachGate = deferredPromise<void>()
    api.detach.mockReturnValueOnce(detachGate.promise)
    const detaching = workspace.detachCurrent()
    const reopening = workspace.openSession('ses_2')
    await flushPromises()
    expect(api.attach).not.toHaveBeenCalled()
    detachGate.resolve()
    await Promise.all([detaching, reopening])
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.chat('ses_2').attachment).toBe('foreground')
  })

  it('hands off in-flight tile watch to open, detaches late tile on leave, and cancels enterSplit', async () => {
    const s1 = session('ses_1', { attached: 0 })
    const s2 = session('ses_2', { attached: 0 })
    const s3 = session('ses_3', { attached: 0 })
    const workspace = setup([s1, s2, s3])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    api.detach.mockClear()

    // 1. enterSplit cancelled while watchAll(true) is in flight sends watchAll(false) and stays single.
    const watchGate = deferredPromise<SessionInfo[]>()
    api.watchAll.mockReturnValueOnce(watchGate.promise)
    const entering = workspace.enterSplit()
    await flushPromises()
    const leaving = workspace.leaveSplit()
    watchGate.resolve([s1, s2, s3])
    await Promise.all([entering, leaving])
    expect(workspace.mode).toBe('single')
    expect(api.watchAll).toHaveBeenLastCalledWith(false)

    // 2. Tile s2 being watched gets promoted; late tile s3 finishes after leaveSplit and detaches itself.
    const watchS2 = deferredPromise<SessionSnapshot>()
    const watchS3 = deferredPromise<SessionSnapshot>()
    api.attach.mockImplementation((id: string, foreground: boolean) => {
      if (!foreground && id === 'ses_2') return watchS2.promise
      if (!foreground && id === 'ses_3') return watchS3.promise
      return Promise.resolve(snapshot([userMessage('u1', 'hi')], { info: session(id) }))
    })
    api.watchAll.mockResolvedValue([session('ses_1', { attached: 1 }), s2, s3])
    const enteringSplit = workspace.enterSplit()
    await vi.waitFor(() => expect(api.attach).toHaveBeenCalledWith('ses_3', false, 50))
    const promoteS2 = workspace.openSession('ses_2')
    watchS2.resolve(snapshot([userMessage('u1', 'hi')], { info: s2 }))
    await promoteS2
    expect(workspace.mode).toBe('single')
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.chat('ses_2').attachment).toBe('foreground')
    expect(api.detach).not.toHaveBeenCalledWith('ses_2')

    // Late tile s3 resolves after split ended -> immediately detaches itself.
    watchS3.resolve(snapshot([userMessage('u1', 'hi')], { info: s3 }))
    await enteringSplit
    await flushPromises()
    expect(api.detach).toHaveBeenCalledWith('ses_3')
    expect(workspace.chat('ses_3').attachment).toBe('detached')
  })

  it('observer openSession shares in-flight ensureTile without waiting for unrelated tiles', async () => {
    connection.readonly = true
    const s1 = session('ses_1', { attached: 1 })
    const s2 = session('ses_2', { attached: 1 })
    const workspace = setup([s1, s2])
    const gateS1 = deferredPromise<SessionSnapshot>()
    const gateS2 = deferredPromise<SessionSnapshot>()
    api.watchAll.mockResolvedValueOnce([s1, s2])
    api.attach.mockImplementation((id: string) => (id === 'ses_1' ? gateS1.promise : gateS2.promise))

    const connecting = workspace.onConnected(false, {
      url: 'ws://ref-web/ws',
      cwd: '',
      sessionId: undefined,
      split: false,
    })
    await vi.waitFor(() => expect(api.attach).toHaveBeenCalledTimes(2))

    // Opening ses_1 joins the in-flight tile job and focuses once ses_1 resolves, while ses_2 is pending.
    const opening = workspace.openSession('ses_1')
    gateS1.resolve(snapshot([userMessage('u1', 'hi')], { info: s1 }))
    await opening
    expect(workspace.tileFocusId).toBe('ses_1')
    expect(api.attach).toHaveBeenCalledTimes(2)
    expect(api.attach).not.toHaveBeenCalledWith('ses_1', true, expect.anything())

    gateS2.resolve(snapshot([userMessage('u1', 'hi')], { info: s2 }))
    await connecting
  })

  it('prevents stale finally and deferred restore from affecting a new backend with the same id', async () => {
    const workspace = setup([session('ses_1')])
    await workspace.openSession('ses_1')
    api.listSessions.mockResolvedValue([])
    connection.hello = {
      cwd: '/server',
      restore_offer: { sessions: [{ info: session('ses_1', { live: false }), interrupted: false }] },
    }
    await workspace.onConnected(true, { url: 'ws://x/ws', cwd: '/work', sessionId: undefined, split: false })
    api.attach.mockClear()
    api.detach.mockClear()

    const staleAttach = deferredPromise<SessionSnapshot>()
    api.attach.mockReturnValueOnce(staleAttach.promise)
    const staleOpen = workspace.openSession('ses_1')
    await vi.waitFor(() => expect(api.attach).toHaveBeenCalledTimes(1))
    // Switch backend and open a fresh session that reuses id ses_1.
    workspace.resetForBackendSwitch()
    api.attach.mockResolvedValueOnce(snapshot([userMessage('u_new', 'fresh')], { info: session('ses_1') }))
    await workspace.openSession('ses_1')
    const freshChat = workspace.chat('ses_1')
    expect(freshChat.attachment).toBe('foreground')

    staleAttach.reject(new Error('old backend gone'))
    await expect(staleOpen).rejects.toThrow('old backend gone')
    expect(workspace.currentId).toBe('ses_1')
    expect(workspace.chat('ses_1')).toBe(freshChat)
    expect(freshChat.attachment).toBe('foreground')
    expect(api.detach).not.toHaveBeenCalled()
  })

  it('detaches current session via openChain when detachCurrent runs during open or jump', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    api.attach.mockImplementation((id: string) => {
      if (id === 'ses_1') {
        return Promise.resolve(
          snapshot([userMessage('m4', 'four'), userMessage('m5', 'five')], {
            info: session('ses_1'),
            more_before: true,
            start_seq: 4,
            total_messages: 6,
          }),
        )
      }
      return Promise.resolve(snapshot([userMessage('u1', 'hi')], { info: session(id) }))
    })
    await workspace.openSession('ses_1')
    api.detach.mockClear()

    // 1. detachCurrent during committed open while detaching the previous foreground must not leak ses_2.
    const detachS1 = deferredPromise<void>()
    api.detach.mockImplementationOnce(() => detachS1.promise)
    const openingS2 = workspace.openSession('ses_2')
    await vi.waitFor(() => expect(workspace.currentId).toBe('ses_2'))
    expect(api.detach).toHaveBeenCalledWith('ses_1')
    const detachingS2 = workspace.detachCurrent()
    detachS1.resolve()
    await Promise.all([openingS2, detachingS2])
    expect(workspace.currentId).toBeUndefined()
    expect(api.detach).toHaveBeenCalledWith('ses_2')
    expect(workspace.chat('ses_2').attachment).toBe('detached')

    // 2. detachCurrent during an already-current jump (acquired=false) must also detach ses_1.
    await workspace.openSession('ses_1')
    api.detach.mockClear()
    const rangeGate = deferredPromise<{
      messages: ReturnType<typeof userMessage>[]
      more_before: boolean
      start_seq: number
      end_seq: number
    }>()
    api.messagesRange.mockReturnValueOnce(rangeGate.promise)
    const jumping = workspace.openSession('ses_1', { seq: 1 })
    await vi.waitFor(() => expect(api.messagesRange).toHaveBeenCalledTimes(1))
    const detachingS1 = workspace.detachCurrent()
    rangeGate.resolve({
      messages: [userMessage('m0', 'zero'), userMessage('m1', 'one')],
      more_before: false,
      start_seq: 0,
      end_seq: 2,
    })
    await Promise.all([jumping, detachingS1])
    expect(workspace.currentId).toBeUndefined()
    expect(api.detach).toHaveBeenCalledWith('ses_1')
    expect(workspace.chat('ses_1').attachment).toBe('detached')
  })

  it('preserves queued open intent when an earlier opening or current session is discarded', async () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    await workspace.openSession('ses_1')
    api.attach.mockClear()
    api.detach.mockClear()

    // 1. Discarding B while C is already queued must not cancel C.
    const gateB = deferredPromise<SessionSnapshot>()
    api.attach.mockReturnValueOnce(gateB.promise)
    const openB = workspace.openSession('ses_2')
    await vi.waitFor(() => expect(api.attach).toHaveBeenCalledWith('ses_2', true, 50))
    const openC = workspace.openSession('ses_3')
    workspace.onFrame({ kind: 'event', session_id: 'ses_2', event: { type: 'closed' } })
    await flushPromises()
    gateB.resolve(snapshot([userMessage('u1', 'b')], { info: session('ses_2') }))
    await Promise.all([openB, openC])
    expect(workspace.currentId).toBe('ses_3')
    expect(workspace.chat('ses_3').attachment).toBe('foreground')

    // 2. Discarding the current session while another valid open is in flight must not override it.
    setActivePinia(createPinia())
    const workspace2 = setup([session('ses_1'), session('ses_2'), session('ses_3')])
    await workspace2.openSession('ses_1')
    api.attach.mockClear()
    const gateC = deferredPromise<SessionSnapshot>()
    api.attach.mockImplementation((id: string) => {
      if (id === 'ses_3') return gateC.promise
      return Promise.resolve(snapshot([userMessage('u1', id)], { info: session(id) }))
    })
    const openingC = workspace2.openSession('ses_3')
    await vi.waitFor(() => expect(api.attach).toHaveBeenCalledWith('ses_3', true, 50))
    workspace2.onFrame({ kind: 'event', session_id: 'ses_1', event: { type: 'closed' } })
    await flushPromises()
    gateC.resolve(snapshot([userMessage('u1', 'c')], { info: session('ses_3') }))
    await openingC
    await flushPromises()
    expect(workspace2.currentId).toBe('ses_3')
    expect(api.attach).not.toHaveBeenCalledWith('ses_2', true, 50)
    expect(workspace2.chat('ses_3').attachment).toBe('foreground')
  })
})

describe('E3 bounded navigation RPCs and reconnect reconciliation', () => {
  it('lets a newer click win after a messages timeout without probing extra old pages', async () => {
    const workspace = setup([session('ses_1'), session('ses_2')])
    api.attach.mockImplementation((id: string) => {
      if (id === 'ses_1') {
        return Promise.resolve(
          snapshot([userMessage('m10', 'ten')], {
            info: session('ses_1'),
            more_before: true,
            start_seq: 10,
            total_messages: 11,
          }),
        )
      }
      return Promise.resolve(snapshot([userMessage('u1', 'hi')], { info: session(id) }))
    })
    let rejectRange!: (error: unknown) => void
    api.messagesRange.mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectRange = reject
        }),
    )
    const openA = workspace.openSession('ses_1', { messageId: 'm0' })
    await vi.waitFor(() => expect(api.messagesRange).toHaveBeenCalledTimes(1))
    const openB = workspace.openSession('ses_2')
    rejectRange(new RefError('Session request timed out', 'session_rpc_timeout'))
    await Promise.all([openA, openB])
    expect(api.messagesRange).toHaveBeenCalledTimes(1)
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.chat('ses_1').attachment).toBe('detached')
    expect(workspace.chat('ses_2').attachment).toBe('foreground')
    expect(useNoticesStore().notices).toEqual([])
  })

  it('reconciles committed view on reconnect and releases stale uncommitted foreground locally', async () => {
    const workspace = setup([session('ses_1'), session('ses_2'), session('ses_3', { attached: 0 })])
    await workspace.openSession('ses_1')
    // Simulate a stale foreground chat left behind before disconnect while currentId is ses_1.
    await workspace.chat('ses_2').attach(true)
    expect(workspace.chat('ses_2').attachment).toBe('foreground')
    // Simulate currentId accidentally detached before reconnect.
    workspace.chat('ses_1').releaseAfterDisconnect()
    expect(workspace.chat('ses_1').attachment).toBe('detached')
    api.attach.mockClear()
    api.detach.mockClear()

    api.listSessions.mockResolvedValue([session('ses_1'), session('ses_2')])
    await workspace.onConnected(true, { url: 'ws://x/ws', cwd: '/work', sessionId: undefined, split: false })
    expect(api.detach).not.toHaveBeenCalled()
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, 50)
    expect(workspace.chat('ses_1').attachment).toBe('foreground')
    expect(workspace.chat('ses_2').attachment).toBe('detached')
  })

  it('unblocks openChain on real RefConnection half-open attach timeout and recovers on reconnect', async () => {
    vi.useFakeTimers()
    class HalfOpenSocket {
      sent: Record<string, unknown>[] = []
      closedByClient = false
      readonly handlers: TransportHandlers
      constructor(handlers: TransportHandlers) {
        this.handlers = handlers
      }
      send(text: string): void {
        this.sent.push(JSON.parse(text) as Record<string, unknown>)
      }
      close(): void {
        this.closedByClient = true
        this.handlers.closed('closed')
      }
      respond(id: unknown, result: unknown = {}): void {
        this.handlers.message(JSON.stringify({ kind: 'response', id, ok: true, result, error: null }))
      }
    }
    const sockets: HalfOpenSocket[] = []
    const realConnection = new RefConnection({
      connect: (handlers) => {
        const socket = new HalfOpenSocket(handlers)
        sockets.push(socket)
        return socket
      },
      client: 'ref-web-test',
      cwd: '/work',
      retryDelaysMs: [100],
    })
    const realApi = new RefApi(realConnection)
    const origGetApi = connection.getApi
    realConnection.onState((state) => {
      connectionState.value = state
    })
    connection.getApi = () => realApi as unknown as typeof api
    try {
      realConnection.open()
      const first = sockets[0]!
      first.handlers.opened()
      first.respond(first.sent[0]!['id'], {
        server_version: '1',
        protocol: PROTOCOL_VERSION,
        cwd: '/work',
      })
      await flushPromises()
      expect(realConnection.state).toBe('open')

      const workspace = useWorkspaceStore()
      const notices = useNoticesStore()
      const openOne = workspace.openSession('ses_1')
      void openOne.catch(() => undefined)
      await flushPromises()
      expect(first.sent.some((m) => m['op'] === 'attach')).toBe(true)
      const openTwo = workspace.openSession('ses_2')
      void openTwo.catch(() => undefined)

      // Half-open socket swallows attach; at 15s it times out, fails queued opens boundedly, and reconnects.
      await vi.advanceTimersByTimeAsync(15_000)
      await expect(openOne).rejects.toMatchObject({ code: 'session_rpc_timeout' })
      await expect(openTwo).rejects.toThrow('not connected')
      notices.pushError(await openOne.catch((error: unknown) => error))
      expect(notices.notices.map((n) => n.text)).toContain(translate('connection.sessionRpcTimeout'))
      expect(first.closedByClient).toBe(true)
      expect(realConnection.state).toBe('connecting')

      // Reconnect opens second socket; new clicks work immediately without replaying old clicks.
      await vi.advanceTimersByTimeAsync(100)
      const second = sockets[1]!
      second.handlers.opened()
      second.respond(second.sent[0]!['id'], {
        server_version: '1',
        protocol: PROTOCOL_VERSION,
        cwd: '/work',
      })
      await flushPromises()
      expect(realConnection.state).toBe('open')
      expect(second.sent.map((m) => m['op'])).toEqual(['hello'])

      const openAfter = workspace.openSession('ses_3')
      await flushPromises()
      expect(second.sent.some((m) => m['op'] === 'attach')).toBe(true)
      const attachMsg = second.sent.find((m) => m['op'] === 'attach')!
      second.respond(attachMsg['id'], {
        snapshot: snapshot([userMessage('u1', 'ok')], { info: session('ses_3') }),
      })
      await openAfter
      expect(workspace.currentId).toBe('ses_3')
      expect(workspace.chat('ses_3').attachment).toBe('foreground')
    } finally {
      connection.getApi = origGetApi
      realConnection.close()
      vi.useRealTimers()
    }
  })

  it('runs real attach(true) during early reconnect before onConnected reconciliation finishes', async () => {
    const s1 = session('ses_1', { attached: 1 })
    const s2 = session('ses_2', { attached: 0 })
    const workspace = setup([s1, s2])
    await workspace.openSession('ses_1')
    api.attach.mockClear()

    // 1. Single-mode early reconnect: clicking current ses_1 runs real attach(true) and applies snapshot.
    const configGate1 = deferredPromise<void>()
    connection.loadConfig.mockReturnValueOnce(configGate1.promise)
    api.listSessions.mockResolvedValue([s1, s2])
    const reconnecting1 = workspace.onConnected(true, {
      url: 'ws://x/ws',
      cwd: '/work',
      sessionId: undefined,
      split: false,
    })
    api.attach.mockResolvedValueOnce(snapshot([userMessage('m_re1', 'after reconnect')], { info: s1 }))
    await workspace.openSession('ses_1')
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_1', true, 50)
    expect(workspace.chat('ses_1').seqOf('m_re1')).toBe(0)
    configGate1.resolve()
    await reconnecting1
    expect(api.attach).toHaveBeenCalledTimes(1)

    // 2. Split-mode early reconnect: clicking watched tile ses_2 runs attach(true) and applies snapshot.
    api.watchAll.mockResolvedValue([s1, s2])
    await workspace.enterSplit()
    expect(workspace.chat('ses_2').attachment).toBe('watching')
    api.attach.mockClear()
    const configGate2 = deferredPromise<void>()
    connection.loadConfig.mockReturnValueOnce(configGate2.promise)
    const reconnecting2 = workspace.onConnected(true, {
      url: 'ws://x/ws',
      cwd: '/work',
      sessionId: undefined,
      split: false,
    })
    api.attach.mockResolvedValueOnce(snapshot([userMessage('m_re2', 'offline delta')], { info: s2 }))
    await workspace.openSession('ses_2')
    expect(api.attach).toHaveBeenCalledTimes(1)
    expect(api.attach).toHaveBeenCalledWith('ses_2', true, 50)
    expect(workspace.mode).toBe('single')
    expect(workspace.currentId).toBe('ses_2')
    expect(workspace.chat('ses_2').seqOf('m_re2')).toBe(0)
    configGate2.resolve()
    await reconnecting2
    expect(api.attach).toHaveBeenCalledTimes(1)
  })
})
