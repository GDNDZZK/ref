import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest'
import { PROTOCOL_VERSION } from '../proto/generated'
import type { NotifyKind } from '../proto/generated'
import { RefConnection, RefError, RefFrameError, RefResponseError } from './connection.ts'
import type { ConnectionState } from './connection.ts'
import { RefApi } from './api.ts'
import type { TransportHandlers } from './transport.ts'

// A transport the test drives by hand.
class FakeSocket {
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

  serverSends(frame: unknown): void {
    this.handlers.message(typeof frame === 'string' ? frame : JSON.stringify(frame))
  }

  respond(id: unknown, result: unknown = {}): void {
    this.serverSends({ kind: 'response', id, ok: true, result, error: null })
  }
}

function setup(
  retryDelaysMs = [100, 200],
  notifyKinds?: () => NotifyKind[],
  giveUp?: () => Promise<boolean>,
) {
  const sockets: FakeSocket[] = []
  const connection = new RefConnection({
    connect: (handlers) => {
      const socket = new FakeSocket(handlers)
      sockets.push(socket)
      return socket
    },
    client: 'ref-web-test',
    cwd: '/work',
    notifyKinds,
    retryDelaysMs,
    giveUp,
  })
  const states: ConnectionState[] = []
  const errors: Error[] = []
  connection.onState((state) => states.push(state))
  connection.onError((error) => errors.push(error))
  return { connection, sockets, states, errors }
}

// Opens and completes the handshake on the latest socket.
async function openFully(env: ReturnType<typeof setup>): Promise<FakeSocket> {
  env.connection.open()
  const socket = env.sockets.at(-1)!
  socket.handlers.opened()
  socket.respond(socket.sent[0]!['id'], { server_version: '1', protocol: PROTOCOL_VERSION, cwd: '/work' })
  await vi.waitFor(() => expect(env.connection.state).toBe('open'))
  return socket
}

