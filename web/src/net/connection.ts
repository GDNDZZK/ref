// One protocol connection: handshake, request/response matching by id, server frames,
// and reconnecting with backoff.
//
//   transport frame --> parse --> response?  --> resolves the request with that id
//                              \-> otherwise --> frame listeners
//
// After a reconnect the handshake runs again and listeners are told the connection is
// `open` once more; whatever the upper layer attached is its own to restore.

import { describeError } from '../errorMessage.ts'
import { PROTOCOL_VERSION } from '../proto/generated'
import type { JsonValue, NotifyKind, Request, RestoreOffer, ServerFrame } from '../proto/generated'
import type { BridgeIssue, ServerInfo, Transport, TransportFactory } from './transport.ts'
import { abortImageBindings } from './imageGet.ts'

export type ConnectionState = 'connecting' | 'open' | 'closed'

export type EventFrame = Exclude<ServerFrame, { kind: 'response' }>

export interface HelloResult {
  server_version: string
  protocol?: number // absent in servers older than protocol 2
  cwd: string
  readonly?: boolean
  restore_offer?: RestoreOffer | null // absent on read-only connections
}

const PROTOCOL_WITHOUT_FIELD = 1 // servers older than protocol 2 do not report theirs

// The protocol version the server speaks (1 while it has not said or not answered yet).
export function protocolOf(hello: HelloResult | undefined): number {
  return hello?.protocol ?? PROTOCOL_WITHOUT_FIELD
}

export class RefError extends Error {
  readonly code?: string

  constructor(message: string, code?: string | null) {
    super(message)
    this.code = code ?? undefined
  }
}

// A matched negative response, unlike a lost connection or a malformed reply.
export class RefResponseError extends RefError {}

const FRAME_ERRORS = {
  json: 'invalid JSON from the server',
  shape: 'server frame is not an object',
  kind: 'unknown frame kind',
  unmatched: 'response for unknown request',
}

export class RefFrameError extends RefError {
  constructor(reason: keyof typeof FRAME_ERRORS) {
    super(FRAME_ERRORS[reason])
  }
}

export interface ConnectionOptions {
  connect: TransportFactory
  client: string // shown to other clients, e.g. "ref-web"
  cwd?: string // default: the one ref-web reports when the transport opens
  token?: string
  notifyKinds?: () => NotifyKind[] // asked at each handshake, so a reconnect carries the current choice
  retryDelaysMs?: number[] // waits between reconnect attempts; the last one repeats
  // Asked after each lost connection; true stops the retrying for good (e.g. the key was refused).
  // A rejection is reported as a connection error and the retrying goes on.
  giveUp?: () => Promise<boolean>
}

const DEFAULT_RETRY_DELAYS_MS = [500, 1000, 2000, 4000, 8000]
const BRIDGE_BUSY_MIN_DELAY_MS = 5000
const SESSION_STATE_RPC_TIMEOUT_MS = 15_000
const SESSION_MESSAGES_RPC_TIMEOUT_MS = 8_000
const MAX_TIMED_OUT_MESSAGES = 128

interface Pending {
  configReply: boolean
  timer?: ReturnType<typeof setTimeout>
  resolve(result: JsonValue): void
  reject(error: Error): void
}

function validConfigEnvelope(frame: Extract<ServerFrame, { kind: 'response' }>): boolean {
  const { ok, result, error, code } = frame
  if (ok === true) {
    if (error != null || code != null) return false
    return result !== null && typeof result === 'object' && !Array.isArray(result)
  }
  if (ok !== false || result != null) return false
  if (error != null && typeof error !== 'string') return false
  return code == null || (typeof code === 'string' && code.length > 0)
}

export class RefConnection {
  private transport: Transport | undefined
  private nextId = 1
  private pending = new Map<number, Pending>()
  private readonly timedOutMessageIds = new Set<number>()
  private currentState: ConnectionState = 'connecting'
  private attempt = 0
  private retryTimer: ReturnType<typeof setTimeout> | undefined
  private readonly frameListeners = new Set<(frame: EventFrame) => void>()
  private readonly stateListeners = new Set<(state: ConnectionState, detail: string) => void>()
  private readonly errorListeners = new Set<(error: Error) => void>()
  private helloResult: HelloResult | undefined
  bridgeIssue?: BridgeIssue

  private readonly options: ConnectionOptions

  constructor(options: ConnectionOptions) {
    this.options = options
  }

  get state(): ConnectionState {
    return this.currentState
  }

