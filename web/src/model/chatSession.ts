// One session as the window knows it: its conversation and how this window is attached to it.
//
//   events --> Transcript (model) --flush each frame--> blocks (shallowRef) --> components
//
// `blocks` is replaced as a whole, at most once per frame. The Workspace creates one per
// session the window has opened and keeps it until the session is closed, so switching away
// only detaches: the next attach replaces the history.
//
// The state is read through getters, so a template or computed that reads it is tracked.

import { effectScope, markRaw, reactive, ref, shallowReactive } from 'vue'
import type { EffectScope } from 'vue'
import { describeError } from '../errorMessage.ts'
import { useFrame } from '../motion/useFrame.ts'
import { RefError } from '../net/connection.ts'
import type { RefApi } from '../net/api.ts'
import type {
  GoalFileContent,
  Message,
  MessageLayoutMeta,
  NamedImage,
  Part,
  PermissionRequest,
  QuestionRequest,
  SessionEvent,
  SessionInfo,
  SessionSnapshot,
  ToastLevel,
} from '../proto/generated'
import type { Block, ImageRef } from './blocks.ts'
import { ImagePreviews, markdownImageId } from './imagePreviews.ts'
import { QuestionForm } from './questionForm.ts'
import { metaString } from './toolContent.ts'
import { DEFAULT_MESSAGE_WINDOW_SIZE, Transcript } from './transcript.ts'

// How this window is attached: `foreground` counts as a direct connection, `watching` only
// receives events (split view tiles).
export type Attachment = 'detached' | 'watching' | 'foreground'

// What the session is doing, for the status line.
export type Activity =
  'idle' | 'thinking' | 'running' | 'waiting_permission' | 'waiting_question' | 'retrying' | 'compacting'

export interface CompactionStreamState {
  active: boolean
  text: string
  reasoning: string
  model: string
  note: string
}

function emptyCompactionStream(): CompactionStreamState {
  return { active: false, text: '', reasoning: '', model: '', note: '' }
}

function partHasStoredImages(part: Part): boolean {
  if (part.type === 'image') return Boolean(part.id)
  if (part.type === 'tool') return Boolean(part.images?.some((image) => Boolean(image.id)))
  return false
}

function replacementHasStoredImages(replacement: Message | Part): boolean {
  if ('parts' in replacement) {
    return (
      replacement.parts.some(partHasStoredImages) ||
      Boolean(replacement.goal_context?.images?.some((image) => Boolean(image.id)))
    )
  }
  return partHasStoredImages(replacement)
}

export interface ChatSessionDeps {
  api(): RefApi
  notify(level: ToastLevel, text: string): void
  // Undo took a prompt back: the composer of the session gets its text and pictures.
  draftRestored(sessionId: string, text: string, images: NamedImage[]): void
  readonly?: () => boolean
}

export interface SessionJumpTarget {
  messageId?: string
  seq?: number
  toolMatch?: {
    kind: 'peer_msg' | 'spawn_child'
    needle: string
  }
}

const MAX_RESOLVE_REQUESTS = 8
const PEER_MSG_TOOLS = ['send_message', 'resume_session']
const SPAWN_CHILD_TOOLS = ['create_session']
const MARKDOWN_IMAGE_ID = /^(.*):m(\d+):[0-9a-f]{64}$/s

function matchesToolTarget(
  message: Message,
  toolMatch: NonNullable<SessionJumpTarget['toolMatch']>,
): boolean {
  if (message.role !== 'assistant' || !toolMatch.needle) return false
  const toolNames = toolMatch.kind === 'peer_msg' ? PEER_MSG_TOOLS : SPAWN_CHILD_TOOLS
  const metaKey = toolMatch.kind === 'peer_msg' ? 'message_id' : 'session_id'
  for (const part of message.parts) {
    if (part.type !== 'tool' || !toolNames.includes(part.name)) continue
    if (metaString(part.meta, metaKey) === toolMatch.needle) return true
    if (typeof part.output === 'string' && part.output.includes(toolMatch.needle)) return true
  }
  return false
}

// The backend's answer to a reply for a question or permission nobody waits for any more.
const NO_PENDING_QUESTION = 'No pending question with that id.'
const NO_PENDING_PERMISSION = 'No pending permission request with that id.'

function isNoPendingQuestion(error: unknown): boolean {
  if (error instanceof RefError && error.code === 'no_pending_question') return true
  return error instanceof Error && error.message === NO_PENDING_QUESTION // remove with protocol 5
}

function isNoPendingPermission(error: unknown): boolean {
  if (error instanceof RefError && error.code === 'no_pending_permission') return true
  return error instanceof Error && error.message === NO_PENDING_PERMISSION // remove with protocol 5
}

export class ChatSession {
  readonly id: string

  private readonly state = shallowReactive({
    blocks: [] as readonly Block[],
    info: undefined as SessionInfo | undefined,
    permissions: [] as PermissionRequest[],
    questions: [] as QuestionRequest[],
    sendingAnswers: [] as string[], // call ids whose answer is on its way
    queued: [] as readonly Message[], // waiting for the next safe point, in delivery order
    loaded: false,
    generation: 0, // counts the times the history was loaded or replaced
    imageGeneration: 0,
    previewGeneration: 0,
    imageSnapshotReady: false,
    attachment: 'detached' as Attachment,
    loadedStart: 0,
    loadedEnd: 0,
    totalMessages: 0,
    hasOlder: false,
    hasNewer: false,
    loadingOlder: false,
    loadingNewer: false,
    jumping: false,
    olderError: '',
    newerError: '',
    lastToolDelayed: false,
    lastDelayedCallId: undefined as string | undefined,
    thinkingExpanded: false,
    detailsExpanded: false,
    compactionStream: emptyCompactionStream(),
    pendingScrollSeq: undefined as number | undefined,
  })
  private readonly deps: ChatSessionDeps
  private readonly scope: EffectScope = effectScope()
  private transcript: Transcript
  private readonly flushing = ref(false) // something waits for the next frame
  private readonly images = new ImagePreviews('stored')
  private readonly messageImages = shallowReactive(new Map<string, Set<string>>()) // message id -> image ids
  private readonly imageRevisions = shallowReactive(new Map<string, number>())
  private readonly removedBeforeFlush = new Set<string>()
  private imageSerial = 0
  private readonly gallery = shallowReactive(new Map<string, readonly ImageRef[]>())
  private readonly previews = new ImagePreviews()
  private readonly forms = new Map<string, QuestionForm>() // call id -> what the user chose so far
  private windowSerial = 0
  private attachmentSerial = 0
  private disposed = false
  private windowSize = DEFAULT_MESSAGE_WINDOW_SIZE
  private olderMeta: MessageLayoutMeta[] = []

