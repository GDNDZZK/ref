// What a tool card shows, read out of the call: the one-line detail, the icon and the structured
// body of each tool. The formats are the ones crates/tools write; anything that does not parse
// falls back to plain output.

import type { IconKey } from '../icons/generated/icons.ts'
import type { JsonValue, Todo, TodoStatus } from '../proto/generated'
import { truncateColumns } from './columns.ts'
import { oneLine } from './oneLine.ts'

const DETAIL_ARG_MAX_COLUMNS = 40
const DETAIL_ARG_MAX_COUNT = 3

const SEND_MESSAGE = 'send_message'
const MESSAGE_STATUS = 'message_status'
const CREATE_SESSION = 'create_session'
const RESUME_SESSION = 'resume_session'
const READ_SESSION = 'read_session'
const CLOSE_SESSION = 'close_session'
const CONTEXT_WINDOW = 'context_window'

export const SESSION_DETAIL_TOOLS: ReadonlySet<string> = new Set([
  SEND_MESSAGE,
  CREATE_SESSION,
  READ_SESSION,
  CLOSE_SESSION,
  RESUME_SESSION,
  CONTEXT_WINDOW,
])
const DIRECTORY_PREFIX = 'Directory '
const NO_FILES_FOUND = 'No files found'
const KNOWN_TODO_STATUSES: TodoStatus[] = ['in_progress', 'completed', 'cancelled']

const TOOL_ICONS: Record<string, IconKey> = {
  read: 'file-text-16',
  edit: 'pencil-16',
  write: 'file-plus-16',
  delete: 'trash-16',
  bash: 'terminal-16',
  grep: 'search-16',
  find: 'folder-search-16',
  webfetch: 'globe-16',
  todo: 'todo-16',
  [CREATE_SESSION]: 'chat-plus-16',
  [RESUME_SESSION]: 'chat-plus-16',
  [SEND_MESSAGE]: 'chat-send-16',
  [MESSAGE_STATUS]: 'chat-send-16',
  list_sessions: 'chat-list-16',
  [CLOSE_SESSION]: 'chat-x-16',
  [READ_SESSION]: 'chat-16',
}

export function toolIcon(name: string): IconKey {
  if (Object.hasOwn(TOOL_ICONS, name)) return TOOL_ICONS[name]!
  return name.includes('_') ? 'mcp-16' : 'tool-16'
}

function asObject(value: JsonValue | null | undefined): Record<string, JsonValue> | undefined {
  return value !== null && typeof value === 'object' && !Array.isArray(value) ? value : undefined
}

export function stringArg(input: JsonValue | null | undefined, key: string): string | undefined {
  const value = asObject(input)?.[key]
  return typeof value === 'string' ? value : undefined
}

export function numberArg(input: JsonValue | null | undefined, key: string): number | undefined {
  const value = asObject(input)?.[key]
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined
}

export function booleanArg(input: JsonValue | null | undefined, key: string): boolean | undefined {
  const value = asObject(input)?.[key]
  return typeof value === 'boolean' ? value : undefined
}

export interface GrepFilters {
  pattern: string
  path?: string
  glob?: string
  literal: boolean
  ignoreCase: boolean
  context: number
  limit?: number
}

export interface FindFilters {
  pattern?: string
  path?: string
  type?: string
  limit?: number
}

function positiveIntArg(input: JsonValue | null | undefined, key: string): number | undefined {
  const raw = numberArg(input, key)
  const floored = raw !== undefined ? Math.floor(raw) : undefined
  return floored !== undefined && floored > 0 ? floored : undefined
}

function nonNegativeIntArg(input: JsonValue | null | undefined, key: string): number | undefined {
  const value = asObject(input)?.[key]
  if (typeof value === 'number') {
    return Number.isInteger(value) && value >= 0 ? value : undefined
  }
  if (typeof value === 'string') {
    const trimmed = value.trim()
    if (!/^\d+$/.test(trimmed)) return undefined
    const parsed = Number(trimmed)
    return Number.isFinite(parsed) ? parsed : undefined
  }
  return undefined
}

