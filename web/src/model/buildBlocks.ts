// Message -> blocks.
//
//   user message          -> one user block
//   assistant message     -> per part: text -> markdown / code blocks (cut at code fences)
//                                      reasoning -> reasoning block, tool -> tool block
//                            then the message's error, if it ended in one
//   compaction message    -> one compaction block
//   instructions message  -> one instructions block (no meta row)
//   every other message   -> ends with a meta block

import type { Message, ModelRef, PermissionRequest, QuestionRequest } from '../proto/generated'
import { isFinalToolState } from './blocks.ts'
import type {
  Block,
  CompactionBlock,
  GoalContextView,
  ImageRef,
  InstructionsBlock,
  MetaBlock,
  ToolBlock,
  UserBlock,
  UserSource,
} from './blocks.ts'
import { FenceSplitter } from './fenceSplitter.ts'
import type { PartView } from './partView.ts'
import { partialPurpose } from './toolArgs.ts'

export interface MessageEntry {
  message: Message
  views: Map<number, PartView> // text and reasoning parts, by part index
}

export interface BuildContext {
  sessionBusy: boolean
  hasOlderRows: boolean // messages exist above the first loaded one
  isFirst: boolean // the first loaded message
  stale: boolean // before the last compaction
  lastCompaction: boolean // this is the last compaction message
  isPacing(partIndex: number): boolean // the pacer still holds text of that part
  permissions: ReadonlyMap<string, PermissionRequest>
  questions: ReadonlyMap<string, QuestionRequest>
}

const INTERRUPTED = 'aborted' // the error text of a turn the user interrupted; not shown as an error
const TURN_OPENING_SOURCES: UserSource[] = ['human', 'peer', 'spawn']

export function messageText(message: Message): string {
  return message.parts.flatMap((part) => (part.type === 'text' ? [part.text] : [])).join('\n\n')
}

function imageRef(image: {
  name?: string | null
  mime: string
  id?: string | null
  size?: number | null
}): ImageRef {
  return { id: image.id ?? null, name: image.name ?? null, mime: image.mime, size: image.size ?? null }
}

function goalContextView(message: Message): GoalContextView | undefined {
  const goal = message.goal_context
  if (!goal) return undefined
  const text = goal.text
  const images = (goal.images ?? []).map(imageRef)
  if (text === '' && images.length === 0) return undefined
  return { text, images }
}

type NonInstructionSource = Exclude<Message['source'], { kind: 'instructions' }>

function userBlock(message: Message, source: NonInstructionSource, context: BuildContext): UserBlock {
  const text = messageText(message)
  const kind = source.kind
  const senderId = source.kind === 'peer' || source.kind === 'spawn' ? source.from_id : undefined
  const senderName = source.kind === 'peer' || source.kind === 'spawn' ? source.from_name : undefined
  const peerMessageId = source.kind === 'peer' ? source.msg_id || undefined : undefined
  const isOldestRow = context.isFirst && !context.hasOlderRows
  const startsTurn = TURN_OPENING_SOURCES.includes(kind) && !isOldestRow
  return {
    kind: 'user',
    key: `${message.id}:user`,
    messageId: message.id,
    streaming: false,
    stale: context.stale,
    text,
    source: kind,
    senderId,
    senderName,
    peerMessageId,
    opensTurn: startsTurn,
    time: message.time,
    copyable: text !== '',
    images: message.parts.flatMap((part) => (part.type === 'image' ? [imageRef(part)] : [])),
    goalContext: goalContextView(message),
  }
}