describe('RefConnection', () => {
  beforeEach(() => vi.useFakeTimers())
  afterEach(() => vi.useRealTimers())

  it('says hello first and opens once the server answers', async () => {
    const env = setup()
    const socket = await openFully(env)

    expect(socket.sent[0]).toMatchObject({
      op: 'hello',
      client: 'ref-web-test',
      version: PROTOCOL_VERSION,
      cwd: '/work',
      notify: [],
    })
    expect(env.states).toEqual(['connecting', 'open'])
    expect(env.connection.hello?.cwd).toBe('/work')
  })

  it('asks for the notification kinds at every handshake', async () => {
    let kinds: NotifyKind[] = ['turn_done']
    const env = setup([100], () => kinds)
    const socket = await openFully(env)
    expect(socket.sent[0]).toMatchObject({ op: 'hello', notify: ['turn_done'] })

    kinds = ['permission', 'turn_error']
    socket.handlers.closed('gone')
    vi.advanceTimersByTime(100)
    const second = env.sockets.at(-1)!
    second.handlers.opened()
    expect(second.sent[0]).toMatchObject({ op: 'hello', notify: ['permission', 'turn_error'] })
  })

  it('matches responses to requests by id, in any order', async () => {
    const env = setup()
    const socket = await openFully(env)

    const first = env.connection.request({ op: 'ping' })
    const second = env.connection.request({ op: 'list_sessions' })
    const [, firstFrame, secondFrame] = socket.sent
    socket.respond(secondFrame!['id'], { sessions: [] })
    socket.respond(firstFrame!['id'], { pong: true })

    await expect(second).resolves.toEqual({ sessions: [] })
    await expect(first).resolves.toEqual({ pong: true })
  })

  it('rejects a request the server answers with ok: false', async () => {
    const env = setup()
    const socket = await openFully(env)

    const request = env.connection.request({ op: 'ping' })
    socket.serverSends({
      kind: 'response',
      id: socket.sent[1]!['id'],
      ok: false,
      result: null,
      error: 'nope',
    })

    await expect(request).rejects.toBeInstanceOf(RefError)
    await expect(request).rejects.toBeInstanceOf(RefResponseError)
    await expect(request).rejects.toMatchObject({ message: 'nope', code: undefined })
  })

  it('does not mark a malformed response as an explicit rejection', async () => {
    const env = setup()
    const socket = await openFully(env)
    const request = env.connection.request({ op: 'ping' })
    socket.serverSends({ kind: 'response', id: socket.sent[1]!['id'] })
    await expect(request).rejects.toBeInstanceOf(RefError)
    await expect(request).rejects.not.toBeInstanceOf(RefResponseError)
  })

  it('attaches the server error code to RefError when present', async () => {
    const env = setup()
    const socket = await openFully(env)

    const request = env.connection.request({ op: 'ping' })
    socket.serverSends({
      kind: 'response',
      id: socket.sent[1]!['id'],
      ok: false,
      result: null,
      error: 'gone',
      code: 'no_pending_question',
    })

    await expect(request).rejects.toBeInstanceOf(RefError)
    await expect(request).rejects.toMatchObject({ message: 'gone', code: 'no_pending_question' })
  })

  const configRequests = [
    { op: 'save_config_file' as const, file: 'ref.json', content: '{}', release_ids: [] },
    {
      op: 'preview_config_reset' as const,
      file: 'ref.json',
      content: '{}',
      release_ids: [],
      target: { kind: 'all' as const },
      expected_revision: 'r',
    },
    { op: 'get_config_files' as const },
  ]
  const malformed = [
    {},
    { ok: 'false' },
    { ok: true },
    { ok: true, result: [] },
    { ok: true, result: null },
    { ok: true, result: 1 },
    { ok: true, result: {}, error: 'sensitive-data' },
    { ok: true, result: {}, code: 'config_stale' },
    { ok: true, result: {}, error: '' },
    { ok: true, result: {}, code: '' },
    { ok: false, result: {} },
    { ok: false, result: false },
    { ok: false, error: { toString: null } },
    { ok: false, error: [] },
    { ok: false, code: {} },
    { ok: false, code: '' },
  ]
  it.each(configRequests.flatMap((request) => malformed.map((frame) => ({ request, frame }))))(
    'settles malformed config replies once #%#',
    async ({ request, frame }) => {
      const env = setup()
      onTestFinished(() => env.connection.close())
      const socket = await openFully(env)
      const failed = env.connection.request(request)
      const ping = env.connection.request({ op: 'ping' })
      const id = socket.sent[1]!['id']
      socket.serverSends({ kind: 'response', id, ...frame })
      socket.respond(id)
      socket.respond(socket.sent[2]!['id'], [])
      await expect(failed).rejects.toMatchObject({ message: 'invalid response', code: undefined })
      await expect(failed).rejects.not.toBeInstanceOf(RefResponseError)
      await expect(ping).resolves.toEqual([])
      expect(env.errors).toHaveLength(1)
      expect(env.connection.state).toBe('open')
    },
  )

  it.each(configRequests)('matches only the live config request #%#', async (request) => {
    const env = setup()
    onTestFinished(() => env.connection.close())
    const socket = await openFully(env)
    const first = env.connection.request(request)
    const second = env.connection.request(request)
    const id = socket.sent[1]!['id']
    socket.respond(String(id))
    socket.serverSends({ kind: 'response', ok: false })
    socket.serverSends({ kind: 'unknown', id })
    socket.serverSends('not json')
    socket.serverSends({ kind: 'response', id, ok: false, result: null, error: null })
    await expect(first).rejects.toBeInstanceOf(RefResponseError)
    await expect(first).rejects.toMatchObject({ code: undefined })
    socket.serverSends({ kind: 'response', id: socket.sent[2]!['id'], ok: false, code: 'future' })
    await expect(second).rejects.toBeInstanceOf(RefResponseError)
    await expect(second).rejects.toMatchObject({ code: 'future' })
    const lost = env.connection.request(request)
    socket.handlers.closed('gone')
    socket.respond(socket.sent[3]!['id'])
    await expect(lost).rejects.not.toBeInstanceOf(RefResponseError)
    expect(env.errors.map((e) => e.message)).toEqual([
      'response for unknown request',
      'response for unknown request',
      'unknown frame kind',
      'invalid JSON from the server',
    ])
    env.connection.close()
  })

  it('rejects requests while not connected', async () => {
    const env = setup()
    await expect(env.connection.request({ op: 'ping' })).rejects.toThrow('not connected')
  })

  it('hands events, sessions, toasts and notifications to frame listeners', async () => {
    const env = setup()
    const socket = await openFully(env)
    const seen: string[] = []
    env.connection.onFrame((frame) => seen.push(frame.kind))

    socket.serverSends({ kind: 'sessions', sessions: [] })
    socket.serverSends({ kind: 'toast', level: 'info', text: 'hi' })
    socket.serverSends({ kind: 'event', session_id: 's', event: { type: 'closed' } })
    socket.serverSends({ kind: 'restore_offer', offer: null, restored_ids: [] })

    expect(seen).toEqual(['sessions', 'toast', 'event', 'restore_offer'])
  })

  it('reports malformed frames instead of dropping them silently', async () => {
    const env = setup()
    const socket = await openFully(env)

    socket.serverSends('not json')
    socket.serverSends({ kind: 'mystery' })
    socket.respond(999)

    expect(env.errors.map((e) => e.message)).toEqual([
      'invalid JSON from the server',
      'unknown frame kind',
      'response for unknown request',
    ])
  })

  it('drops a frame that is not an object and reports it', async () => {
    const env = setup()
    const socket = await openFully(env)

    socket.serverSends('null')
    socket.serverSends('42')

    expect(env.errors.map((e) => e.message)).toEqual([
      'server frame is not an object',
      'server frame is not an object',
    ])
  })

  it.each([
    ['sensitive-data{', 'invalid JSON from the server'],
    ['"sensitive-data"', 'server frame is not an object'],
    ['["sensitive-data"]', 'server frame is not an object'],
    ['{"error":"sensitive-data"}', 'unknown frame kind'],
    ['{"kind":"sensitive-data"}', 'unknown frame kind'],
    ['{"kind":{"toString":null}}', 'unknown frame kind'],
    ['{"kind":"sensitive-data","id":ID,"ok":false}', 'unknown frame kind'],
    ['{"kind":"response","id":999,"error":"sensitive-data"}', 'response for unknown request'],
    ['{"kind":"response","id":"ID","ok":true}', 'response for unknown request'],
    ['{"kind":"response","id":{"toString":null}}', 'response for unknown request'],
    ['{"kind":"response","error":"sensitive-data"}', 'response for unknown request'],
  ])('unmatched frames never echo values %#', async (raw: string, category: string) => {
    const env = setup()
    const socket = await openFully(env)
    const seen: string[] = []
    env.connection.onFrame((frame) => seen.push(frame.kind))
    const request = (key: string) =>
      env.connection.request(configRequests[0]!).then(
        (value) => seen.push(JSON.stringify(value) === JSON.stringify({ [key]: true }) ? key : 'wrong'),
        () => seen.push('failed'),
      )
    const first = request('a')
    const second = request('b')
    const id = socket.sent[1]!['id']
    try {
      socket.serverSends(raw.replace('ID', String(id)))
      socket.serverSends({ kind: 'sessions', sessions: [] })
      await Promise.resolve()
      expect(seen).toEqual(['sessions'])
      socket.respond(socket.sent[2]!['id'], { b: true })
      await second
      expect(seen).toEqual(['sessions', 'b'])
      socket.respond(id, { a: true })
      await first
      expect(seen).toEqual(['sessions', 'b', 'a'])
      expect(env.errors.length).toBe(1)
      const error = env.errors[0]!
      expect(error instanceof RefError && error.code === undefined).toBe(true)
      expect(error instanceof RefResponseError).toBe(false)
      expect(error.message === category && !('cause' in error)).toBe(true)
      expect(env.connection.state).toBe('open')
      expect(socket.closedByClient).toBe(false)
    } finally {
      env.connection.close()
      await Promise.all([first, second])
    }
  })

  it('reports a listener that throws and still calls the others', async () => {
    const env = setup()
    const socket = await openFully(env)
    const seen: unknown[] = []
    env.connection.onFrame(() => {
      throw new Error('broken listener')
    })
    env.connection.onFrame((frame) => seen.push(frame))

    socket.serverSends({ kind: 'toast', level: 'info', text: 'hi' })

    expect(seen).toHaveLength(1)
    expect(env.errors.map((e) => e.message)).toEqual(['broken listener'])
  })

  it('tells every state listener even when one throws', async () => {
    const env = setup()
    const states: string[] = []
    env.connection.onState(() => {
      throw new Error('broken state listener')
    })
    env.connection.onState((state) => states.push(state))

    env.connection.open()

    expect(states).toEqual(['connecting'])
    expect(env.errors.map((e) => e.message)).toEqual(['broken state listener'])
  })

  it('fails pending requests when the connection drops, then reconnects and says hello again', async () => {
    const env = setup([100])
    const socket = await openFully(env)
    const request = env.connection.request({ op: 'ping' })

    socket.handlers.closed('gone')
    await expect(request).rejects.toThrow('the connection was lost: gone')
    await expect(request).rejects.not.toBeInstanceOf(RefResponseError)
    expect(env.connection.state).toBe('connecting')

    vi.advanceTimersByTime(100)
    const second = env.sockets.at(-1)!
    expect(second).not.toBe(socket)
    second.handlers.opened()
    second.respond(second.sent[0]!['id'], { server_version: '1', protocol: PROTOCOL_VERSION, cwd: '/work' })
    await vi.waitFor(() => expect(env.connection.state).toBe('open'))
    expect(second.sent[0]).toMatchObject({ op: 'hello' })
  })

  it('fails every pending request and stops on an upstream limit', async () => {
    const env = setup()
    const socket = await openFully(env)
    const pending = [env.connection.request({ op: 'ping' }), env.connection.request({ op: 'shutdown' })]
    socket.handlers.closed('upstream limit', 'limit')
    for (const request of pending) await expect(request).rejects.toThrow('upstream limit')
    expect(env.connection.bridgeIssue).toBe('limit')
    expect(env.connection.state).toBe('closed')
    vi.advanceTimersByTime(60_000)
    expect(env.sockets).toHaveLength(1)
  })

  it('ignores a completed hello resuming after a limit close', async () => {
    const env = setup()
    env.connection.open()
    const socket = env.sockets[0]!
    socket.handlers.opened()
    socket.respond(socket.sent[0]!['id'], { cwd: '/work' })
    socket.handlers.closed('upstream limit', 'limit')
    await Promise.resolve()
    expect(env.connection.hello).toBeUndefined()
    expect(env.states).toEqual(['connecting', 'closed'])
  })

  it('backs off on a busy bridge without replay or accepting late closes from the old socket', async () => {
    const env = setup([100, 8000])
    const socket = await openFully(env)
    const pending = env.connection.request({ op: 'shutdown' })
    socket.handlers.closed('bridge busy', 'busy')
    await expect(pending).rejects.toThrow('bridge busy')
    expect(env.connection.bridgeIssue).toBe('busy')
    expect(env.connection.state).toBe('connecting')
    vi.advanceTimersByTime(4999)
    expect(env.sockets).toHaveLength(1)
    vi.advanceTimersByTime(1)
    expect(env.sockets).toHaveLength(2)
    env.sockets[1]!.handlers.closed('bridge busy', 'busy')
    vi.advanceTimersByTime(7999)
    expect(env.sockets).toHaveLength(2)
    vi.advanceTimersByTime(1)
    const third = env.sockets[2]!
    third.handlers.opened()
    third.respond(third.sent[0]!['id'], { cwd: '/work' })
    await Promise.resolve()
    socket.handlers.closed('upstream limit', 'limit')
    expect(env.connection.state).toBe('open')
    expect(env.connection.bridgeIssue).toBeUndefined()
    expect(third.sent.map((request) => request.op)).toEqual(['hello'])
  })

  it('honors giveUp while backing off from a busy bridge', async () => {
    const env = setup([100], undefined, async () => true)
    env.connection.open()
    env.sockets[0]!.handlers.closed('bridge busy', 'busy')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(env.connection.state).toBe('closed')
    expect(env.connection.bridgeIssue).toBeUndefined()
    expect(env.sockets).toHaveLength(1)
  })

  it('keeps a matched image limit local to its own request', async () => {
    const env = setup()
    const socket = await openFully(env)
    const image = env.connection.request({ op: 'get_image', session_id: 's', image_id: 'i' })
    const ping = env.connection.request({ op: 'ping' })
    socket.serverSends({ kind: 'response', id: socket.sent[1]!['id'], ok: false, code: 'preview_limit' })
    socket.respond(socket.sent[2]!['id'])
    await expect(image).rejects.toMatchObject({ code: 'preview_limit' })
    await expect(ping).resolves.toEqual({})
    expect(env.connection.state).toBe('open')
    expect(env.connection.bridgeIssue).toBeUndefined()
  })

  it('backs off between attempts, repeating the last delay', () => {
    const env = setup([100, 300])
    env.connection.open()

    env.sockets.at(-1)!.handlers.closed('refused')
    vi.advanceTimersByTime(99)
    expect(env.sockets).toHaveLength(1)
    vi.advanceTimersByTime(1)
    expect(env.sockets).toHaveLength(2)

    env.sockets.at(-1)!.handlers.closed('refused')
    vi.advanceTimersByTime(299)
    expect(env.sockets).toHaveLength(2)
    vi.advanceTimersByTime(1)
    expect(env.sockets).toHaveLength(3)

    env.sockets.at(-1)!.handlers.closed('refused')
    vi.advanceTimersByTime(300)
    expect(env.sockets).toHaveLength(4)
  })

  it('stops for good when the server refuses the handshake', async () => {
    const env = setup()
    env.connection.open()
    const socket = env.sockets[0]!
    socket.handlers.opened()
    socket.serverSends({
      kind: 'response',
      id: socket.sent[0]!['id'],
      ok: false,
      result: null,
      error: 'bad token',
    })

    await vi.waitFor(() => expect(env.connection.state).toBe('closed'))
    vi.advanceTimersByTime(60_000)
    expect(env.sockets).toHaveLength(1)
  })

  it('stops without reconnecting on protocol_mismatch and keeps the refusal reason', async () => {
    const env = setup()
    const details: Array<[ConnectionState, string]> = []
    env.connection.onState((state, detail) => details.push([state, detail]))
    const reason =
      'ref-server 0.2.1 speaks protocol 4, but this client (ref-web-test) speaks protocol 3. Update the client to the same version as ref-server.'
    env.connection.open()
    const socket = env.sockets[0]!
    socket.handlers.opened()
    socket.serverSends({
      kind: 'response',
      id: socket.sent[0]!['id'],
      ok: false,
      result: null,
      error: reason,
      code: 'protocol_mismatch',
    })

    await vi.waitFor(() => expect(env.connection.state).toBe('closed'))
    vi.advanceTimersByTime(60_000)
    expect(env.sockets).toHaveLength(1)
    expect(details.at(-1)).toEqual(['closed', reason])
  })

  it('does not reconnect after close()', async () => {
    const env = setup()
    await openFully(env)

    env.connection.close()
    vi.advanceTimersByTime(60_000)

    expect(env.connection.state).toBe('closed')
    expect(env.sockets).toHaveLength(1)
  })

  it('stops retrying when told to give up after a loss', async () => {
    const env = setup([100], undefined, () => Promise.resolve(true))
    env.connection.open()
    env.sockets[0]!.handlers.closed('closed (1006)')

    await vi.waitFor(() => expect(env.connection.state).toBe('closed'))
    vi.advanceTimersByTime(60_000)
    expect(env.sockets).toHaveLength(1)
  })

  it('keeps retrying when it is told to carry on', async () => {
    const giveUp = vi.fn(() => Promise.resolve(false))
    const env = setup([100], undefined, giveUp)
    env.connection.open()
    env.sockets[0]!.handlers.closed('closed (1006)')

    await vi.advanceTimersByTimeAsync(100)
    expect(giveUp).toHaveBeenCalledOnce()
    expect(env.sockets).toHaveLength(2)
    expect(env.connection.state).toBe('connecting')
  })

  it('reports a failing give-up check and keeps retrying', async () => {
    const env = setup([100], undefined, () => Promise.reject(new Error('probe broke')))
    env.connection.open()
    env.sockets[0]!.handlers.closed('closed (1006)')

    await vi.advanceTimersByTimeAsync(100)
    expect(env.errors.map((error) => error.message)).toEqual(['probe broke'])
    expect(env.sockets).toHaveLength(2)
  })

  it('reports readonly from hello and skips notification RPCs in readonly mode', async () => {
    const sockets: FakeSocket[] = []
    const connection = new RefConnection({
      connect: (handlers) => {
        const socket = new FakeSocket(handlers)
        sockets.push(socket)
        return socket
      },
      client: 'ref-web-test',
      cwd: '',
      notifyKinds: () => ['turn_done'],
    })
    const api = new RefApi(connection)
    connection.open()
    const socket = sockets[0]!
    socket.handlers.opened()
    socket.respond(socket.sent[0]!['id'], {
      server_version: '1',
      protocol: PROTOCOL_VERSION,
      cwd: '',
      readonly: true,
    })
    await vi.waitFor(() => expect(connection.state).toBe('open'))
    expect(connection.readonly).toBe(true)

    const beforeCount = socket.sent.length
    await api.setNotify(['turn_done'])
    await api.setFocus(true, ['ses_1'])
    expect(socket.sent).toHaveLength(beforeCount)
  })

  it('times out messages at 8s, ignores first late reply, and stays open', async () => {
    const env = setup()
    onTestFinished(() => env.connection.close())
    const socket = await openFully(env)

    const page = env.connection.request({ op: 'messages', session_id: 'ses_1', limit: 50 })
    const id = socket.sent[1]!['id'] as number
    let settled = false
    const markSettled = () => {
      settled = true
    }
    void page.then(markSettled, markSettled)

    await vi.advanceTimersByTimeAsync(7_999)
    expect(settled).toBe(false)
    expect(env.connection.state).toBe('open')

    await vi.advanceTimersByTimeAsync(1)
    await expect(page).rejects.toBeInstanceOf(RefError)
    await expect(page).rejects.not.toBeInstanceOf(RefResponseError)
    await expect(page).rejects.toMatchObject({ code: 'session_rpc_timeout' })
    expect(env.connection.state).toBe('open')
    expect(socket.closedByClient).toBe(false)

    // First late response is silently ignored; second late response and unknown ids report unmatched.
    socket.respond(id, { messages: [], more_before: false, start_seq: 0, end_seq: 0 })
    expect(env.errors).toEqual([])
    socket.respond(id, { messages: [], more_before: false, start_seq: 0, end_seq: 0 })
    socket.respond(999_999, {})
    expect(env.errors).toHaveLength(2)
    expect(env.errors[0]).toBeInstanceOf(RefFrameError)
    expect(env.errors[1]).toBeInstanceOf(RefFrameError)

    // Subsequent requests on the same socket still work.
    const ping = env.connection.request({ op: 'ping' })
    socket.respond(socket.sent[2]!['id'], { pong: true })
    await expect(ping).resolves.toEqual({ pong: true })
  })

  it('clears timers on normal settlement, send throw, and close without stray errors', async () => {
    const env = setup()
    onTestFinished(() => env.connection.close())
    const socket = await openFully(env)

    // Normal settlement clears its timer.
    const attached = env.connection.request({ op: 'attach', session_id: 'ses_1', foreground: true })
    socket.respond(socket.sent[1]!['id'], { snapshot: {} })
    await expect(attached).resolves.toEqual({ snapshot: {} })
    await vi.advanceTimersByTimeAsync(20_000)
    expect(env.connection.state).toBe('open')
    expect(env.sockets).toHaveLength(1)

    // Synchronous transport.send throw removes pending and clears its timer.
    const sendSpy = vi.spyOn(socket, 'send').mockImplementationOnce(() => {
      throw new Error('socket write failed')
    })
    await expect(
      env.connection.request({ op: 'attach', session_id: 'ses_2', foreground: true }),
    ).rejects.toThrow('socket write failed')
    sendSpy.mockRestore()
    await vi.advanceTimersByTimeAsync(20_000)
    expect(env.connection.state).toBe('open')
    expect(env.sockets).toHaveLength(1)

    // Closing right before timeout fails pending once and does not reconnect.
    const pending = env.connection.request({ op: 'detach', session_id: 'ses_1' })
    await vi.advanceTimersByTimeAsync(14_999)
    env.connection.close('bye')
    await expect(pending).rejects.toThrow('the connection was closed')
    await vi.advanceTimersByTimeAsync(5_000)
    expect(env.connection.state).toBe('closed')
    expect(env.sockets).toHaveLength(1)
  })

  it('does not apply navigation timeouts to long config saves and treats ok:false normally', async () => {
    const env = setup()
    onTestFinished(() => env.connection.close())
    const socket = await openFully(env)

    const save = env.connection.request(configRequests[0]!)
    await vi.advanceTimersByTimeAsync(60_000)
    expect(env.connection.state).toBe('open')
    socket.respond(socket.sent[1]!['id'], { files: [] })
    await expect(save).resolves.toEqual({ files: [] })

    const refused = env.connection.request({ op: 'attach', session_id: 'ses_1', foreground: true })
    socket.serverSends({
      kind: 'response',
      id: socket.sent[2]!['id'],
      ok: false,
      result: null,
      error: 'not found',
      code: 'not_found',
    })
    await expect(refused).rejects.toBeInstanceOf(RefResponseError)
    await expect(refused).rejects.toMatchObject({ code: 'not_found' })
    expect(env.connection.state).toBe('open')
  })

  it.each([
    { op: 'attach' as const, session_id: 'ses_1', foreground: true },
    { op: 'watch_all' as const, enabled: true },
    { op: 'detach' as const, session_id: 'ses_1' },
  ])(
    'reconnects on $op 15s timeout without re-entering lost or replaying writes',
    async (request) => {
      const env = setup([100, 200])
      onTestFinished(() => env.connection.close())
      const socket = await openFully(env)
      const seenFrames: string[] = []
      env.connection.onFrame((frame) => seenFrames.push(frame.kind))

      const nav = env.connection.request(request)
      const save = env.connection.request(configRequests[0]!)
      const navId = socket.sent[1]!['id']
      const saveId = socket.sent[2]!['id']
      let navSettled = false
      const markSettled = () => {
        navSettled = true
      }
      void nav.then(markSettled, markSettled)
      void save.catch(() => undefined)
      await vi.advanceTimersByTimeAsync(14_999)
      expect(navSettled).toBe(false)
      expect(env.connection.state).toBe('open')

      await vi.advanceTimersByTimeAsync(1)
      await expect(nav).rejects.toBeInstanceOf(RefError)
      await expect(nav).rejects.not.toBeInstanceOf(RefResponseError)
      await expect(nav).rejects.toMatchObject({ code: 'session_rpc_timeout' })
      await expect(save).rejects.toThrow('the connection was lost')
      await expect(save).rejects.not.toBeInstanceOf(RefResponseError)
      expect(socket.closedByClient).toBe(true)
      expect(env.connection.state).toBe('connecting')
      // Synchronous closed re-entry did not double-advance backoff or open two sockets.
      expect(env.sockets).toHaveLength(1)

      // Late messages and responses on the old socket are ignored.
      socket.respond(navId, {})
      socket.respond(saveId, { files: [] })
      socket.serverSends({ kind: 'sessions', sessions: [] })
      expect(seenFrames).toEqual([])
      expect(env.errors).toEqual([])

      // Second socket opens after first backoff delay (100ms) and does not replay any write.
      await vi.advanceTimersByTimeAsync(100)
      expect(env.sockets).toHaveLength(2)
      const second = env.sockets[1]!
      second.handlers.opened()
      second.respond(second.sent[0]!['id'], {
        server_version: '1',
        protocol: PROTOCOL_VERSION,
        cwd: '/work',
      })
      await vi.waitFor(() => expect(env.connection.state).toBe('open'))
      expect(second.sent.map((entry) => entry['op'])).toEqual(['hello'])
    },
  )
})