export function parseGrepFilters(input: JsonValue | null | undefined): GrepFilters | undefined {
  const pattern = stringArg(input, 'pattern')
  if (pattern === undefined) return undefined
  const path = stringArg(input, 'path')?.trim() || undefined
  const glob = stringArg(input, 'glob')?.trim() || undefined
  const literal = booleanArg(input, 'literal') === true
  const ignoreCase = booleanArg(input, 'ignore_case') === true
  const rawContext = numberArg(input, 'context')
  const context = rawContext !== undefined && rawContext > 0 ? Math.floor(rawContext) : 0
  const limit = positiveIntArg(input, 'limit')
  return {
    pattern,
    ...(path !== undefined ? { path } : {}),
    ...(glob !== undefined ? { glob } : {}),
    literal,
    ignoreCase,
    context,
    ...(limit !== undefined ? { limit } : {}),
  }
}

export function parseFindFilters(input: JsonValue | null | undefined): FindFilters | undefined {
  const pattern = stringArg(input, 'pattern')?.trim() || undefined
  const path = stringArg(input, 'path')?.trim() || undefined
  const type = stringArg(input, 'type')?.trim().toLowerCase() || undefined
  const limit = positiveIntArg(input, 'limit')
  if (pattern === undefined && path === undefined && type === undefined && limit === undefined) {
    return undefined
  }
  return {
    ...(pattern !== undefined ? { pattern } : {}),
    ...(path !== undefined ? { path } : {}),
    ...(type !== undefined ? { type } : {}),
    ...(limit !== undefined ? { limit } : {}),
  }
}

export const DEFAULT_BASH_TIMEOUT_SECS = 120
export const MAX_BASH_TIMEOUT_SECS = 3600

export interface BashOptions {
  timeout?: number
  cwd?: string
}

export function parseBashOptions(input: JsonValue | null | undefined, active: boolean): BashOptions {
  const rawTimeout = nonNegativeIntArg(input, 'timeout')
  let timeout: number | undefined
  if (rawTimeout !== undefined) {
    timeout = Math.min(rawTimeout, MAX_BASH_TIMEOUT_SECS)
  } else if (active) {
    timeout = DEFAULT_BASH_TIMEOUT_SECS
  }
  const cwd = stringArg(input, 'cwd')?.trim() || undefined
  return {
    ...(timeout !== undefined ? { timeout } : {}),
    ...(cwd !== undefined ? { cwd } : {}),
  }
}
function firstLine(text: string): string {
  return text.split('\n')[0] ?? ''
}

export function parseTodos(input: JsonValue | null | undefined): Todo[] {
  const items = asObject(input)?.todos
  if (!Array.isArray(items)) return []
  return items.flatMap((item) => {
    const content = stringArg(item, 'content')?.trim()
    if (!content) return []
    const status = stringArg(item, 'status')
    return [{ content, status: KNOWN_TODO_STATUSES.find((candidate) => candidate === status) ?? 'pending' }]
  })
}

// The one line after the title: command, path, pattern, url, recipient, progress.
export function toolDetail(name: string, input: JsonValue | null | undefined): string {
  const detail = detailOf(name, input, (key) => stringArg(input, key))
  return detail === undefined ? genericDetail(input) : oneLine(detail)
}

function detailOf(
  name: string,
  input: JsonValue | null | undefined,
  arg: (key: string) => string | undefined,
): string | undefined {
  switch (name) {
    case 'bash': {
      const command = arg('command')
      return command === undefined ? undefined : `$ ${firstLine(command)}`
    }
    case 'read':
    case 'write':
    case 'delete':
      return arg('path')
    case 'edit': {
      const edits = asObject(input)?.edits
      const count = Array.isArray(edits) ? edits.length : 0
      const path = arg('path')
      return path !== undefined && count > 1 ? `${path} (${count} edits)` : path
    }
    case 'grep':
      return arg('pattern')
    case 'find':
      return arg('pattern') ?? arg('path')
    case 'webfetch': {
      const url = arg('url')
      const format = arg('format')
      return url !== undefined && format !== undefined && format !== 'markdown' ? `${url} (${format})` : url
    }
    case SEND_MESSAGE:
      return arg('to') === undefined ? undefined : `→ ${arg('to')}`
    case CREATE_SESSION:
      return arg('name') === undefined ? undefined : `${arg('name')} (${arg('agent') ?? ''})`
    case READ_SESSION:
    case CLOSE_SESSION:
    case RESUME_SESSION:
    case CONTEXT_WINDOW:
      return arg('session')
    case 'todo': {
      const todos = parseTodos(input)
      if (todos.length === 0) return undefined
      return `${todos.filter((todo) => todo.status === 'completed').length}/${todos.length} done`
    }
    default:
      return undefined
  }
}

