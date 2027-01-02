// One session's conversation as blocks.
//
//   snapshot / events --> Transcript --flush(now), once per frame--> Block[]
//                           |  text growth goes through the StreamPacer first
//
// Pure TypeScript, no Vue: the store wraps `blocks` in a shallowRef and calls `flush` from the
// frame loop. Events change the model at once; what the view shows changes only in `flush`, which
// also releases paced text, so a burst of events costs one view update.

import type {
  Delta,
  Message,
  Part,
  PermissionRequest,
  QuestionRequest,
  SessionEvent,
  SessionInfo,
  SessionSnapshot,
} from '../proto/generated'
import { isFinalToolState, reuseIfEqual } from './blocks.ts'
import type { Block } from './blocks.ts'
import { buildBlocks, messageText } from './buildBlocks.ts'
import type { MessageEntry } from './buildBlocks.ts'
import { PartView } from './partView.ts'
import { StreamPacer } from './streamPacer.ts'
import { partialPurpose } from './toolArgs.ts'

export const DEFAULT_PAGE_SIZE = 100
export const MAX_SERVER_PAGE_SIZE = 1000
export const DEFAULT_MESSAGE_WINDOW_SIZE = 50

export interface TranscriptOptions {
  reportError(message: string): void // an event that does not fit the conversation
}

interface MessageBlocks {
  seq: number
  entry: MessageEntry
  blocks: Block[]
  stale: boolean // before the last compaction
  lastCompaction: boolean
}

const TAIL_ERROR_KEY = 'session:error'
const STREAM_SEPARATOR = '@'

type TextLikePart = Extract<Part, { type: 'text' | 'reasoning' }>

function isTextLike(part: Part | undefined): part is TextLikePart {
  return part?.type === 'text' || part?.type === 'reasoning'
}

function isEndedMessage(message: Message): boolean {
  return message.role === 'user' || message.time_end !== null || message.error !== null
}

function isCompactionMessage(message: Message): boolean {
  return message.role === 'user' && message.source.kind === 'compaction'
}

function maxSeq(a: number | undefined, b: number | undefined): number | undefined {
  if (a === undefined) return b
  if (b === undefined) return a
  return Math.max(a, b)
}

// A pacer stream is one part of one message: "<part index>@<message id>".
function streamKey(messageId: string, index: number): string {
  return `${index}${STREAM_SEPARATOR}${messageId}`
}

function parseStreamKey(stream: string): { messageId: string; index: number } {
  const at = stream.indexOf(STREAM_SEPARATOR)
  return { index: Number(stream.slice(0, at)), messageId: stream.slice(at + 1) }
}

// A tool call the backend did not finish before it stopped.
function unfinishedTool(part: Part): part is Extract<Part, { type: 'tool' }> {
  return part.type === 'tool' && !isFinalToolState(part.state)
}

export class Transcript {
  private readonly options: TranscriptOptions
  private readonly pacer = new StreamPacer()
  private entries: MessageBlocks[] = []
  private _loadedStart = 0
  private _totalMessages = 0
  private _lastCompactionSeq: number | undefined
  private readonly byId = new Map<string, MessageBlocks>()
  private readonly seenExternalIds = new Set<string>()
  private readonly dirty = new Set<string>() // messages whose blocks must be rebuilt
  private readonly pacedMessages = new Set<string>() // messages with text in the pacer
  private structureChanged = false
  private tailChanged = false
  private flat: readonly Block[] = []
  private tailError: Block | undefined

  info: SessionInfo | undefined
  closed = false
  readonly permissions = new Map<string, PermissionRequest>()
  readonly questions = new Map<string, QuestionRequest>()
  queued: Message[] = []
  // The last `Error` event; it stays until the user sends the next prompt.
  private errorText = ''
  private windowSize = DEFAULT_MESSAGE_WINDOW_SIZE

  constructor(options: TranscriptOptions) {
    this.options = options
  }

  setWindowSize(size: number): void {
    this.windowSize = Number.isFinite(size) ? Math.max(0, Math.round(size)) : DEFAULT_MESSAGE_WINDOW_SIZE
  }

  get configuredWindowSize(): number {
    return this.windowSize
  }