  // `info` is what the session list already knows, so the session can be shown before it is attached.
  constructor(id: string, deps: ChatSessionDeps, info?: SessionInfo) {
    this.id = id
    this.deps = deps
    this.state.info = info
    this.transcript = markRaw(this.newTranscript())
    this.scope.run(() => {
      useFrame(this.flushing, (_frameSeconds, now) => {
        if (this.transcript.flush(now)) {
          this.state.blocks = this.transcript.blocks
        }
        this.removedBeforeFlush.clear()
        this.flushing.value = this.transcript.needsFlush
      })
    })
  }

  get blocks(): readonly Block[] {
    return this.state.blocks
  }

  get totalMessages(): number {
    return this.state.totalMessages
  }

  get loadedStart(): number {
    return this.state.loadedStart
  }

  get loadedEnd(): number {
    return this.state.loadedEnd
  }

  get residentCount(): number {
    return this.transcript.residentCount
  }

  get info(): SessionInfo | undefined {
    return this.state.info
  }

  get permissions(): readonly PermissionRequest[] {
    return this.state.permissions
  }

  get queued(): readonly Message[] {
    return this.state.queued
  }

  get loaded(): boolean {
    return this.state.loaded
  }

  get generation(): number {
    return this.state.generation
  }

  get imageGeneration(): number {
    return this.state.imageGeneration
  }

  imageRevision(imageId: string): number {
    return this.imageRevisions.get(imageId) ?? 0
  }

  // Blocks can outlive their messages until the next frame (or through an exit
  // animation). Only the current index can authorize a new viewer.
  storedImageBound(imageId: string, residentOnly = false): boolean {
    // Stub ids end in :part:n or :g:n. The message id itself can contain colons.
    const last = imageId.lastIndexOf(':')
    const ownerEnd = imageId.lastIndexOf(':', last - 1)
    if (ownerEnd <= 0 || !/^\d+$/.test(imageId.slice(last + 1))) return false
    const part = imageId.slice(ownerEnd + 1, last)
    if (part !== 'g' && !/^\d+$/.test(part)) return false
    const mid = imageId.slice(0, ownerEnd)
    if (!this.messageImages.get(mid)?.has(imageId)) return false
    if (this.seqOf(mid) !== undefined) return true
    return !residentOnly && this.queued.some((message) => message.id === mid)
  }

  get storedImagesEnabled(): boolean {
    return this.state.imageSnapshotReady && (!this.isReadonly || this.info?.live === true)
  }

  get previewGeneration(): number {
    return this.state.previewGeneration
  }

  get previewsEnabled(): boolean {
    return this.state.imageSnapshotReady && !this.isReadonly && this.info?.live === true
  }

  get attachment(): Attachment {
    return this.state.attachment
  }

  get busy(): boolean {
    return this.state.info !== undefined && this.state.info.status.state !== 'idle'
  }

  get activity(): Activity {
    const status = this.state.info?.status
    if (!status) return 'idle'
    if (status.state === 'busy') return 'thinking'
    return status.state
  }

  // When the current run started (ms), if one is running.
  get busySince(): number | undefined {
    return this.state.info?.busy_since ?? undefined
  }

  get retry(): { attempt: number; at: number; error: string } | undefined {
    const status = this.state.info?.status
    return status?.state === 'retrying'
      ? { attempt: status.attempt, at: status.next_at, error: status.error }
      : undefined
  }

  get context(): { used: number; max: number; recommend: number; auto: number } | undefined {
    return this.state.info?.context
  }

  get compactionStream(): CompactionStreamState {
    return this.state.compactionStream
  }

  get hasOlder(): boolean {
    return this.state.hasOlder
  }

  get moreBefore(): boolean {
    return this.state.hasOlder
  }

  get hasNewer(): boolean {
    return this.state.hasNewer
  }

  get loadingOlder(): boolean {
    return this.state.loadingOlder
  }

  get loadingNewer(): boolean {
    return this.state.loadingNewer
  }

  get jumping(): boolean {
    return this.state.jumping
  }

  get olderError(): string {
    return this.state.olderError
  }

  get newerError(): string {
    return this.state.newerError
  }

  get lastToolDelayed(): boolean {
    return this.state.lastToolDelayed
  }

  get lastDelayedCallId(): string | undefined {
    return this.state.lastDelayedCallId
  }

  seqOf(messageId: string): number | undefined {
    return this.transcript.seqOf(messageId)
  }

  get pendingScrollSeq(): number | undefined {
    return this.state.pendingScrollSeq
  }

  requestScrollToSeq(seq: number): void {
    this.state.pendingScrollSeq = seq
  }

  consumePendingScrollSeq(): number | undefined {
    const seq = this.state.pendingScrollSeq
    this.state.pendingScrollSeq = undefined
    return seq
  }

  async resolveMessageSeq(
    target: SessionJumpTarget,
    stillWanted?: () => boolean,
  ): Promise<number | undefined> {
    if (stillWanted && !stillWanted()) return undefined
    if (target.seq !== undefined) return target.seq
    if (target.messageId) {
      const inWindow = this.transcript.seqOf(target.messageId)
      if (inWindow !== undefined) return inWindow
      const inOlder = this.olderMeta.find((entry) => entry.id === target.messageId)?.seq
      if (inOlder !== undefined) return inOlder
      if (this.olderMeta.length === 0 && this.transcript.loadedStart > 0) {
        return this.scanBackwardForSeq((message) => message.id === target.messageId, stillWanted)
      }
      return undefined
    }
    if (target.toolMatch) {
      const toolMatch = target.toolMatch
      const inWindow = this.transcript.findMessageSeq((message) => matchesToolTarget(message, toolMatch))
      if (inWindow !== undefined) return inWindow
      if (this.olderMeta.length > 0) {
        return this.probeOlderMetaForTool(toolMatch, stillWanted)
      }
      if (this.transcript.loadedStart > 0) {
        return this.scanBackwardForSeq((message) => matchesToolTarget(message, toolMatch), stillWanted)
      }
    }
    return undefined
  }