  get hello(): HelloResult | undefined {
    return this.helloResult
  }

  get transportInfo(): ServerInfo | undefined {
    return this.transport?.info
  }

  get readonly(): boolean {
    return this.transport?.info?.readonly === true || this.helloResult?.readonly === true
  }

  open(): void {
    this.dial()
  }
  close(detail = 'closed by the client'): void {
    clearTimeout(this.retryTimer)
    this.retryTimer = undefined
    this.bridgeIssue = undefined
    this.timedOutMessageIds.clear()
    this.setState('closed', detail)
    this.failPending(new RefError('the connection was closed'))
    const transport = this.transport
    this.transport = undefined
    abortImageBindings(transport?.info)
    transport?.close()
  }

  onFrame(listener: (frame: EventFrame) => void): () => void {
    this.frameListeners.add(listener)
    return () => this.frameListeners.delete(listener)
  }

  onState(listener: (state: ConnectionState, detail: string) => void): () => void {
    this.stateListeners.add(listener)
    return () => this.stateListeners.delete(listener)
  }

  // Frames the client could not make sense of.
  onError(listener: (error: Error) => void): () => void {
    this.errorListeners.add(listener)
    return () => this.errorListeners.delete(listener)
  }

  // Rejects with RefError when the server answers `ok: false` or the connection goes away.
  request(request: Request): Promise<JsonValue> {
    const transport = this.transport
    if (!transport || this.currentState !== 'open') {
      return Promise.reject(new RefError('not connected'))
    }
    return this.send(transport, request)
  }

  private deadlineFor(request: Request): number | undefined {
    if (request.op === 'attach' || request.op === 'watch_all' || request.op === 'detach') {
      return SESSION_STATE_RPC_TIMEOUT_MS
    }
    if (request.op === 'messages') return SESSION_MESSAGES_RPC_TIMEOUT_MS
    return undefined
  }

  private takePending(id: number): Pending | undefined {
    const pending = this.pending.get(id)
    if (!pending) return undefined
    this.pending.delete(id)
    if (pending.timer !== undefined) clearTimeout(pending.timer)
    return pending
  }

  private rememberTimedOutMessage(id: number): void {
    this.timedOutMessageIds.delete(id)
    this.timedOutMessageIds.add(id)
    if (this.timedOutMessageIds.size > MAX_TIMED_OUT_MESSAGES) {
      const oldest = this.timedOutMessageIds.values().next().value
      if (oldest !== undefined) this.timedOutMessageIds.delete(oldest)
    }
  }

  private expire(transport: Transport, id: number, op: Request['op']): void {
    if (transport !== this.transport) return
    const pending = this.takePending(id)
    if (!pending) return
    pending.reject(new RefError('Session request timed out', 'session_rpc_timeout'))
    if (op === 'messages') {
      this.rememberTimedOutMessage(id)
      return
    }
    this.lost(transport, `${op} timed out`)
    transport.close()
  }

  private send(transport: Transport, request: Request): Promise<JsonValue> {
    const id = this.nextId++
    return new Promise((resolve, reject) => {
      const configReply =
        request.op === 'get_config_files' ||
        request.op === 'save_config_file' ||
        request.op === 'preview_config_reset'
      const deadline = this.deadlineFor(request)
      const entry: Pending = { resolve, reject, configReply }
      if (deadline !== undefined) {
        entry.timer = setTimeout(() => this.expire(transport, id, request.op), deadline)
      }
      this.pending.set(id, entry)
      try {
        transport.send(JSON.stringify({ id, ...request }))
      } catch (error) {
        const failed = this.takePending(id)
        failed?.reject(error instanceof Error ? error : new RefError(String(error)))
      }
    })
  }

  private dial(): void {
    this.retryTimer = undefined
    this.setState('connecting', this.attempt === 0 ? 'connecting' : `reconnecting (attempt ${this.attempt})`)
    const transport = this.options.connect({
      opened: () => {
        if (transport === this.transport) void this.handshake(transport)
      },
      message: (text) => {
        if (transport === this.transport) this.receive(text)
      },
      closed: (reason, issue) => this.lost(transport, reason, issue),
    })
    this.transport = transport
  }