// `key=value` of the first few plain arguments.
function genericDetail(input: JsonValue | null | undefined): string {
  const object = asObject(input)
  if (!object) return ''
  const parts: string[] = []
  for (const [key, value] of Object.entries(object)) {
    if (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean') continue
    parts.push(`${key}=${truncateColumns(oneLine(String(value)), DETAIL_ARG_MAX_COLUMNS)}`)
    if (parts.length >= DETAIL_ARG_MAX_COUNT) break
  }
  return parts.join(' ')
}

// Only web addresses are opened from a tool card: the URL comes from the model.
export function isWebUrl(target: string): boolean {
  try {
    const { protocol } = new URL(target)
    return protocol === 'http:' || protocol === 'https:'
  } catch {
    return false
  }
}

// The session a cross-session tool talks to (or creates).
export function peerName(name: string, input: JsonValue | null | undefined): string | undefined {
  if (name === SEND_MESSAGE) return stringArg(input, 'to')
  if (name === CREATE_SESSION) return stringArg(input, 'name')
  if ([READ_SESSION, CLOSE_SESSION, RESUME_SESSION, MESSAGE_STATUS, CONTEXT_WINDOW].includes(name))
    return stringArg(input, 'session')
  return undefined
}

export interface PeerTarget {
  sessionQuery?: string
  sessionId?: string
  messageId?: string
  fallbackFirstMessage?: boolean
}

function outputSessionId(toolName: string, outputText: string): string | undefined {
  if (!outputText) return undefined
  switch (toolName) {
    case SEND_MESSAGE:
      return /^Delivered to "[^"\n]*" \(([^)\s]+)\)/.exec(outputText)?.[1]?.trim() || undefined
    case CREATE_SESSION:
      return /^Created session "[^"\n]*" \(id ([^)\s]+)\)/.exec(outputText)?.[1]?.trim() || undefined
    case RESUME_SESSION: {
      const match = /^(?:Resumed session|Session) "[^"\n]*" \(id ([^)\s]+)\)/.exec(outputText)
      return match?.[1]?.trim() || undefined
    }
    case CLOSE_SESSION:
      return /^Closed session "[^"\n]*" \(([^)\s]+)\)/.exec(outputText)?.[1]?.trim() || undefined
    default:
      return undefined
  }
}

function outputMessageId(toolName: string, outputText: string): string | undefined {
  if (!outputText) return undefined
  if (toolName === SEND_MESSAGE) {
    return (
      /^Delivered to "[^"\n]*" \([^)\s]+\)\.\s*Message id ([^.\s]+)\./.exec(outputText)?.[1]?.trim() ||
      undefined
    )
  }
  if (toolName === RESUME_SESSION) {
    return (
      /^(?:Resumed session|Session) "[^"\n]*" \(id [^)\s]+\)[^\n]*?\bDelivered prompt \(message id ([^)\s]+)\)\./
        .exec(outputText)?.[1]
        ?.trim() || undefined
    )
  }
  return undefined
}