  get pendingPermission(): PermissionRequest | undefined {
    return this.state.permissions[0]
  }

  // The oldest question that still waits for an answer from this window.
  get pendingQuestion(): QuestionRequest | undefined {
    return this.state.questions.find((request) => !this.state.sendingAnswers.includes(request.call_id))
  }

  // Whether the answer for the call is on its way (the inputs of the card are locked).
  isSendingAnswer(callId: string): boolean {
    return this.state.sendingAnswers.includes(callId)
  }

  // The choices of one question call; they live as long as the question is pending.
  questionForm(request: QuestionRequest): QuestionForm {
    let form = this.forms.get(request.call_id)
    if (!form) {
      form = reactive(new QuestionForm(request)) as QuestionForm
      this.forms.set(request.call_id, form)
    }
    return form
  }

  // The defaults of the folds. A block flips against them when the user toggles it.
  get thinkingExpanded(): boolean {
    return this.state.thinkingExpanded
  }

  get detailsExpanded(): boolean {
    return this.state.detailsExpanded
  }

  setWindowSize(size: number): void {
    this.transcript.setWindowSize(size)
    this.windowSize = this.transcript.configuredWindowSize
  }

  private get isReadonly(): boolean {
    return this.deps.readonly?.() === true
  }

  // Attaches (or changes how it is attached) and shows the history the backend sends.
  async attach(foreground: boolean): Promise<void> {
    if (this.disposed) return
    const serial = ++this.attachmentSerial
    const effectiveForeground = this.isReadonly ? false : foreground
    const snapshot = await this.deps.api().attach(this.id, effectiveForeground, this.transcript.pageSize)
    if (this.disposed || serial !== this.attachmentSerial) return
    this.cancelWindowLoads()
    this.state.pendingScrollSeq = undefined
    this.transcript = markRaw(this.newTranscript())
    this.state.attachment = effectiveForeground ? 'foreground' : 'watching'
    this.state.loaded = true
    this.applySnapshot(snapshot)
  }

  // Moves between foreground and watching. While the window already receives the session's events
  // (split view subscribes to all of them) the history stays as it is; otherwise it is loaded again.
  async setForeground(foreground: boolean): Promise<void> {
    if (this.disposed || this.isReadonly) return
    const receivingEvents = this.state.loaded && this.state.attachment !== 'detached'
    if (!receivingEvents) return this.attach(foreground)
    const serial = ++this.attachmentSerial
    if (foreground) {
      await this.deps.api().attach(this.id, true, this.transcript.pageSize)
      if (this.disposed || serial !== this.attachmentSerial) return
    } else {
      await this.deps.api().detach(this.id)
      if (this.disposed || serial !== this.attachmentSerial) return
      this.invalidateImagePreviews()
      this.invalidateStoredImages()
    }
    this.state.attachment = foreground ? 'foreground' : 'watching'
  }

  async detach(): Promise<void> {
    if (this.disposed) return
    const serial = ++this.attachmentSerial
    this.cancelWindowLoads()
    await this.deps.api().detach(this.id)
    if (this.disposed || serial !== this.attachmentSerial) return
    this.finishDetach()
  }

  // Drops a subscription locally after a confirmed disconnect without sending a detach RPC.
  releaseAfterDisconnect(): void {
    if (this.disposed) return
    this.attachmentSerial++
    this.finishDetach()
  }

  private finishDetach(): void {
    this.cancelWindowLoads()
    this.state.pendingScrollSeq = undefined
    this.state.attachment = 'detached'
    this.suspendImagePreviews()
    this.clearCompactionStream()
    this.invalidateStoredImages()
    this.messageImages.clear()
    if (this.state.loaded) {
      this.transcript.settle()
      this.transcript.trimToTail(this.transcript.pageSize)
      if (this.transcript.needsFlush) {
        if (this.transcript.flush(performance.now())) {
          this.state.blocks = this.transcript.blocks
        }
        this.publish()
      }
    }
    this.removedBeforeFlush.clear()
    this.flushing.value = false
  }

  // The session list changed: keeps the status, name and the like fresh, also before the first attach.
  setInfo(info: SessionInfo): void {
    if (!this.state.loaded) {
      this.state.info = info
      return
    }
    this.applyEvent({ type: 'info', info })
  }

  applyEvent(event: SessionEvent): void {
    if (this.disposed || !this.state.loaded) return // before the snapshot: the snapshot already has it
    if (this.state.attachment === 'detached' && event.type !== 'info' && event.type !== 'closed') {
      return
    }
    if (event.type === 'compaction_stream') {
      this.applyCompactionStream(event)
      return
    }
    if (event.type === 'closed') {
      this.suspendImagePreviews()
      this.invalidateStoredImages()
      this.clearCompactionStream()
    } else if (event.type === 'info' && event.info.status.state === 'idle') {
      this.clearCompactionStream()
    } else if (
      event.type === 'message' &&
      event.message.source.kind === 'compaction' &&
      this.state.info?.status.state !== 'compacting'
    ) {
      this.clearCompactionStream()
    }
    if (event.type === 'reset') {
      this.invalidateImagePreviews()
      this.invalidateStoredImages()
      this.cancelWindowLoads()
      this.olderMeta = event.layout_metas ?? []
      this.messageImages.clear()
      this.recordMessageImages(event.messages)
      this.recordMessageImages(this.transcript.queued)
      this.clearCompactionStream()
    } else if (event.type === 'queue') {
      // Promotion sends `message` first. The next queue still revokes that message's
      // grants, but the transcript now owns its index, even at sequence zero.
      const next = new Map(event.messages.map((message) => [message.id, message]))
      for (const { id } of this.transcript.queued) {
        if (this.seqOf(id) !== undefined) {
          for (const imageId of this.messageImages.get(id) ?? []) this.invalidateImageId(imageId)
        } else {
          this.replaceStoredImages(id, next.get(id))
        }
        next.delete(id)
      }
      this.recordMessageImages([...next.values()])
    } else if (event.type === 'removed') {
      this.cancelWindowLoads()
      this.dropEvictedImages([event.message_id])
    }
    const now = performance.now()
    if (event.type === 'message' || event.type === 'part') this.applyReplacement(event, now)
    else this.transcript.apply(event, now)
    if (event.type === 'delta' && event.delta.type === 'text') {
      this.dropChangedPreviews(event.message_id, event.index)
    }
    this.publish()
  }

