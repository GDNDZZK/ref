// Builders for tests: the smallest valid messages and sessions.

import { flushPromises } from '@vue/test-utils'
import { vi } from 'vitest'
import { nextTick } from 'vue'
import { RefApi } from '../net/api.ts'
import { protocolOf, RefConnection } from '../net/connection.ts'
import type { ServerInfo, Transport, TransportHandlers } from '../net/transport.ts'
import { PROTOCOL_VERSION } from '../proto/generated'
import type {
  Message,
  Part,
  Question,
  QuestionRequest,
  SessionEvent,
  SessionInfo,
  SessionSnapshot,
} from '../proto/generated'
import { ChatSession } from './chatSession.ts'

export function info(overrides: Partial<SessionInfo> = {}): SessionInfo {
  return {
    id: 'ses_1',
    name: 'test',
    title: 'Test',
    agent: 'build',
    model: { provider: 'p', model: 'm' },
    cwd: '/work',
    created_at: 0,
    updated_at: 0,
    status: { state: 'idle' },
    attached: 1,
    live: true,
    parent: null,
    must_report: false,
    context: { used: 0, max: 0, recommend: 0, auto: 0 },
    ...overrides,
  }
}

export function userMessage(
  id: string,
  text: string,
  source: Message['source'] = { kind: 'human' },
): Message {
  return {
    id,
    role: 'user',
    time: 0,
    time_end: 0,
    source,
    parts: [{ type: 'text', text, time: 0 }],
    model: null,
    agent: null,
    usage: null,
    error: null,
  }
}

export function assistantMessage(id: string, parts: Part[] = [], overrides: Partial<Message> = {}): Message {
  return {
    id,
    role: 'assistant',
    time: 0,
    time_end: null,
    source: { kind: 'human' },
    parts,
    model: null,
    agent: null,
    usage: null,
    error: null,
    ...overrides,
  }
}

export const textPart = (text: string): Part => ({ type: 'text', text, time: 0 })
export const reasoningPart = (text: string): Part => ({ type: 'reasoning', text, time: 0, time_end: null })

type ToolPart = Extract<Part, { type: 'tool' }>

export function toolPart(callId: string, state: ToolPart['state'] = 'running'): ToolPart {
  return {
    type: 'tool',
    call_id: callId,
    name: 'bash',
    purpose: 'Run it',
    input: { command: 'ls' },
    raw_input: '{"command":"ls"}',
    state,
    output: null,
    time: 0,
    time_end: null,
  }
}

export function snapshot(messages: Message[], overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  const startSeq = overrides.start_seq ?? overrides.layout_metas?.length ?? 0
  const totalMessages = overrides.total_messages ?? startSeq + messages.length
  return {
    info: info(),
    messages,
    more_before: false,
    total_messages: totalMessages,
    start_seq: startSeq,
    pending_permissions: [],
    pending_questions: [],
    queued: [],
    ...overrides,
  }
}

export function question(overrides: Partial<Question> = {}): Question {
  return {
    question: 'Which one?',
    header: 'Pick',
    multiple: false,
    custom: true,
    options: [
      { label: 'A', description: 'first', default: false },
      { label: 'B', description: 'second', default: true },
    ],
    ...overrides,
  }
}

export function questionRequest(
  questions: Question[] = [question()],
  overrides: Partial<QuestionRequest> = {},
): QuestionRequest {
  return { session_id: 'ses_1', message_id: 'a1', call_id: 'c1', time: 1, questions, ...overrides }
}

// A session on a stubbed api whose callbacks do nothing.
export function chatSessionWith(api: object, id = 'ses_1'): ChatSession {
  return new ChatSession(id, {
    api: () => api as unknown as RefApi,
    notify: vi.fn(),
    draftRestored: vi.fn(),
  })
}

export interface OrderedSession {
  connection: RefConnection
  api: RefApi
  session: ChatSession
  count(sid: string, imageId: string, retry?: boolean): number
  imageCount(): number
  take(op: string): number
  answer(id: number, result: unknown): Promise<void>
  respond(op: string, result: unknown): Promise<void>
  event(event: SessionEvent): Promise<void>
  assertDrained(): void
  dispose(): void
}