export function peerTarget(
  toolName: string,
  input: JsonValue | null | undefined,
  output: string | null | undefined,
  meta: JsonValue | null | undefined,
): PeerTarget {
  const outputText = typeof output === 'string' ? output : ''
  const sessionId = metaString(meta, 'session_id')?.trim() || outputSessionId(toolName, outputText)

  let sessionQuery =
    toolName === CREATE_SESSION && !sessionId ? undefined : peerName(toolName, input)?.trim() || undefined
  if (!sessionQuery && toolName === MESSAGE_STATUS) {
    const recipient = /^Message\s+\S+\s+to\s+"([^"\n]+)"/.exec(outputText)?.[1]?.trim()
    if (recipient) sessionQuery = recipient
  }

  let messageId = metaString(meta, 'message_id')?.trim() || undefined
  if (!messageId) {
    if (toolName === MESSAGE_STATUS) {
      messageId = stringArg(input, 'message_id')?.trim() || undefined
    } else if (toolName === SEND_MESSAGE || toolName === RESUME_SESSION) {
      messageId = outputMessageId(toolName, outputText)
    }
  }

  const result: PeerTarget = {}
  if (sessionQuery) result.sessionQuery = sessionQuery
  if (sessionId) result.sessionId = sessionId
  if (messageId) result.messageId = messageId
  if (toolName === CREATE_SESSION && sessionId && !messageId) result.fallbackFirstMessage = true
  return result
}

// ---- meta -----------------------------------------------------------------------------------

export function metaString(meta: JsonValue | null | undefined, key: string): string | undefined {
  return stringArg(meta, key)
}

export function metaNumber(meta: JsonValue | null | undefined, key: string): number | undefined {
  const value = asObject(meta)?.[key]
  return typeof value === 'number' ? value : undefined
}

export function metaFlag(meta: JsonValue | null | undefined, key: string): boolean {
  return asObject(meta)?.[key] === true
}

export function metaStrings(meta: JsonValue | null | undefined, key: string): string[] {
  const value = asObject(meta)?.[key]
  if (!Array.isArray(value)) return []
  return value.filter((item): item is string => typeof item === 'string')
}

// Non-empty strings when `meta[key]` is an array; undefined when absent or not an array.
export function metaStringList(meta: JsonValue | null | undefined, key: string): string[] | undefined {
  const value = asObject(meta)?.[key]
  if (!Array.isArray(value)) return undefined
  return value.filter((item): item is string => typeof item === 'string' && item !== '')
}

export interface AnsweredQuestion {
  header: string
  answer: string
}

export function parseQuestionAnswers(
  input: JsonValue | null | undefined,
  meta: JsonValue | null | undefined,
): AnsweredQuestion[] {
  const rawAnswers = asObject(meta)?.answers
  if (!Array.isArray(rawAnswers)) return []
  const rawQuestions = asObject(input)?.questions
  const questions = Array.isArray(rawQuestions) ? rawQuestions : []
  const count = Math.max(questions.length, rawAnswers.length)
  if (count === 0) return []
  const entries: AnsweredQuestion[] = []
  for (let index = 0; index < count; index++) {
    const q = questions[index]
    const header = stringArg(q, 'header') ?? stringArg(q, 'question') ?? ''
    const chosen = rawAnswers[index]
    const answer = Array.isArray(chosen)
      ? chosen.filter((item): item is string => typeof item === 'string').join(', ')
      : ''
    entries.push({ header, answer })
  }
  return entries
}
// ---- diff -----------------------------------------------------------------------------------

export type DiffKind = 'added' | 'removed' | 'hunk' | 'file' | 'context'

export interface DiffRow {
  kind: DiffKind
  sign: string // '+', '-' or ''
  text: string
}

export interface DiffPreview {
  rows: DiffRow[]
  hidden: number
}

function parseDiffLine(line: string): DiffRow {
  if (line.startsWith('+++') || line.startsWith('---')) return { kind: 'file', sign: '', text: line }
  if (line.startsWith('@@')) return { kind: 'hunk', sign: '', text: line }
  if (line.startsWith('+')) return { kind: 'added', sign: '+', text: line.slice(1) }
  if (line.startsWith('-')) return { kind: 'removed', sign: '-', text: line.slice(1) }
  return { kind: 'context', sign: '', text: line.startsWith(' ') ? line.slice(1) : line }
}

export function parseDiff(diff: string): DiffRow[] {
  return diff.trimEnd().split('\n').map(parseDiffLine)
}