  // The connection came back: the history may have moved on without us.
  async resync(): Promise<void> {
    if (this.disposed || this.state.attachment === 'detached') return
    const serial = ++this.attachmentSerial
    const foreground = this.isReadonly ? false : this.state.attachment === 'foreground'
    const snapshot = await this.deps.api().attach(this.id, foreground, this.transcript.pageSize)
    if (this.disposed || serial !== this.attachmentSerial) return
    this.cancelWindowLoads()
    this.state.pendingScrollSeq = undefined
    this.state.attachment = foreground ? 'foreground' : 'watching'
    this.applySnapshot(snapshot)
  }

  // The backend stopped with this session open and has not loaded it again: the view shows what a
  // load makes of it, idle as the session list has it.
  markStopped(info: SessionInfo): void {
    this.recordMessageImages(this.transcript.queued)
    this.transcript.markStopped(performance.now())
    this.setInfo(info)
  }

  async send(text: string): Promise<void> {
    if (this.isReadonly) return
    this.transcript.clearError()
    this.publish()
    await this.deps.api().prompt(this.id, text)
  }

  // Loads the page of messages before the first one shown. A page that arrives after the
  // history was loaded again or jumped belongs to the old one and is dropped.
  async loadOlder(): Promise<void> {
    const before = this.transcript.oldestMessageId
    if (this.state.loadingOlder || this.state.jumping || !this.state.hasOlder || before === undefined) return
    const generation = this.state.generation
    const serial = this.windowSerial
    this.state.loadingOlder = true
    this.state.olderError = ''
    try {
      const page = await this.deps.api().messagesBefore(this.id, before, this.transcript.pageSize)
      if (generation !== this.state.generation || serial !== this.windowSerial) return
      this.recordMessageImages(page.messages)
      const startSeq = page.start_seq ?? Math.max(0, this.transcript.loadedStart - page.messages.length)
      const evicted = this.transcript.prependPage(page.messages, startSeq, page.more_before)
      this.dropEvictedImages(evicted)
      if (this.transcript.flush(performance.now())) {
        this.state.blocks = this.transcript.blocks
      }
      this.publish()
    } catch (error) {
      if (generation !== this.state.generation || serial !== this.windowSerial) return
      this.state.olderError = describeError(error)
    } finally {
      if (generation === this.state.generation && serial === this.windowSerial) {
        this.state.loadingOlder = false
      }
    }
  }

  // Loads the next page of messages after `loadedEnd`.
  async loadNewer(): Promise<{ trimmedCount: number }> {
    if (this.state.loadingNewer || this.state.jumping || !this.state.hasNewer) return { trimmedCount: 0 }
    const startSeq = this.transcript.loadedEnd
    const endSeq = Math.min(this.transcript.totalMessages, startSeq + this.transcript.pageSize)
    if (endSeq <= startSeq) return { trimmedCount: 0 }
    const generation = this.state.generation
    const serial = this.windowSerial
    this.state.loadingNewer = true
    this.state.newerError = ''
    try {
      const page = await this.deps.api().messagesRange(this.id, startSeq, endSeq, endSeq - startSeq)
      if (
        generation !== this.state.generation ||
        serial !== this.windowSerial ||
        this.transcript.loadedEnd !== startSeq
      ) {
        return { trimmedCount: 0 }
      }
      this.recordMessageImages(page.messages)
      const reachedEnd = page.messages.length === 0
      const { evictedIds, trimmedCount } = this.transcript.appendPage(
        page.messages,
        page.start_seq ?? startSeq,
        reachedEnd,
      )
      this.dropEvictedImages(evictedIds)
      if (this.transcript.flush(performance.now())) {
        this.state.blocks = this.transcript.blocks
      }
      this.publish()
      return { trimmedCount }
    } catch (error) {
      if (generation === this.state.generation && serial === this.windowSerial) {
        this.state.newerError = describeError(error)
      }
      return { trimmedCount: 0 }
    } finally {
      if (generation === this.state.generation && serial === this.windowSerial) {
        this.state.loadingNewer = false
      }
    }
  }

  // Replaces the active window around a 1-based message number, unless already loaded.
  async jumpToMessage(target1Based: number, stillWanted?: () => boolean): Promise<void> {
    if (stillWanted && !stillWanted()) return
    const total = this.transcript.totalMessages
    if (total <= 0) return
    const clamped1Based = Math.max(1, Math.min(Math.round(target1Based), total))
    const targetSeq = clamped1Based - 1
    if (targetSeq >= this.transcript.loadedStart && targetSeq < this.transcript.loadedEnd) return

    const pageSize = this.transcript.pageSize
    const half = Math.floor(pageSize / 2)
    let startSeq = Math.max(0, targetSeq - half)
    const endSeq = Math.min(total, startSeq + pageSize)
    if (endSeq === total) startSeq = Math.max(0, endSeq - pageSize)
    await this.replaceWithRange(startSeq, endSeq, total, targetSeq, stillWanted)
  }

  // Jumps directly to the newest page of messages.
  async jumpToLatest(): Promise<void> {
    if (this.disposed || this.state.attachment === 'detached' || !this.state.hasNewer) return
    const generation = this.state.generation
    const serial = ++this.windowSerial
    this.state.loadingOlder = false
    this.state.loadingNewer = false
    this.state.jumping = true
    this.state.olderError = ''
    this.state.newerError = ''
    this.state.pendingScrollSeq = undefined
    try {
      const foreground = this.isReadonly ? false : this.state.attachment === 'foreground'
      const snapshot = await this.deps.api().attach(this.id, foreground, this.transcript.pageSize)
      if (generation !== this.state.generation || serial !== this.windowSerial) return
      this.applySnapshot(snapshot)
    } catch (error) {
      if (generation === this.state.generation && serial === this.windowSerial) {
        this.state.newerError = describeError(error)
      }
    } finally {
      if (serial === this.windowSerial) this.state.jumping = false
    }
  }