// Real id matching, promise chain and event dispatch. Keep sends even after their
// replies so a second request cannot hide behind a discarded result.
export async function orderedSession(observer = false, bridge = true): Promise<OrderedSession> {
  let socket!: TransportHandlers
  const transportInfo: ServerInfo = {
    version: 'test',
    cwd: '/work',
    mock: false,
    readonly: observer,
    ...(bridge ? { image_get_v1: true } : {}),
  }
  const requests: { op: string; id: number }[] = []
  const seen = new Set<number>()
  const held = new Set<number>()
  const images: { sid: string; imageId: string; retry: boolean }[] = []
  let errors = 0
  function send(text: string): void {
    try {
      const request = JSON.parse(text) as Record<string, unknown>
      const { op, id, session_id: sid, image_id: imageId } = request
      if (typeof op !== 'string' || typeof id !== 'number' || !Number.isSafeInteger(id) || seen.has(id)) {
        errors++
        return
      }
      seen.add(id)
      requests.push({ op, id })
      if (op === 'hello') {
        if (request.version !== PROTOCOL_VERSION || seen.size !== 1) errors++
        return
      }
      if (sid !== session.id) errors++
      if (op === 'get_image' && typeof sid === 'string' && typeof imageId === 'string' && imageId) {
        if ('web_retry' in request && request.web_retry !== true) errors++
        images.push({ sid, imageId, retry: request.web_retry === true })
      } else if (op === 'attach') {
        if (request.foreground !== !observer) errors++
      } else if (op === 'messages') {
        // Both late and fresh pages in these fixtures must use this same anchor.
        if (request.before !== 'first') errors++
      } else if (op !== 'detach') errors++
    } catch {
      errors++
    }
  }
  const connection = new RefConnection({
    client: 'test',
    connect(handlers: TransportHandlers): Transport {
      socket = handlers
      return { send, close() {}, info: transportInfo }
    },
  })
  const api = new RefApi(connection)
  const session = new ChatSession('ses_1', {
    api: () => api,
    readonly: () => connection.readonly,
    notify: vi.fn(),
    draftRestored: vi.fn(),
  })
  const stopErrors = connection.onError(() => {
    errors++
  })
  const stopFrames = connection.onFrame((frame) => {
    if (frame.kind === 'event' && frame.session_id === session.id) session.applyEvent(frame.event)
    else errors++
  })
  async function deliver(frame: unknown): Promise<void> {
    socket.message(JSON.stringify(frame))
    await flushPromises() // one message task, not just one microtask
    await nextTick()
  }
  function take(op: string): number {
    const next = requests.shift()
    if (!next || next.op !== op || errors) throw new Error('unexpected request')
    held.add(next.id)
    return next.id
  }
  function answer(id: number, result: unknown): Promise<void> {
    if (!held.delete(id)) throw new Error('unexpected answer')
    return deliver({ kind: 'response', id, ok: true, result, error: null })
  }
  const respond = (op: string, result: unknown) => answer(take(op), result)
  function assertDrained(): void {
    if (errors || requests.length || held.size) throw new Error('frame ledger not drained')
  }
  function dispose(): void {
    stopFrames()
    stopErrors()
    session.dispose()
    connection.close()
  }
  try {
    connection.open()
    socket.opened()
    await respond('hello', {
      server_version: 'test',
      cwd: '/work',
      protocol: PROTOCOL_VERSION,
      readonly: observer,
    })
    if (
      connection.state !== 'open' ||
      protocolOf(connection.hello) !== PROTOCOL_VERSION ||
      connection.transportInfo !== transportInfo ||
      (connection.transportInfo?.image_get_v1 === true) !== bridge ||
      connection.readonly !== observer ||
      connection.hello?.readonly !== observer
    ) {
      throw new Error('handshake failed')
    }
    assertDrained()
  } catch (error) {
    dispose()
    throw error
  }
  return {
    connection,
    api,
    session,
    take,
    answer,
    respond,
    assertDrained,
    dispose,
    event: (event) => deliver({ kind: 'event', session_id: session.id, event }),
    count: (sid, imageId, retry = false) =>
      images.filter((sent) => sent.sid === sid && sent.imageId === imageId && sent.retry === retry).length,
    imageCount: () => images.length,
  }
}