  get isUnlimited(): boolean {
    return this.windowSize === 0
  }

  get pageSize(): number {
    if (this.windowSize === 0) return DEFAULT_PAGE_SIZE
    return Math.max(1, Math.min(this.windowSize, MAX_SERVER_PAGE_SIZE))
  }

  get effectiveWindow(): number {
    if (this.windowSize === 0) return 0
    return this.windowSize * 2
  }

  get blocks(): readonly Block[] {
    return this.flat
  }

  get loadedStart(): number {
    return this._loadedStart
  }

  get loadedEnd(): number {
    return this._loadedStart + this.entries.length
  }

  get totalMessages(): number {
    return this._totalMessages
  }

  get totalCount(): number {
    return this._totalMessages
  }

  get lastCompactionSeq(): number | undefined {
    return this._lastCompactionSeq
  }

  get residentCount(): number {
    return this.entries.length
  }

  get hasOlder(): boolean {
    return this._loadedStart > 0
  }

  get moreBefore(): boolean {
    return this.hasOlder
  }

  get hasNewer(): boolean {
    return this.loadedEnd < this._totalMessages
  }

  get busy(): boolean {
    return this.info !== undefined && this.info.status.state !== 'idle'
  }

  // Something is waiting for the next `flush`: keep the frame loop running.
  get needsFlush(): boolean {
    return this.dirty.size > 0 || this.structureChanged || this.tailChanged || !this.pacer.isEmpty()
  }

  get oldestMessageId(): string | undefined {
    return this.entries[0]?.entry.message.id
  }

  get newestMessageId(): string | undefined {
    return this.entries.at(-1)?.entry.message.id
  }

  seqOf(messageId: string): number | undefined {
    return this.byId.get(messageId)?.seq
  }

  previewText(messageId: string, partIndex: number): string | undefined {
    const message = this.byId.get(messageId)?.entry.message
    if (!message || message.role !== 'assistant' || this.closed) return undefined
    if (message.time_end === null || message.error !== null) return undefined
    const part = message.parts[partIndex]
    return part?.type === 'text' ? part.text : undefined
  }

  findMessageSeq(predicate: (message: Message) => boolean): number | undefined {
    for (let i = this.entries.length - 1; i >= 0; i--) {
      const item = this.entries[i]!
      if (predicate(item.entry.message)) return item.seq
    }
    return undefined
  }

  // Whether the newest tool call still waits for its delay to pass.
  get lastToolDelayed(): boolean {
    return this.lastDelayedCallId !== undefined
  }

  get lastDelayedCallId(): string | undefined {
    const reply = this.entries.findLast(({ entry }) => entry.message.role === 'assistant')
    const tool = reply?.entry.message.parts.findLast((part) => part.type === 'tool')
    return tool?.type === 'tool' && tool.state === 'delayed' ? tool.call_id : undefined
  }

  // The text of the message as the copy button gives it.
  textOf(messageId: string): string {
    const message = this.byId.get(messageId)?.entry.message
    return message ? messageText(message) : ''
  }

  lastReplyText(): string {
    const reply = this.entries.findLast(
      ({ entry }) => entry.message.role === 'assistant' && messageText(entry.message) !== '',
    )
    return reply ? messageText(reply.entry.message) : ''
  }

  // A prompt was sent: the error of the turn before is history.
  clearError(): void {
    if (this.errorText === '') return
    this.errorText = ''
    this.tailChanged = true
  }