  private async replaceWithRange(
    startSeq: number,
    endSeq: number,
    total: number,
    ensureSeq?: number,
    stillWanted?: () => boolean,
  ): Promise<void> {
    if (endSeq <= startSeq) return
    if (stillWanted && !stillWanted()) return
    const generation = this.state.generation
    const serial = ++this.windowSerial
    this.state.loadingOlder = false
    this.state.loadingNewer = false
    this.state.jumping = true
    this.state.olderError = ''
    this.state.newerError = ''
    try {
      let requestStart = startSeq
      let page = await this.deps.api().messagesRange(this.id, startSeq, endSeq, endSeq - startSeq)
      if (
        generation !== this.state.generation ||
        serial !== this.windowSerial ||
        (stillWanted && !stillWanted())
      ) {
        return
      }
      const actualStart = page.start_seq ?? startSeq
      if (
        ensureSeq !== undefined &&
        actualStart < ensureSeq &&
        (page.messages.length === 0 || actualStart + page.messages.length <= ensureSeq)
      ) {
        const retryEnd = Math.min(total, ensureSeq + this.transcript.pageSize)
        if (retryEnd > ensureSeq) {
          if (stillWanted && !stillWanted()) return
          requestStart = ensureSeq
          page = await this.deps.api().messagesRange(this.id, ensureSeq, retryEnd, this.transcript.pageSize)
          if (
            generation !== this.state.generation ||
            serial !== this.windowSerial ||
            (stillWanted && !stillWanted())
          ) {
            return
          }
        }
      }
      if (stillWanted && !stillWanted()) return
      this.invalidateImagePreviews()
      this.invalidateStoredImages()
      this.messageImages.clear()
      this.recordMessageImages(page.messages)
      this.recordMessageImages(this.transcript.queued)
      this.transcript.replaceRange(
        page.messages,
        page.start_seq ?? requestStart,
        Math.max(total, this.transcript.totalMessages),
      )
      this.showHistory()
    } catch (error) {
      if (stillWanted !== undefined) throw error
      if (generation === this.state.generation && serial === this.windowSerial) {
        this.deps.notify('error', describeError(error))
      }
    } finally {
      if (serial === this.windowSerial) this.state.jumping = false
    }
  }

  // Takes back the message (default: the last prompt) and everything after it.
  async undo(messageId = ''): Promise<void> {
    if (this.isReadonly) return
    this.cancelWindowLoads()
    const taken = await this.deps.api().undo(this.id, messageId === '' ? undefined : messageId)
    this.deps.draftRestored(this.id, taken.text, taken.images)
  }

  undoLast(): Promise<void> {
    return this.undo()
  }

  async copyMessage(messageId: string): Promise<void> {
    await navigator.clipboard.writeText(this.transcript.textOf(messageId))
  }

  // Returns false when there is no reply to copy.
  async copyLastReply(): Promise<boolean> {
    const text = this.transcript.lastReplyText()
    if (text === '') return false
    await navigator.clipboard.writeText(text)
    return true
  }

  // Reads a bound goal file fresh from disk. Never cached and allowed in observer mode.
  goalFile(messageId: string, callId: string, path: string): Promise<GoalFileContent> {
    return this.deps.api().getGoalFile(this.id, messageId, callId, path)
  }

  setPreviewImages(blockKey: string, entries: readonly ImageRef[]): void {
    if (!entries.length) {
      this.gallery.delete(blockKey)
      return
    }
    // Offscreen positions also need a revision if their binding is replaced before first load.
    for (const { id, preview } of entries) {
      if (id && preview) this.recordImage(preview.messageId, id)
    }
    this.gallery.set(blockKey, entries)
  }

  previewImages(blockKey: string): readonly ImageRef[] {
    return this.gallery.get(blockKey) ?? []
  }

  previewUrl(id: string): string | undefined {
    return this.previews.url(id)
  }

  previewError(id: string): string | undefined {
    return this.previews.error(id)
  }

  previewDecodeFailed(id: string, url: string, generation: number, allowAutoRetry = false): boolean {
    return generation === this.previewGeneration && this.previews.decodeFailed(id, url, allowAutoRetry)
  }

  markdownImageUrl(
    messageId: string,
    partIndex: number,
    src: string,
    retry = false,
    signal?: AbortSignal,
  ): Promise<string> {
    if (!this.previewsEnabled || !src || !this.transcript.previewText(messageId, partIndex)) {
      return Promise.reject(new RefError('Unavailable', 'preview_unbound'))
    }
    const id = markdownImageId(messageId, partIndex, src)
    this.recordImage(messageId, id)
    return this.imageUrl(id, retry, signal)
  }

  suspendImagePreviews(): void {
    this.state.imageSnapshotReady = false
    this.invalidateImagePreviews()
  }

  invalidateImagePreviews(): void {
    this.state.previewGeneration++
    this.gallery.clear()
    this.previews.clear()
    for (const [mid, ids] of this.messageImages) {
      for (const id of ids) {
        if (!id.startsWith(`${mid}:m`)) continue
        this.imageRevisions.delete(id)
        ids.delete(id)
      }
      if (!ids.size) this.messageImages.delete(mid)
    }
  }

  invalidateStoredImages(): void {
    this.state.imageGeneration++
    this.images.clear()
    this.removedBeforeFlush.clear()
    for (const id of this.imageRevisions.keys()) {
      if (!MARKDOWN_IMAGE_ID.test(id)) this.imageRevisions.delete(id)
    }
  }

  storedUrl(id: string): string | undefined {
    return this.images.url(id)
  }

  storedError(id: string): string | undefined {
    return this.images.error(id)
  }

  storedFailed(id: string, url: string, generation: number, allowAutoRetry = false): boolean {
    return generation === this.imageGeneration && this.images.decodeFailed(id, url, allowAutoRetry)
  }

  retainStoredImage(id: string, signal: AbortSignal): boolean {
    if (!this.storedImagesEnabled || !this.storedImageBound(id)) return false
    return this.images.retainViewer(id, signal)
  }

  retainPreviewImage(id: string, signal: AbortSignal): boolean {
    const match = MARKDOWN_IMAGE_ID.exec(id)
    if (!match) return false
    const mid = match[1]!
    const known = this.messageImages.get(mid)?.has(id)
    if (!known || !this.previewsEnabled || !this.transcript.previewText(mid, Number(match[2]))) {
      return false
    }
    return this.previews.retainViewer(id, signal)
  }