// Match one outer summary_text envelope. Keep only offsets into the original copy text.
function compactionDisplayBounds(raw: string): {
  start: number
  end: number
  skipStart: number
  skipEnd: number
} {
  const header = '[Context compacted. Summary of the conversation so far:]'
  const footer = '[Continue from here.]'
  const todo = '[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]'
  const full = { start: 0, end: raw.length, skipStart: raw.length, skipEnd: raw.length }
  if (!raw.startsWith(header) || !raw.endsWith(footer)) return full

  function gapAfter(text: string, pos: number): number {
    if (text.startsWith('\r\n\r\n', pos)) return 4
    return text.startsWith('\n\n', pos) ? 2 : 0
  }

  function gapBefore(text: string, pos: number): number {
    if (text.endsWith('\r\n\r\n', pos)) return 4
    return text.endsWith('\n\n', pos) && !text.endsWith('\r\n\n', pos) ? 2 : 0
  }

  const leading = gapAfter(raw, header.length)
  const trailing = gapBefore(raw, raw.length - footer.length)
  const start = header.length + leading
  const end = raw.length - footer.length - trailing
  if (!leading || !trailing || start >= end) return full

  const body = raw.slice(start, end)
  const hasContent = /\P{White_Space}/u
  if (!hasContent.test(body)) return full
  const unwrapped = { start, end, skipStart: end, skipEnd: end }

  // Only the last standalone heading counts. Ignore mentions within task descriptions.
  let heading = -1
  let itemsStart = -1
  for (let pos = body.indexOf(todo); pos >= 0; pos = body.indexOf(todo, pos + todo.length)) {
    const after = pos + todo.length
    const gap = gapAfter(body, after)
    if (gap && (pos === 0 || gapBefore(body, pos))) {
      heading = pos
      itemsStart = after + gap
    }
  }
  if (heading < 0) return unwrapped
  const summary = body.slice(0, heading)
  if (!hasContent.test(summary)) return full

  // Unknown markers, blank lines and unmarked continuations keep the entire snapshot.
  for (const line of body.slice(itemsStart).split(/\r?\n/)) {
    if (!/^- \[[ ~x-]\] /.test(line) || line.includes('\r') || !hasContent.test(line.slice(6))) {
      return unwrapped
    }
  }

  if (summary.includes('```') || summary.includes('~~~')) {
    // Include the gap before the heading so feed sees the last complete line.
    let inCode = false
    for (const event of new FenceSplitter().feed(summary)) {
      if (event.type === 'codeOpened') inCode = true
      if (event.type === 'codeClosed') inCode = false
    }
    if (inCode) return unwrapped
  }
  return { start, end, skipStart: start + heading, skipEnd: start + itemsStart }
}

function compactionBlock(message: Message, context: BuildContext): CompactionBlock {
  const text = messageText(message)
  const { start, end, skipStart, skipEnd } = compactionDisplayBounds(text)
  return {
    kind: 'compaction',
    key: `${message.id}:compaction`,
    messageId: message.id,
    streaming: false,
    stale: context.stale,
    text,
    get displayText(): string {
      if (start === 0) return text
      if (skipStart === end) return text.slice(start, end)
      return text.slice(start, skipStart) + text.slice(skipEnd, end)
    },
    time: message.time,
    last: context.lastCompaction,
    goalContext: goalContextView(message),
  }
}

function instructionsBlock(message: Message, paths: string[], context: BuildContext): InstructionsBlock {
  return {
    kind: 'instructions',
    key: `${message.id}:instructions`,
    messageId: message.id,
    streaming: false,
    stale: context.stale,
    paths: [...paths],
    text: messageText(message),
    time: message.time,
  }
}

function formatModelRef(ref: ModelRef): string {
  if (!ref.model) return ''
  return ref.provider ? `${ref.provider}/${ref.model}` : ref.model
}

function metaBlock(
  message: Message,
  source: NonInstructionSource,
  context: BuildContext,
  open: boolean,
): MetaBlock {
  const { usage } = message
  return {
    kind: 'meta',
    key: `${message.id}:meta`,
    messageId: message.id,
    streaming: open,
    stale: context.stale,
    role: message.role,
    source: source.kind,
    time: message.time,
    timeEnd: message.time_end,
    agent: message.agent,
    model: (message.model && formatModelRef(message.model)) || null,
    variant: message.model?.variant ?? null,
    tokensIn: usage ? usage.input + usage.cache_read + usage.cache_write : 0,
    tokensOut: usage?.output ?? 0,
    interrupted: isInterrupted(message),
    failed: message.error !== null && !isInterrupted(message),
    canUndo: message.role === 'user' && source.kind === 'human',
    copyable: messageText(message) !== '',
  }
}