  // A page of older messages: prepended above the current window. If resident count exceeds
  // `effectiveWindow`, trims excess ended messages from the tail.
  prependPage(messages: Message[], startSeq: number, moreBefore?: boolean): string[] {
    const previousFirstId = this.entries[0]?.entry.message.id
    if (messages.length === 0) {
      if (moreBefore === false && this._loadedStart > 0) {
        const prevStart = this._loadedStart
        this._loadedStart = 0
        this.reindexEntries()
        this._totalMessages = Math.max(this.entries.length, this._totalMessages - prevStart)
        if (this._lastCompactionSeq !== undefined) {
          this._lastCompactionSeq =
            this._lastCompactionSeq >= prevStart
              ? this._lastCompactionSeq - prevStart
              : this.scanLastCompactionSeq()
        }
        if (previousFirstId) this.markDirty(previousFirstId)
        this.structureChanged = true
      }
      return []
    }

    const added = messages.filter((message) => !this.byId.has(message.id))
    if (added.length === 0) return []

    const nextStart = Math.max(0, startSeq)
    const addedEntries = added.map((message, index) => this.newEntry(message, nextStart + index, false, 0))
    this.entries = [...addedEntries, ...this.entries]
    this._loadedStart = nextStart
    this.reindexEntries()
    this.advanceLastCompactionSeq(this.scanLastCompactionSeq())
    if (previousFirstId) this.markDirty(previousFirstId)
    this.structureChanged = true

    const evicted: string[] = []
    if (!this.isUnlimited && this.entries.length > this.effectiveWindow) {
      let excess = this.entries.length - this.effectiveWindow
      while (excess > 0 && this.entries.length > 0) {
        const tail = this.entries.at(-1)!
        if (!isEndedMessage(tail.entry.message)) break
        this.entries.pop()
        this.dropEntry(tail)
        evicted.push(tail.entry.message.id)
        this.seenExternalIds.add(tail.entry.message.id)
        excess--
      }
    }
    return evicted
  }

  // A page of newer messages: appended below the current window. If resident count exceeds
  // `effectiveWindow`, trims excess ended messages from the head.
  appendPage(
    messages: Message[],
    startSeq: number,
    reachedEnd = false,
  ): { evictedIds: string[]; trimmedCount: number } {
    const baseSeq = Math.max(0, startSeq)
    let appended = false
    for (let i = 0; i < messages.length; i++) {
      const message = messages[i]!
      if (this.byId.has(message.id)) continue
      const seq = baseSeq + i
      if (seq < this.loadedEnd) continue
      const added = this.newEntry(message, this.loadedEnd, false, 0)
      this.entries.push(added)
      appended = true
    }
    if (reachedEnd || messages.length === 0 || this.loadedEnd >= this._totalMessages) {
      this._totalMessages = this.loadedEnd
      this.seenExternalIds.clear()
    }
    this.advanceLastCompactionSeq(this.scanLastCompactionSeq())

    const evictedIds: string[] = []
    let trimmedCount = 0
    if (!this.isUnlimited && this.entries.length > this.effectiveWindow) {
      let excess = this.entries.length - this.effectiveWindow
      while (excess > 0 && this.entries.length > 0) {
        const head = this.entries[0]!
        if (!isEndedMessage(head.entry.message)) break
        this.entries.shift()
        this.dropEntry(head)
        this._loadedStart += 1
        evictedIds.push(head.entry.message.id)
        trimmedCount += 1
        excess--
      }
      if (trimmedCount > 0) this.reindexEntries()
    }

    if (appended || trimmedCount > 0) this.structureChanged = true
    return { evictedIds, trimmedCount }
  }

  replaceRange(messages: Message[], startSeq: number, totalMessages?: number): void {
    this.replaceWindow(messages, Math.max(0, startSeq), totalMessages, false)
    this.advanceLastCompactionSeq(this.scanLastCompactionSeq())
  }

  // Truncates from the head on detach, keeping the newest `keep` messages (exempting unended).
  trimToTail(keep = this.pageSize): string[] {
    if (this.isUnlimited) return []
    const keepCount = Math.max(0, Math.floor(keep))
    if (this.entries.length <= keepCount) return []
    const evicted: string[] = []
    while (this.entries.length > keepCount) {
      const head = this.entries[0]!
      if (!isEndedMessage(head.entry.message)) break
      this.entries.shift()
      this.dropEntry(head)
      this._loadedStart += 1
      evicted.push(head.entry.message.id)
    }
    if (evicted.length > 0) {
      this.reindexEntries()
      this.structureChanged = true
    }
    return evicted
  }

  load(snapshot: SessionSnapshot): void {
    this.info = snapshot.info
    this.queued = snapshot.queued
    this.closed = false
    this.errorText = ''
    this.tailChanged = true
    this.permissions.clear()
    for (const request of snapshot.pending_permissions) this.permissions.set(request.call_id, request)
    this.questions.clear()
    for (const request of snapshot.pending_questions) this.questions.set(request.call_id, request)
    this.replaceWindow(snapshot.messages, snapshot.start_seq ?? 0, snapshot.total_messages, false)
    this._lastCompactionSeq = maxSeq(snapshot.last_compaction_seq ?? undefined, this.scanLastCompactionSeq())
  }