  async readImageForExport(id: string, url: string, signal: AbortSignal): Promise<Blob> {
    const abortReason = (): unknown => signal.reason ?? new DOMException('Aborted', 'AbortError')
    if (signal.aborted) throw abortReason()
    if (this.disposed || !url) throw new RefError('Image expired', 'preview_unbound')

    const match = MARKDOWN_IMAGE_ID.exec(id)
    const isPreview = match !== null
    const cache = isPreview ? this.previews : this.images
    const generation = isPreview ? this.previewGeneration : this.imageGeneration
    const revision = this.imageRevision(id)

    const isStillAuthorized = (): boolean => {
      if (this.disposed) return false
      if (this.imageRevision(id) !== revision) return false
      if (isPreview) {
        const mid = match[1]!
        const partIndex = Number(match[2])
        return (
          this.previewGeneration === generation &&
          this.previewsEnabled &&
          Boolean(this.messageImages.get(mid)?.has(id)) &&
          this.transcript.previewText(mid, partIndex) !== undefined
        )
      }
      return this.imageGeneration === generation && this.storedImagesEnabled && this.storedImageBound(id)
    }

    const viewer = new AbortController()
    const onAbort = () => viewer.abort(abortReason())
    signal.addEventListener('abort', onAbort, { once: true })
    try {
      const retained = isPreview
        ? this.retainPreviewImage(id, viewer.signal)
        : this.retainStoredImage(id, viewer.signal)
      if (!retained) throw new RefError('Image expired', 'preview_unbound')
      if (cache.url(id) !== url) throw new RefError('Image expired', 'preview_unbound')
      const blob = await cache.readOriginal(id, url, viewer.signal)
      if (signal.aborted) throw abortReason()
      if (!isStillAuthorized() || cache.url(id) !== url) {
        throw new RefError('Image expired', 'preview_unbound')
      }
      return blob
    } finally {
      signal.removeEventListener('abort', onAbort)
      viewer.abort()
    }
  }

  // New viewers always go through load, even if a mounted node still has a URL.
  imageUrl(imageId: string, retry = false, signal?: AbortSignal): Promise<string> {
    const match = MARKDOWN_IMAGE_ID.exec(imageId)
    if (match) {
      const mid = match[1]!
      const known = this.messageImages.get(mid)?.has(imageId)
      if (!known || !this.previewsEnabled || !this.transcript.previewText(mid, Number(match[2]))) {
        return Promise.reject(new RefError('Unavailable', 'preview_unbound'))
      }
      return this.previews.load(this.deps.api(), this.id, imageId, retry, signal)
    }
    if (!this.storedImagesEnabled || !this.storedImageBound(imageId)) {
      return Promise.reject(new RefError('Unavailable', 'preview_unbound'))
    }
    return this.images.load(this.deps.api(), this.id, imageId, retry, signal)
  }

  toggleReasoning(): void {
    this.state.thinkingExpanded = !this.state.thinkingExpanded
  }

  toggleDetails(): void {
    this.state.detailsExpanded = !this.state.detailsExpanded
  }

  async stop(): Promise<void> {
    if (this.isReadonly) return
    await this.deps.api().abort(this.id)
    this.transcript.settle() // what is on screen should match what the session has
    this.publish()
  }

  async retryNow(): Promise<boolean> {
    if (this.isReadonly) return false
    return this.deps.api().retryNow(this.id)
  }

  async runDelayedTool(callId?: string): Promise<boolean> {
    if (this.isReadonly) return false
    const targetCallId = callId ?? this.lastDelayedCallId
    return this.deps.api().runToolNow(this.id, targetCallId)
  }

  // The request leaves at once, so a second key press cannot answer it twice; it comes back
  // when the answer was not sent.
  async answerPermission(callId: string, allow: boolean, always: boolean): Promise<void> {
    if (this.isReadonly) return
    const request = this.transcript.resolvePermission(callId)
    if (!request) return
    this.publish()
    try {
      await this.deps.api().permissionReply(this.id, callId, allow, always)
    } catch (error) {
      if (isNoPendingPermission(error)) return
      this.transcript.apply({ type: 'permission', request }, performance.now())
      this.publish()
      throw error
    }
  }

  // `answers` has one list per question; null dismisses them. The card stays, locked, until
  // the backend reports the question resolved. A question that is gone by then (answered in
  // another window) is dropped without a word; a refused answer unlocks the card and throws.
  async answerQuestion(callId: string, answers: string[][] | null): Promise<void> {
    if (this.isReadonly || this.isSendingAnswer(callId)) return
    this.state.sendingAnswers = [...this.state.sendingAnswers, callId]
    try {
      await this.deps.api().questionReply(this.id, callId, answers)
    } catch (error) {
      this.state.sendingAnswers = this.state.sendingAnswers.filter((id) => id !== callId)
      if (!isNoPendingQuestion(error)) throw error
      this.transcript.resolveQuestion(callId)
      this.publish()
    }
  }

  dispose(): void {
    this.disposed = true
    this.attachmentSerial++
    this.cancelWindowLoads()
    this.state.attachment = 'detached'
    this.suspendImagePreviews()
    this.clearCompactionStream()
    this.state.pendingScrollSeq = undefined
    this.olderMeta = []
    this.invalidateStoredImages()
    this.messageImages.clear()
    this.removedBeforeFlush.clear()
    this.transcript.settle()
    this.flushing.value = false
    this.scope.stop()
  }

  private cancelWindowLoads(): void {
    this.windowSerial++
    this.state.loadingOlder = false
    this.state.loadingNewer = false
    this.state.jumping = false
  }

  private recordMessageImages(messages: readonly Message[]): void {
    for (const message of messages) {
      for (const part of message.parts) this.recordPartImages(message.id, part)
      for (const image of message.goal_context?.images ?? []) {
        if (image.id) this.recordImage(message.id, image.id)
      }
    }
  }

  private recordPartImages(messageId: string, part: Part): void {
    if (part.type === 'image' && part.id) this.recordImage(messageId, part.id)
    if (part.type === 'tool') {
      for (const image of part.images ?? []) {
        if (image.id) this.recordImage(messageId, image.id)
      }
    }
  }