  private async handshake(transport: Transport): Promise<void> {
    const { client, token, notifyKinds } = this.options
    const cwd = this.options.cwd ?? transport.info?.cwd
    try {
      if (cwd === undefined) throw new RefError('no working directory for the session')
      const result = await this.send(transport, {
        op: 'hello',
        client,
        version: PROTOCOL_VERSION,
        cwd,
        token: token ?? null,
        notify: transport.info?.readonly === true ? [] : (notifyKinds?.() ?? []),
      })
      if (transport !== this.transport) return
      this.helloResult = result as unknown as HelloResult
    } catch (error) {
      const lostMeanwhile = transport !== this.transport
      if (lostMeanwhile) return // lost() has dealt with it
      // The server refused us (bad token, wrong protocol): retrying would be refused again.
      this.close(describeError(error))
      return
    }
    this.attempt = 0
    this.bridgeIssue = undefined
    this.setState('open', 'connected')
  }

  private lost(transport: Transport, reason: string, issue?: BridgeIssue): void {
    if (transport !== this.transport) return // an old socket closing late
    this.transport = undefined
    this.timedOutMessageIds.clear()
    abortImageBindings(transport.info)
    this.failPending(new RefError(`the connection was lost: ${reason}`))
    if (this.currentState === 'closed') return
    this.bridgeIssue = issue
    if (issue === 'limit') {
      // Reattaching could immediately trigger the very same oversized reply.
      this.setState('closed', reason)
      return
    }

    const delays = this.options.retryDelaysMs ?? DEFAULT_RETRY_DELAYS_MS
    const backoff = delays[Math.min(this.attempt, delays.length - 1)] ?? 0
    const delay = issue === 'busy' ? Math.max(backoff, BRIDGE_BUSY_MIN_DELAY_MS) : backoff
    this.attempt++
    const timer = setTimeout(() => this.dial(), delay)
    this.retryTimer = timer
    this.setState('connecting', `lost (${reason}); retrying`)
    this.askToGiveUp(timer).catch((error) => this.reportError(error))
  }

  private async askToGiveUp(timer: ReturnType<typeof setTimeout>): Promise<void> {
    const giveUp = await this.options.giveUp?.()
    if (giveUp && this.retryTimer === timer) this.close('the connection was refused for good')
  }

  private receive(text: string): void {
    let parsed: unknown
    try {
      parsed = JSON.parse(text)
    } catch {
      this.reportError(new RefFrameError('json'))
      return
    }
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
      this.reportError(new RefFrameError('shape'))
      return
    }
    const frame = parsed as ServerFrame

    if (frame.kind === 'response') {
      this.settle(frame)
      return
    }
    switch (frame.kind) {
      case 'event':
      case 'sessions':
      case 'toast':
      case 'notify':
      case 'config_changed':
      case 'groups_changed':
      case 'history_changed':
      case 'update_status':
      case 'update_applying':
      case 'restore_offer':
        for (const listener of [...this.frameListeners]) this.callListener(() => listener(frame))
        return
      default:
        this.reportError(new RefFrameError('kind'))
    }
  }

  private settle(frame: Extract<ServerFrame, { kind: 'response' }>): void {
    const pending = this.takePending(frame.id)
    if (!pending) {
      if (typeof frame.id === 'number' && this.timedOutMessageIds.delete(frame.id)) return
      this.reportError(new RefFrameError('unmatched'))
      return
    }
    if (pending.configReply && !validConfigEnvelope(frame)) {
      pending.reject(new RefError('invalid response'))
      return
    }
    if (frame.ok === true) {
      pending.resolve(frame.result)
    } else if (frame.ok === false) {
      pending.reject(new RefResponseError(frame.error ?? 'request failed', frame.code))
    } else {
      pending.reject(new RefError('invalid response'))
    }
  }

  private failPending(error: Error): void {
    const failed = [...this.pending.values()]
    this.pending.clear()
    for (const pending of failed) {
      if (pending.timer !== undefined) clearTimeout(pending.timer)
      pending.reject(error)
    }
  }

  private setState(state: ConnectionState, detail: string): void {
    this.currentState = state
    for (const listener of [...this.stateListeners]) this.callListener(() => listener(state, detail))
  }

  private reportError(error: unknown): void {
    const wrapped = error instanceof Error ? error : new RefError(String(error))
    for (const listener of [...this.errorListeners]) {
      try {
        listener(wrapped)
      } catch (listenerError) {
        console.error('an error listener threw', listenerError) // nobody left to tell
      }
    }
  }

  // A listener that throws must not keep the others from hearing the news.
  private callListener(call: () => void): void {
    try {
      call()
    } catch (error) {
      this.reportError(error)
    }
  }
}