  // The backend stopped before it loaded the session again: as on a load, unfinished tool calls
  // are cancelled, nothing waits for an answer, and the queued prompts are part of the history.
  markStopped(now: number): void {
    const stopped = Date.now()
    for (const { entry } of this.entries) {
      const { message } = entry
      if (!message.parts.some((part) => part.type === 'tool')) continue
      message.parts = message.parts.map((part): Part =>
        unfinishedTool(part) ? { ...part, state: 'cancelled', time_end: stopped, run_at: null } : part,
      )
      this.markDirty(message.id) // built again, without the card its call may have had
    }
    this.permissions.clear()
    this.questions.clear()
    this.errorText = ''
    this.tailChanged = true
    for (const message of this.queued) this.upsertMessage(message, now)
    this.queued = []
  }

  apply(event: SessionEvent, now: number): void {
    switch (event.type) {
      case 'info':
        this.setInfo(event.info)
        break
      case 'message':
        this.upsertMessage(event.message, now)
        break
      case 'part':
        this.replacePart(event.message_id, event.index, event.part, now)
        break
      case 'delta':
        this.applyDelta(event.message_id, event.index, event.delta, now)
        break
      case 'removed':
        this.removeMessage(event.message_id)
        break
      case 'reset':
        this.replaceWindow(event.messages, event.start_seq ?? 0, event.total_messages, true)
        this._lastCompactionSeq = maxSeq(event.last_compaction_seq ?? undefined, this.scanLastCompactionSeq())
        break
      case 'permission':
        this.permissions.set(event.request.call_id, event.request)
        this.markDirty(event.request.message_id)
        break
      case 'permission_resolved':
        this.resolvePermission(event.call_id)
        break
      case 'question':
        this.questions.set(event.request.call_id, event.request)
        this.markDirty(event.request.message_id)
        break
      case 'question_resolved':
        this.resolveQuestion(event.call_id)
        break
      case 'queue':
        this.queued = event.messages
        break
      case 'closed':
        this.closed = true
        break
      case 'error':
        this.errorText = event.text
        this.tailChanged = true
        break
    }
  }

  // Shows everything the pacer holds, e.g. when the user stops the turn.
  settle(): void {
    for (const chunk of this.pacer.takeAll()) this.show(chunk.stream, chunk.text)
    this.pacedMessages.forEach((id) => this.markDirty(id))
    this.pacedMessages.clear()
  }

  // Releases what the pacer says is due and rebuilds the blocks that changed.
  // Returns true when `blocks` is a new array.
  flush(now: number): boolean {
    for (const chunk of this.pacer.take(now)) this.show(chunk.stream, chunk.text)
    this.markDrained()
    if (this.dirty.size === 0 && !this.structureChanged && !this.tailChanged) return false

    const wasStructured = this.structureChanged
    // Whether a message is the first decides its turn divider.
    const first = this.entries[0]
    if (wasStructured && first) this.dirty.add(first.entry.message.id)
    if (wasStructured) this.markCompactions()
    for (const id of this.dirty) this.rebuild(id)
    this.dirty.clear()
    this.structureChanged = false
    this.tailChanged = false
    return this.publish()
  }

  private setInfo(info: SessionInfo): void {
    const wasBusy = this.busy
    this.info = info
    if (wasBusy === this.busy) return
    // Whether the last reply is still streaming depends on it.
    for (const { entry } of this.entries) {
      if (entry.message.role === 'assistant') this.markDirty(entry.message.id)
    }
  }