  private recordImage(messageId: string, id: string): void {
    let set = this.messageImages.get(messageId)
    if (!set) {
      set = shallowReactive(new Set<string>())
      this.messageImages.set(messageId, set)
    }
    set.add(id)
    if (this.removedBeforeFlush.delete(id)) this.invalidateImageId(id)
  }

  // Only a binding replacement (not cache eviction, expiry or retry) wakes existing viewers.
  private invalidateImageId(imageId: string): void {
    const cache = MARKDOWN_IMAGE_ID.test(imageId) ? this.previews : this.images
    cache.drop(imageId)
    this.imageRevisions.set(imageId, ++this.imageSerial)
  }

  private applyReplacement(event: Extract<SessionEvent, { type: 'message' | 'part' }>, now: number): void {
    const mid = event.type === 'message' ? event.message.id : event.message_id
    const index = event.type === 'part' ? event.index : undefined
    const hasExisting = this.messageImages.has(mid)
    // Transcript mutates parts in place. Only text that survives at the same index
    // and is previewable on both sides can keep its gallery positions.
    const previous = new Map<number, string>()
    if (hasExisting) {
      const remember = (part: Part, i: number) => {
        if (part.type !== 'text') return
        const text = this.transcript.previewText(mid, i)
        if (text !== undefined) previous.set(i, text)
      }
      if (event.type === 'part') remember(event.part, event.index)
      else event.message.parts.forEach(remember)
    }
    this.transcript.apply(event, now)
    if (hasExisting) this.dropPreviewMessage(mid, index, previous)
    const replacement = event.type === 'message' ? event.message : event.part
    if (hasExisting || replacementHasStoredImages(replacement)) {
      this.replaceStoredImages(mid, this.seqOf(mid) !== undefined ? replacement : undefined, index)
    }
  }

  private replaceStoredImages(messageId: string, replacement?: Message | Part, index?: number): void {
    const ids = this.messageImages.get(messageId)
    const previous: string[] = []
    if (ids) {
      const prefix = index === undefined ? undefined : `${messageId}:${index}:`
      for (const id of ids) {
        if (id.startsWith(`${messageId}:m`) || (prefix && !id.startsWith(prefix))) continue
        previous.push(id)
        ids.delete(id)
      }
    }
    // Re-index the new stubs first: only surviving IDs need a revision to wake a reused block.
    if (replacement) {
      if ('parts' in replacement) this.recordMessageImages([replacement])
      else this.recordPartImages(messageId, replacement)
    }
    let published: boolean | undefined
    for (const id of previous) {
      if (ids?.has(id)) this.invalidateImageId(id)
      else {
        this.images.drop(id)
        this.imageRevisions.delete(id)
        // A remove and reinsert before the next frame can reuse the very same block.
        published ??=
          this.seqOf(messageId) !== undefined && this.blocks.some((block) => block.messageId === messageId)
        if (published) this.removedBeforeFlush.add(id)
      }
    }
    if (ids?.size === 0) this.messageImages.delete(messageId)
  }

  private dropChangedPreviews(messageId: string, index: number): void {
    const ids = this.messageImages.get(messageId)
    if (!ids) return
    const prefix = `${messageId}:m${index}:`
    let hasPreview = false
    for (const id of ids) {
      if (id.startsWith(prefix)) {
        hasPreview = true
        break
      }
    }
    if (!hasPreview) return
    for (const block of this.blocks) {
      if (block.messageId !== messageId || block.kind !== 'markdown' || !block.previewReady) continue
      if (index !== block.partIndex) continue
      if (block.partText !== this.transcript.previewText(messageId, index)) {
        this.dropPreviewMessage(messageId, index)
        return
      }
    }
  }

  private dropPreviewMessage(messageId: string, part?: number, previous?: Map<number, string>): void {
    const keep = (index: number) =>
      previous?.has(index) && previous.get(index) === this.transcript.previewText(messageId, index)
    const prefix = part === undefined ? `${messageId}:m` : `${messageId}:m${part}:`
    const ids = this.messageImages.get(messageId)
    if (ids) {
      for (const id of ids) {
        if (!id.startsWith(prefix)) continue
        const match = MARKDOWN_IMAGE_ID.exec(id)
        if (match && keep(Number(match[2]))) {
          this.invalidateImageId(id)
          continue
        }
        this.previews.drop(id)
        this.imageRevisions.delete(id)
        ids.delete(id)
      }
      if (!ids.size) this.messageImages.delete(messageId)
    }
    for (const [key, entries] of this.gallery) {
      const preview = entries[0]?.preview
      if (!preview || preview.messageId !== messageId) continue
      if (part !== undefined && preview.partIndex !== part) continue
      if (!keep(preview.partIndex)) this.gallery.delete(key)
    }
  }

  private dropEvictedImages(evictedMessageIds: readonly string[]): void {
    for (const messageId of evictedMessageIds) {
      this.dropPreviewMessage(messageId)
      this.replaceStoredImages(messageId)
    }
  }

  private newTranscript(): Transcript {
    const transcript = new Transcript({ reportError: (message) => this.deps.notify('error', message) })
    transcript.setWindowSize(this.windowSize)
    return transcript
  }

  private applySnapshot(snapshot: SessionSnapshot): void {
    this.olderMeta = snapshot.layout_metas ?? []
    this.invalidateImagePreviews()
    this.invalidateStoredImages()
    this.messageImages.clear()
    this.clearCompactionStream()
    this.recordMessageImages(snapshot.messages)
    this.recordMessageImages(snapshot.queued)
    this.transcript.load(snapshot)
    this.state.imageSnapshotReady = this.attachment !== 'detached'
    this.showHistory()
  }

  private showHistory(): void {
    this.transcript.flush(performance.now())
    this.state.blocks = this.transcript.blocks
    this.state.generation++
    this.state.loadingOlder = false
    this.state.loadingNewer = false
    this.state.jumping = false
    this.state.olderError = ''
    this.state.newerError = ''
    this.publish()
  }

  private forgetAnsweredQuestions(): void {
    const pending = new Set(this.state.questions.map((request) => request.call_id))
    for (const callId of this.forms.keys()) if (!pending.has(callId)) this.forms.delete(callId)
    const sending = this.state.sendingAnswers.filter((callId) => pending.has(callId))
    if (sending.length !== this.state.sendingAnswers.length) this.state.sendingAnswers = sending
  }