export function parseDiffPreview(diff: string, limit: number): DiffPreview {
  const trimmed = diff.trimEnd()
  const maxRows = Math.max(0, Math.floor(limit))
  const rows: DiffRow[] = []
  let start = 0

  while (rows.length < maxRows) {
    const nl = trimmed.indexOf('\n', start)
    if (nl === -1) {
      rows.push(parseDiffLine(trimmed.slice(start)))
      return { rows, hidden: 0 }
    }
    rows.push(parseDiffLine(trimmed.slice(start, nl)))
    start = nl + 1
  }

  let hidden = 1
  let pos = trimmed.indexOf('\n', start)
  while (pos !== -1) {
    hidden++
    pos = trimmed.indexOf('\n', pos + 1)
  }
  return { rows, hidden }
}

// ---- read and grep: `[path#tag]` followed by numbered lines ------------------------------------

export interface NumberedLine {
  number: number
  text: string
  match: boolean // grep: the line matched, not only context
}

export type SourceRow = NumberedLine | 'gap'

export interface SourceFile {
  path: string
  tag: string
  rows: SourceRow[]
}

const HEADER = /^\[(.+)#([0-9A-Fa-f]{4,})\]$/
const NUMBERED = /^([ *]?)(\d+):(.*)$/

function parseSourceFile(block: string): SourceFile | undefined {
  const [header = '', ...lines] = block.split('\n')
  const found = HEADER.exec(header)
  if (!found) return undefined
  const rows = lines.flatMap((line): SourceRow[] => {
    if (line === '...') return ['gap']
    const numbered = NUMBERED.exec(line)
    if (!numbered) return []
    return [{ number: Number(numbered[2]), text: numbered[3] ?? '', match: numbered[1] === '*' }]
  })
  return { path: found[1] ?? '', tag: found[2] ?? '', rows }
}

// The part of the output after the last blank line that is a bracketed note.
function splitNotes(blocks: string[]): { content: string[]; notes: string[] } {
  const content: string[] = []
  const notes: string[] = []
  for (const block of blocks) {
    if (HEADER.test(firstLine(block)) || block.startsWith(DIRECTORY_PREFIX)) content.push(block)
    else if (block.startsWith('[')) notes.push(...block.split('\n'))
    else content.push(block)
  }
  return { content, notes }
}

export interface SourceListing {
  files: SourceFile[]
  notes: string[]
}

// read: one file; grep: one per file with matches. Undefined when the output is not in this format.
export function parseSourceListing(output: string): SourceListing | undefined {
  const { content, notes } = splitNotes(output.split('\n\n'))
  const files = content.flatMap((block) => parseSourceFile(block) ?? [])
  return files.length > 0 && files.length === content.length ? { files, notes } : undefined
}

// ---- find: one path per line, directories end in `/` ---------------------------------------------

export interface FoundPath {
  directory: string // with the trailing slash, or ''
  name: string
  isDir: boolean
}

export function parseFound(output: string): { paths: FoundPath[]; notes: string[] } {
  const [list = '', ...rest] = output.split('\n\n')
  const notes = rest.flatMap((block) => block.split('\n'))
  if (list.startsWith(NO_FILES_FOUND)) return { paths: [], notes: [] }
  const paths = list.split('\n').map((line): FoundPath => {
    const isDir = line.endsWith('/')
    const trimmed = isDir ? line.slice(0, -1) : line
    const slash = trimmed.lastIndexOf('/') + 1
    return { directory: trimmed.slice(0, slash), name: trimmed.slice(slash) + (isDir ? '/' : ''), isDir }
  })
  return { paths, notes }
}

// ---- long text --------------------------------------------------------------------------------

export interface LimitedText {
  text: string
  hidden: number // lines cut off
}

// The first `max` lines of `text`, all of it when `max` is undefined.
export function limitLines(text: string, max: number | undefined): LimitedText {
  const lines = text.trimEnd().split('\n')
  if (max === undefined || lines.length <= max) return { text: lines.join('\n'), hidden: 0 }
  return { text: lines.slice(0, max).join('\n'), hidden: lines.length - max }
}

// The last `max` lines, for live output.
export function tailLines(text: string, max: number): LimitedText {
  const lines = text.trimEnd().split('\n')
  if (lines.length <= max) return { text: lines.join('\n'), hidden: 0 }
  return { text: lines.slice(-max).join('\n'), hidden: lines.length - max }
}