  private upsertMessage(message: Message, now: number): void {
    const existing = this.byId.get(message.id)
    if (!existing) {
      if (this.loadedEnd === this._totalMessages) {
        this.addMessage(message, true, now)
      } else {
        // Viewing older history: keep the current window steady and count each unseen external message once.
        if (this.seenExternalIds.has(message.id)) return
        this.seenExternalIds.add(message.id)
        this._totalMessages += 1
        if (isCompactionMessage(message)) {
          const prev = this._lastCompactionSeq
          this.advanceLastCompactionSeq(this._totalMessages - 1)
          if (this._lastCompactionSeq !== prev) this.structureChanged = true
        }
      }
      return
    }

    const { entry } = existing
    const previous = entry.message
    entry.message = { ...message, parts: previous.parts }
    const paceFrom = message.role === 'assistant' ? now : undefined
    message.parts.forEach((part, index) => this.setPart(entry, index, part, paceFrom))
    for (let index = message.parts.length; index < previous.parts.length; index++) this.dropView(entry, index)
    entry.message.parts.length = message.parts.length
    if (isCompactionMessage(message)) {
      const prev = this._lastCompactionSeq
      this.advanceLastCompactionSeq(existing.seq)
      if (this._lastCompactionSeq !== prev) this.structureChanged = true
    }
    this.markDirty(message.id)
  }

  private replacePart(messageId: string, index: number, part: Part, now: number): void {
    const existing = this.byId.get(messageId)
    if (!existing) return // outside the loaded window or removed
    if (index > existing.entry.message.parts.length) {
      this.options.reportError(
        `part ${index} of message ${messageId} arrived before part ${existing.entry.message.parts.length}`,
      )
      return
    }
    const paceFrom = existing.entry.message.role === 'assistant' ? now : undefined
    this.setPart(existing.entry, index, part, paceFrom)
    this.markDirty(messageId)
  }

  private applyDelta(messageId: string, index: number, delta: Delta, now: number): void {
    const existing = this.byId.get(messageId)
    if (!existing) return // outside the loaded window or removed
    const { entry } = existing
    const parts = entry.message.parts

    const created = index === parts.length
    if (created) this.setPart(entry, index, emptyPartFor(delta, index, now), now)
    const part = parts[index]
    if (!part) {
      this.options.reportError(`delta for part ${index} of message ${messageId}, which has ${parts.length}`)
      return
    }

    if (delta.type === 'tool_input' && part.type === 'tool') {
      part.raw_input += delta.text
      if (part.purpose === '') part.purpose = partialPurpose(part.raw_input) ?? ''
    } else if (delta.type === part.type && (part.type === 'text' || part.type === 'reasoning')) {
      if (delta.text.length > 0) {
        part.text += delta.text
        this.pacer.push({ stream: streamKey(messageId, index), text: delta.text }, now)
        this.pacedMessages.add(messageId)
      } else if (!created) {
        return
      }
    } else {
      this.options.reportError(
        `${delta.type} delta for a ${part.type} part (message ${messageId}, part ${index})`,
      )
      return
    }
    this.markDirty(messageId)
  }

  private removeMessage(messageId: string): void {
    const existing = this.byId.get(messageId)
    if (!existing) {
      const wasSeenExternal = this.seenExternalIds.delete(messageId)
      if (wasSeenExternal) {
        this._totalMessages = Math.max(this.loadedEnd, this._totalMessages - 1)
      } else if (this.loadedEnd === this._totalMessages && this._loadedStart > 0) {
        const prevStart = this._loadedStart
        this._loadedStart -= 1
        this.reindexEntries()
        this._totalMessages = Math.max(this.loadedEnd, this._totalMessages - 1)
        if (this._lastCompactionSeq !== undefined && this._lastCompactionSeq >= prevStart) {
          this._lastCompactionSeq -= 1
        }
        this.structureChanged = true
      } else if (this._totalMessages > this.loadedEnd) {
        this._totalMessages = Math.max(this.loadedEnd, this._totalMessages - 1)
      }
      return
    }
    const removedSeq = existing.seq
    const idx = this.entries.indexOf(existing)
    if (idx >= 0) this.entries.splice(idx, 1)
    this.dropEntry(existing)
    this.reindexEntries()
    this._totalMessages = Math.max(this.loadedEnd, this._totalMessages - 1)
    if (this._lastCompactionSeq !== undefined) {
      if (removedSeq === this._lastCompactionSeq) {
        this._lastCompactionSeq = this.scanLastCompactionSeq()
      } else if (removedSeq < this._lastCompactionSeq) {
        this._lastCompactionSeq -= 1
      }
    }
    this.structureChanged = true
  }