  private publish(): void {
    const next = this.transcript.info
    const changed = this.info?.cwd !== next?.cwd || this.info?.agent !== next?.agent
    if (changed || this.info?.live !== next?.live) {
      this.invalidateImagePreviews()
      this.invalidateStoredImages()
    }
    this.state.info = this.transcript.info
    this.state.loadedStart = this.transcript.loadedStart
    this.state.loadedEnd = this.transcript.loadedEnd
    this.state.totalMessages = this.transcript.totalMessages
    this.state.hasOlder = this.transcript.hasOlder
    this.state.hasNewer = this.transcript.hasNewer
    this.state.lastToolDelayed = this.transcript.lastToolDelayed
    this.state.lastDelayedCallId = this.transcript.lastDelayedCallId
    this.state.permissions = [...this.transcript.permissions.values()]
    this.state.questions = [...this.transcript.questions.values()]
    this.forgetAnsweredQuestions()
    this.state.queued = this.transcript.queued
    const active = !this.disposed && this.state.attachment !== 'detached'
    this.flushing.value = active && this.transcript.needsFlush
  }

  private applyCompactionStream(event: Extract<SessionEvent, { type: 'compaction_stream' }>): void {
    if (event.done) {
      this.clearCompactionStream()
      return
    }
    const prev = this.state.compactionStream
    const base = event.reset
      ? {
          active: true,
          text: '',
          reasoning: '',
          model: event.model ?? '',
          note: event.note ?? '',
        }
      : {
          active: true,
          text: prev.text,
          reasoning: prev.reasoning,
          model: event.model !== undefined ? (event.model ?? '') : prev.model,
          note: event.note !== undefined ? (event.note ?? '') : prev.note,
        }
    this.state.compactionStream = {
      active: base.active,
      text: event.text_delta ? base.text + event.text_delta : base.text,
      reasoning: event.reasoning_delta ? base.reasoning + event.reasoning_delta : base.reasoning,
      model: base.model,
      note: base.note,
    }
  }

  private clearCompactionStream(): void {
    const cur = this.state.compactionStream
    if (!cur.active && !cur.text && !cur.reasoning && !cur.model && !cur.note) return
    this.state.compactionStream = emptyCompactionStream()
  }

  private async probeOlderMetaForTool(
    toolMatch: NonNullable<SessionJumpTarget['toolMatch']>,
    stillWanted?: () => boolean,
  ): Promise<number | undefined> {
    const api = this.deps.api()
    const toolNames = toolMatch.kind === 'peer_msg' ? PEER_MSG_TOOLS : SPAWN_CHILD_TOOLS
    const candidates: number[] = []
    for (let i = this.olderMeta.length - 1; i >= 0; i--) {
      const meta = this.olderMeta[i]!
      if (meta.seq >= this.transcript.loadedStart && meta.seq < this.transcript.loadedEnd) continue
      if (meta.role !== 'assistant') continue
      if (
        meta.parts.some((part) => part.kind === 'tool' && part.tool != null && toolNames.includes(part.tool))
      ) {
        candidates.push(meta.seq)
      }
    }
    if (candidates.length === 0) return undefined
    const generation = this.state.generation
    const pageSize = this.transcript.pageSize
    const covered: Array<{ start: number; end: number }> = []
    const probedExact = new Set<number>()
    let requests = 0
    for (const candidateSeq of candidates) {
      if (
        requests >= MAX_RESOLVE_REQUESTS ||
        generation !== this.state.generation ||
        (stillWanted && !stillWanted())
      ) {
        break
      }
      if (covered.some((range) => candidateSeq >= range.start && candidateSeq < range.end)) continue
      const endSeq = Math.max(1, candidateSeq + 1)
      const startSeq = Math.max(0, endSeq - pageSize)
      requests += 1
      const page = await api.messagesRange(this.id, startSeq, endSeq, endSeq - startSeq)
      if (generation !== this.state.generation || (stillWanted && !stillWanted())) return undefined
      const actualStart = page.start_seq ?? startSeq
      const actualEnd = actualStart + page.messages.length
      if (page.messages.length > 0) covered.push({ start: actualStart, end: actualEnd })
      for (let i = page.messages.length - 1; i >= 0; i--) {
        if (matchesToolTarget(page.messages[i]!, toolMatch)) return actualStart + i
      }
      if (
        candidateSeq >= actualEnd &&
        requests < MAX_RESOLVE_REQUESTS &&
        !probedExact.has(candidateSeq) &&
        (!stillWanted || stillWanted())
      ) {
        probedExact.add(candidateSeq)
        requests += 1
        const exactPage = await api.messagesRange(this.id, candidateSeq, candidateSeq + 1, 1)
        if (generation !== this.state.generation || (stillWanted && !stillWanted())) return undefined
        const exactStart = exactPage.start_seq ?? candidateSeq
        for (let i = exactPage.messages.length - 1; i >= 0; i--) {
          if (matchesToolTarget(exactPage.messages[i]!, toolMatch)) return exactStart + i
        }
      }
    }
    return undefined
  }

  private async scanBackwardForSeq(
    predicate: (message: Message) => boolean,
    stillWanted?: () => boolean,
  ): Promise<number | undefined> {
    const api = this.deps.api()
    const generation = this.state.generation
    const pageSize = this.transcript.pageSize
    let cursor = this.transcript.loadedStart
    let requests = 0
    while (
      cursor > 0 &&
      requests < MAX_RESOLVE_REQUESTS &&
      generation === this.state.generation &&
      (!stillWanted || stillWanted())
    ) {
      const startSeq = Math.max(0, cursor - pageSize)
      requests += 1
      const page = await api.messagesRange(this.id, startSeq, cursor, cursor - startSeq)
      if (generation !== this.state.generation || (stillWanted && !stillWanted())) return undefined
      if (page.messages.length === 0) break
      const actualStart = page.start_seq ?? startSeq
      for (let i = page.messages.length - 1; i >= 0; i--) {
        if (predicate(page.messages[i]!)) return actualStart + i
      }
      if (actualStart >= cursor) break
      cursor = actualStart
    }
    return undefined
  }
}