function isInterrupted(message: Message): boolean {
  return message.error?.toLowerCase() === INTERRUPTED
}

type BlockBase = { messageId: string; stale: boolean }
type ToolPart = Extract<Message['parts'][number], { type: 'tool' }>

function toolBlock(part: ToolPart, key: string, base: BlockBase, context: BuildContext): ToolBlock {
  return {
    ...base,
    kind: 'tool',
    key,
    streaming: !isFinalToolState(part.state),
    callId: part.call_id,
    name: part.name,
    purpose: part.purpose || partialPurpose(part.raw_input) || '',
    state: part.state,
    input: part.input,
    rawInput: part.raw_input,
    output: part.output,
    meta: part.meta ?? null,
    time: part.time,
    timeEnd: part.time_end,
    runAt: part.run_at ?? null,
    permission: context.permissions.get(part.call_id),
    question: context.questions.get(part.call_id),
    images: (part.images ?? []).map(imageRef),
  }
}

function segmentBlocks(
  view: PartView,
  key: string,
  streaming: boolean,
  base: BlockBase,
  partIndex: number,
  previewReady: boolean,
): Block[] {
  const partText = previewReady ? view.shown : undefined
  const previewContext = partText?.includes('![') ? {} : undefined
  return view.segments.map((segment, segmentIndex) => {
    const isLast = segmentIndex === view.segments.length - 1
    const segmentBase = {
      ...base,
      key: `${key}:${segmentIndex}`,
      streaming: streaming && isLast && !segment.closed,
      text: segment.text,
    }
    if (segment.kind === 'code') {
      return {
        ...segmentBase,
        kind: 'code',
        language: segment.language,
        fenceClosed: segment.closed === true,
      }
    }
    if (segment.kind === 'math') return { ...segmentBase, kind: 'math' }
    return { ...segmentBase, kind: 'markdown', partIndex, previewReady, partText, previewContext }
  })
}

function assistantBlocks(entry: MessageEntry, context: BuildContext): Block[] {
  const { message } = entry
  const open = message.time_end === null && message.error === null && context.sessionBusy
  const lastIndex = message.parts.length - 1
  const blocks: Block[] = []

  message.parts.forEach((part, index) => {
    const streaming = context.isPacing(index) || (open && index === lastIndex)
    const base = { messageId: message.id, stale: context.stale }
    const key = `${message.id}:${index}`

    if (part.type === 'tool') {
      blocks.push(toolBlock(part, key, base, context))
      return
    }

    const view = entry.views.get(index)
    if (!view) return // an image: not shown yet
    if (!streaming) view.finish()

    if (part.type === 'reasoning') {
      if (view.shown !== '') blocks.push({ ...base, kind: 'reasoning', key, streaming, text: view.shown })
      return
    }

    const previewReady = message.time_end !== null && message.error === null && !streaming
    blocks.push(...segmentBlocks(view, key, streaming, base, index, previewReady))
  })

  const pacing = message.parts.some((_, index) => context.isPacing(index))
  const failed = message.error !== null && !isInterrupted(message)
  if (failed && !pacing) {
    blocks.push({
      kind: 'error',
      key: `${message.id}:error`,
      messageId: message.id,
      streaming: false,
      stale: context.stale,
      text: message.error!,
    })
  }
  blocks.push(metaBlock(message, { kind: 'human' }, context, open || pacing))
  return blocks
}

export function buildBlocks(entry: MessageEntry, context: BuildContext): Block[] {
  const { message } = entry
  if (message.role === 'assistant') return assistantBlocks(entry, context)
  if (message.source.kind === 'compaction') return [compactionBlock(message, context)]
  if (message.source.kind === 'instructions') {
    return [instructionsBlock(message, message.source.paths, context)]
  }
  if (message.source.kind === 'peer' || message.source.kind === 'spawn') {
    return [userBlock(message, message.source, context)]
  }
  return [userBlock(message, message.source, context), metaBlock(message, message.source, context, false)]
}