  // Removes the request and returns it, if it was pending.
  resolvePermission(callId: string): PermissionRequest | undefined {
    const request = this.permissions.get(callId)
    if (!request) return undefined
    this.permissions.delete(callId)
    this.markDirty(request.message_id)
    return request
  }

  resolveQuestion(callId: string): QuestionRequest | undefined {
    const request = this.questions.get(callId)
    if (!request) return undefined
    this.questions.delete(callId)
    this.markDirty(request.message_id)
    return request
  }

  // History loaded or replaced as a whole: shown at once, not paced.
  // `keepBlocks`: the messages that stay keep their blocks, so only what differs changes.
  private replaceWindow(
    messages: Message[],
    startSeq: number,
    totalMessages: number | undefined,
    keepBlocks: boolean,
  ): void {
    const previous = keepBlocks ? this.byId : new Map<string, MessageBlocks>()
    const previousBlocks = new Map([...previous].map(([id, existing]) => [id, existing.blocks]))
    this.pacedMessages.clear()
    this.pacer.takeAll()
    this.entries = []
    this.byId.clear()
    this.seenExternalIds.clear()
    this.dirty.clear()

    const effectiveStart = Math.max(0, startSeq)
    this._loadedStart = effectiveStart
    messages.forEach((message, index) => {
      const seq = effectiveStart + index
      const added = this.newEntry(message, seq, false, 0)
      added.blocks = previousBlocks.get(message.id) ?? []
      this.entries.push(added)
    })
    this._totalMessages = Math.max(
      totalMessages ?? effectiveStart + messages.length,
      effectiveStart + messages.length,
    )
    this.structureChanged = true
  }

  private addMessage(message: Message, live: boolean, now: number): void {
    const seq = this.loadedEnd
    const added = this.newEntry(message, seq, live, now)
    this.entries.push(added)
    this._totalMessages += 1
    if (isCompactionMessage(message)) this.advanceLastCompactionSeq(seq)
    this.structureChanged = true
  }

  // Registers the message; the caller places it in `entries`.
  private newEntry(message: Message, seq: number, live: boolean, now: number): MessageBlocks {
    this.seenExternalIds.delete(message.id)
    const entry: MessageEntry = { message: { ...message, parts: [] }, views: new Map() }
    const existing: MessageBlocks = { seq, entry, blocks: [], stale: false, lastCompaction: false }
    this.byId.set(message.id, existing)

    const paced = live && message.role === 'assistant'
    message.parts.forEach((part, index) => this.setPart(entry, index, part, paced ? now : undefined))
    this.markDirty(message.id)
    return existing
  }

  private dropEntry(existing: MessageBlocks): void {
    const id = existing.entry.message.id
    existing.entry.views.forEach((_view, index) => this.pacer.discard(streamKey(id, index)))
    this.byId.delete(id)
    this.dirty.delete(id)
    this.pacedMessages.delete(id)
  }

  private reindexEntries(): void {
    this.entries.forEach((existing, index) => {
      existing.seq = this._loadedStart + index
    })
  }

  private scanLastCompactionSeq(): number | undefined {
    for (let i = this.entries.length - 1; i >= 0; i--) {
      const entry = this.entries[i]!
      if (isCompactionMessage(entry.entry.message)) return entry.seq
    }
    return undefined
  }

  private advanceLastCompactionSeq(seq: number | undefined): void {
    this._lastCompactionSeq = maxSeq(this._lastCompactionSeq, seq)
  }

  // Messages before the last compaction are stale; the compaction itself carries the note.
  private markCompactions(): void {
    const compSeq = this._lastCompactionSeq
    this.entries.forEach((existing) => {
      const stale = compSeq !== undefined && existing.seq < compSeq
      const lastCompaction = compSeq !== undefined && existing.seq === compSeq
      if (existing.stale === stale && existing.lastCompaction === lastCompaction) return
      existing.stale = stale
      existing.lastCompaction = lastCompaction
      this.dirty.add(existing.entry.message.id)
    })
  }

