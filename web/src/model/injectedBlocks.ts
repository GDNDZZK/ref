// Parsers for structured XML wrappers injected by the backend (`<session_goal>` and `<instructions>`).
// Splitting tags out before passing bodies to RichContent keeps Markdown rendering intact and prevents
// DOMPurify/markdown-it from dropping `<file path="...">` or `<instructions path="...">` elements.

export type OmittedMessageKey =
  | 'injected.omittedTooLarge'
  | 'injected.omittedBudget'
  | 'injected.omittedUnreadable'
  | 'injected.omittedFallback'

export interface InjectedFileSection {
  path: string
  omitted?: string
  bytes?: number
  body: string
}

export interface ParsedGoalInjection {
  text: string
  files: InjectedFileSection[]
}

export interface ParsedInstructionsInjection {
  entries: InjectedFileSection[]
}

const SESSION_GOAL_RE = /^\s*<session_goal>\s*([\s\S]*?)\s*<\/session_goal>\s*$/
const GOAL_TEXT_RE = /<text>([\s\S]*?)<\/text>/
const GOAL_FILE_RE = /<file\s+([^>]*)>([\s\S]*?)<\/file>/g
const INSTRUCTIONS_BLOCK_RE = /<instructions\s+([^>]*)>([\s\S]*?)<\/instructions>/g
const ATTR_RE = /([a-zA-Z_][\w-]*)\s*=\s*"([^"]*)"/g
const DIGITS_RE = /^\d+$/

function unescapeXml(value: string): string {
  return value.replace(/&(quot|apos|lt|gt|amp);/g, (match, entity: string) => {
    switch (entity) {
      case 'quot':
        return '"'
      case 'apos':
        return "'"
      case 'lt':
        return '<'
      case 'gt':
        return '>'
      case 'amp':
        return '&'
      default:
        return match
    }
  })
}

function parseAttributes(raw: string): Record<string, string> {
  const attrs: Record<string, string> = {}
  ATTR_RE.lastIndex = 0
  let match = ATTR_RE.exec(raw)
  while (match !== null) {
    const key = match[1]
    const value = match[2]
    if (key !== undefined && value !== undefined) {
      attrs[key] = unescapeXml(value)
    }
    match = ATTR_RE.exec(raw)
  }
  return attrs
}

function stripWrapperNewlines(body: string): string {
  return body.replace(/^\r?\n/, '').replace(/\r?\n$/, '')
}

function toFileSection(attrText: string, rawBody: string): InjectedFileSection {
  const attrs = parseAttributes(attrText)
  const rawBytes = attrs.bytes
  const bytes = rawBytes !== undefined && DIGITS_RE.test(rawBytes) ? Number(rawBytes) : undefined
  const section: InjectedFileSection = {
    path: attrs.path ?? '',
    body: stripWrapperNewlines(rawBody),
  }
  if (attrs.omitted) section.omitted = attrs.omitted
  if (bytes !== undefined && Number.isFinite(bytes)) section.bytes = bytes
  return section
}

export function omittedMessageKey(reason: string): OmittedMessageKey {
  if (reason === 'too_large') return 'injected.omittedTooLarge'
  if (reason === 'budget_exceeded') return 'injected.omittedBudget'
  if (reason === 'unreadable') return 'injected.omittedUnreadable'
  return 'injected.omittedFallback'
}

export function parseGoalInjection(raw: string): ParsedGoalInjection {
  const goalMatch = SESSION_GOAL_RE.exec(raw)
  if (!goalMatch) {
    return { text: raw, files: [] }
  }
  const inner = goalMatch[1] ?? ''
  const textMatch = GOAL_TEXT_RE.exec(inner)
  const files: InjectedFileSection[] = []

  GOAL_FILE_RE.lastIndex = 0
  let fileMatch = GOAL_FILE_RE.exec(inner)
  while (fileMatch !== null) {
    files.push(toFileSection(fileMatch[1] ?? '', fileMatch[2] ?? ''))
    fileMatch = GOAL_FILE_RE.exec(inner)
  }

  if (!textMatch && files.length === 0) {
    return { text: inner.trim(), files: [] }
  }
  return {
    text: textMatch ? stripWrapperNewlines(textMatch[1] ?? '') : '',
    files,
  }
}

export function parseInstructionsInjection(raw: string): ParsedInstructionsInjection {
  const entries: InjectedFileSection[] = []

  INSTRUCTIONS_BLOCK_RE.lastIndex = 0
  let match = INSTRUCTIONS_BLOCK_RE.exec(raw)
  while (match !== null) {
    entries.push(toFileSection(match[1] ?? '', match[2] ?? ''))
    match = INSTRUCTIONS_BLOCK_RE.exec(raw)
  }

  if (entries.length === 0) {
    return { entries: [{ path: '', body: raw }] }
  }
  return { entries }
}

export function shortInstructionPath(path: string): string {
  const normalized = path.replaceAll('\\', '/').replace(/\/+$/, '')
  const segments = normalized.split('/').filter((segment) => segment !== '')
  if (segments.length === 0) return path
  if (segments.length === 1) return segments[0] ?? path
  const parent = segments[segments.length - 2] ?? ''
  const file = segments[segments.length - 1] ?? ''
  return `${parent}/${file}`
}

export function summarizeInstructionPaths(paths: readonly string[]): string {
  const first = paths[0]
  if (first === undefined) return ''
  const short = shortInstructionPath(first)
  return paths.length > 1 ? `${short} +${paths.length - 1}` : short
}