  // Sets part `index` to `part`. `paceFrom`: the time to pace new text from, or undefined to
  // show it at once.
  private setPart(entry: MessageEntry, index: number, part: Part, paceFrom: number | undefined): void {
    const { message } = entry
    const previous = message.parts[index]
    message.parts[index] = part

    if (part.type !== 'text' && part.type !== 'reasoning') {
      this.dropView(entry, index)
      return
    }
    const sameKind = previous?.type === part.type
    if (!sameKind) this.dropView(entry, index)
    let view = entry.views.get(index)
    if (!view) {
      view = new PartView(part.type === 'text')
      entry.views.set(index, view)
    }

    const previousText = sameKind && isTextLike(previous) ? previous.text : ''
    const stream = streamKey(message.id, index)
    const extendsPrevious = part.text.startsWith(previousText)
    if (paceFrom !== undefined && extendsPrevious) {
      const added = part.text.slice(previousText.length)
      if (added === '') return
      this.pacer.push({ stream, text: added }, paceFrom)
      this.pacedMessages.add(message.id)
      return
    }
    this.pacer.discard(stream)
    view.setText(part.text)
  }

  private dropView(entry: MessageEntry, index: number): void {
    if (!entry.views.delete(index)) return
    this.pacer.discard(streamKey(entry.message.id, index))
  }

  private show(stream: string, text: string): void {
    const { messageId, index } = parseStreamKey(stream)
    const entry = this.byId.get(messageId)?.entry
    entry?.views.get(index)?.append(text)
    this.markDirty(messageId)
  }

  // A message whose last paced text was just shown stops streaming and may show its error.
  private markDrained(): void {
    for (const id of this.pacedMessages) {
      const entry = this.byId.get(id)?.entry
      const stillPaced =
        entry && entry.message.parts.some((_, index) => this.pacer.hasPending(streamKey(id, index)))
      if (stillPaced) continue
      this.pacedMessages.delete(id)
      this.markDirty(id)
    }
  }

  private markDirty(messageId: string): void {
    if (this.byId.has(messageId)) this.dirty.add(messageId)
  }

  private rebuild(messageId: string): void {
    const existing = this.byId.get(messageId)
    if (!existing) return
    const { entry } = existing
    const previousBlocks = new Map(existing.blocks.map((block) => [block.key, block]))

    const built = buildBlocks(entry, {
      sessionBusy: this.busy,
      hasOlderRows: this.hasOlder,
      isFirst: existing.seq === this._loadedStart,
      stale: existing.stale,
      lastCompaction: existing.lastCompaction,
      isPacing: (index) => this.pacer.hasPending(streamKey(messageId, index)),
      permissions: this.permissions,
      questions: this.questions,
    })
    existing.blocks = built.map((block) => reuseIfEqual(previousBlocks.get(block.key), block))
  }

  // The session's error as a block at the end, unless the last message already shows it.
  private tailErrorBlock(): Block | undefined {
    const text = this.errorText
    const lastError = this.entries.at(-1)?.entry.message.error
    if (text === '' || text === lastError) {
      this.tailError = undefined
      return undefined
    }
    const block: Block = {
      kind: 'error',
      key: TAIL_ERROR_KEY,
      messageId: '',
      streaming: false,
      stale: false,
      text,
    }
    this.tailError = reuseIfEqual(this.tailError?.kind === 'error' ? this.tailError : undefined, block)
    return this.tailError
  }

  // The flat list, or the old array when nothing in it changed.
  private publish(): boolean {
    const next = this.entries.flatMap((existing) => existing.blocks)
    const tail = this.tailErrorBlock()
    if (tail) next.push(tail)
    const blocksUnchanged =
      next.length === this.flat.length && next.every((block, i) => block === this.flat[i])
    if (blocksUnchanged) return false
    this.flat = next
    return true
  }
}

function emptyPartFor(delta: Delta, index: number, now: number): Part {
  if (delta.type === 'text') return { type: 'text', text: '', time: now }
  if (delta.type === 'reasoning') return { type: 'reasoning', text: '', time: now, time_end: null }
  return {
    type: 'tool',
    call_id: `pending-${index}`,
    name: '',
    purpose: '',
    input: null,
    raw_input: '',
    state: 'streaming',
    output: null,
    time: now,
    time_end: null,
  }
}
