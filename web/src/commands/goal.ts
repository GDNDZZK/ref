// Pure parsing, quoting, deduplication, and removal helpers for `/goal` (`/goals`).

import type { SessionGoal } from '../proto/generated'

export const GOAL_SUBCOMMANDS = ['show', 'text', 'add', 'files', 'remove', 'clear'] as const
export type GoalSubcommand = (typeof GOAL_SUBCOMMANDS)[number]

export type GoalClearTarget = 'all' | 'text' | 'files'

export type GoalAction =
  | { kind: 'show' }
  | { kind: 'text'; text: string }
  | { kind: 'add'; files: string[] }
  | { kind: 'files'; files: string[] }
  | { kind: 'remove'; files: string[] }
  | { kind: 'clear'; target: GoalClearTarget }

export class GoalCommandError extends Error {
  readonly key: string
  readonly params: Record<string, string> | undefined

  constructor(key: string, message: string, params?: Record<string, string>) {
    super(message)
    this.name = 'GoalCommandError'
    this.key = key
    this.params = params
  }
}

export interface GoalArgToken {
  startOffset: number
  query: string
  quote: "'" | '"' | null
}

function isEscapable(ch: string, quote: "'" | '"' | null): boolean {
  if (quote === '"') return ch === '"' || ch === '\\'
  return ch === '\\' || ch === '"' || ch === "'" || /\s/.test(ch)
}

export function splitGoalPaths(input: string): string[] {
  const paths: string[] = []
  let current = ''
  let quote: "'" | '"' | null = null
  let hasToken = false

  for (let i = 0; i < input.length; i++) {
    const ch = input[i]!
    if (quote !== null) {
      if (quote === '"' && ch === '\\' && i + 1 < input.length && isEscapable(input[i + 1]!, '"')) {
        current += input[++i]!
        hasToken = true
        continue
      }
      if (ch === quote) {
        quote = null
        continue
      }
      current += ch
      hasToken = true
      continue
    }
    if (ch === "'" || ch === '"') {
      quote = ch
      hasToken = true
      continue
    }
    if (ch === '\\' && i + 1 < input.length && isEscapable(input[i + 1]!, null)) {
      current += input[++i]!
      hasToken = true
      continue
    }
    if (/\s/.test(ch)) {
      if (hasToken) {
        if (current !== '') paths.push(current)
        current = ''
        hasToken = false
      }
      continue
    }
    current += ch
    hasToken = true
  }

  if (quote !== null) {
    throw new GoalCommandError('command.goal.unclosedQuote', 'Unclosed quote in /goal arguments.')
  }
  if (hasToken && current !== '') paths.push(current)
  return paths
}

// Finds the last argument token (supporting single/double quotes) for completion replacement.
export function lastGoalArgToken(input: string): GoalArgToken {
  let startOffset = input.length
  let current = ''
  let quote: "'" | '"' | null = null
  let inToken = false

  for (let i = 0; i < input.length; i++) {
    const ch = input[i]!
    if (quote !== null) {
      if (quote === '"' && ch === '\\' && i + 1 < input.length && isEscapable(input[i + 1]!, '"')) {
        current += input[++i]!
        continue
      }
      if (ch === quote) {
        quote = null
        continue
      }
      current += ch
      continue
    }
    if (ch === "'" || ch === '"') {
      if (!inToken) {
        startOffset = i
        inToken = true
      }
      quote = ch
      continue
    }
    if (ch === '\\' && i + 1 < input.length && isEscapable(input[i + 1]!, null)) {
      if (!inToken) {
        startOffset = i
        inToken = true
      }
      current += input[++i]!
      continue
    }
    if (/\s/.test(ch)) {
      if (inToken) {
        inToken = false
        current = ''
        startOffset = i + 1
      } else {
        startOffset = i + 1
      }
      continue
    }
    if (!inToken) {
      startOffset = i
      inToken = true
    }
    current += ch
  }

  if (!inToken) return { startOffset: input.length, query: '', quote: null }
  return { startOffset, query: current, quote }
}

export function quoteGoalPath(path: string): string {
  if (!/[\s'"]/.test(path)) return path
  const escaped = path.replace(/\\/g, '\\\\').replace(/"/g, '\\"')
  return `"${escaped}"`
}

export function goalPathBasename(path: string): string {
  const normalized = path.replace(/\\/g, '/')
  const cut = normalized.lastIndexOf('/')
  return cut >= 0 ? normalized.slice(cut + 1) : normalized
}

export function parseGoalCommand(rawArgs: string): GoalAction {
  const trimmed = rawArgs.trim()
  if (trimmed === '') return { kind: 'show' }

  const match = /^(\S+)(?:\s+([\s\S]*))?$/.exec(trimmed)
  const sub = (match?.[1] ?? '').toLowerCase()
  const rest = (match?.[2] ?? '').trim()

  switch (sub) {
    case 'show':
      if (rest !== '') {
        throw new GoalCommandError('command.goal.showExtraArgs', 'Usage: /goal show')
      }
      return { kind: 'show' }
    case 'text':
      if (rest === '') {
        throw new GoalCommandError('command.goal.missingText', 'Usage: /goal text <goal text>')
      }
      return { kind: 'text', text: rest }
    case 'add':
    case 'files': {
      const files = splitGoalPaths(rest)
      if (files.length === 0) {
        throw new GoalCommandError('command.goal.missingFiles', `Usage: /goal ${sub} <path...>`, { sub })
      }
      return sub === 'add' ? { kind: 'add', files } : { kind: 'files', files }
    }
    case 'remove':
    case 'rm': {
      const files = splitGoalPaths(rest)
      if (files.length === 0) {
        throw new GoalCommandError('command.goal.missingFiles', `Usage: /goal ${sub} <path...>`, { sub })
      }
      return { kind: 'remove', files }
    }
    case 'clear': {
      const target = rest.toLowerCase()
      if (target === '') return { kind: 'clear', target: 'all' }
      if (target === 'text' || target === 'files') return { kind: 'clear', target }
      throw new GoalCommandError('command.goal.invalidClearTarget', 'Usage: /goal clear [text / files]')
    }
    default: {
      const msg = `Unknown /goal subcommand "${sub}". Use show, text, add, files, remove, or clear.`
      throw new GoalCommandError('command.goal.unknownSubcommand', msg, { sub })
    }
  }
}

function normalizePath(path: string): string {
  return path.replace(/\\/g, '/').replace(/\/+/g, '/')
}

function findRemovableIndex(files: readonly string[], rawTarget: string): number {
  const needle = rawTarget.trim()
  if (needle === '') {
    throw new GoalCommandError('command.goal.emptyPath', 'Goal file path must not be empty.')
  }

  const exact = files.findIndex((file) => file === needle)
  if (exact >= 0) return exact

  const normalizedNeedle = normalizePath(needle)
  const normExact = files.findIndex((file) => normalizePath(file) === normalizedNeedle)
  if (normExact >= 0) return normExact

  const suffixNeedle = normalizedNeedle.replace(/^\.\//, '')
  const suffixMatches: number[] = []
  for (let i = 0; i < files.length; i++) {
    const candidate = normalizePath(files[i]!)
    if (candidate === suffixNeedle || candidate.endsWith(`/${suffixNeedle}`)) {
      suffixMatches.push(i)
    }
  }
  if (suffixMatches.length === 1) return suffixMatches[0]!
  if (suffixMatches.length > 1) {
    const matches = suffixMatches.map((index) => files[index]!).join(', ')
    const msg = `Goal file "${needle}" is ambiguous. Matches: ${matches}`
    throw new GoalCommandError('command.goal.ambiguousFile', msg, { path: needle, matches })
  }

  if (!suffixNeedle.includes('/')) {
    const baseMatches: number[] = []
    for (let i = 0; i < files.length; i++) {
      if (goalPathBasename(files[i]!) === suffixNeedle) baseMatches.push(i)
    }
    if (baseMatches.length === 1) return baseMatches[0]!
    if (baseMatches.length > 1) {
      const matches = baseMatches.map((index) => files[index]!).join(', ')
      const msg = `Goal file "${needle}" is ambiguous. Matches: ${matches}`
      throw new GoalCommandError('command.goal.ambiguousFile', msg, { path: needle, matches })
    }
  }

  const msg = `Goal file is not in the current goal: ${needle}`
  throw new GoalCommandError('command.goal.fileNotFound', msg, { path: needle })
}

export function resolveRemoveFiles(currentFiles: readonly string[], targets: readonly string[]): string[] {
  const next = [...currentFiles]
  for (const target of targets) {
    const index = findRemovableIndex(next, target)
    next.splice(index, 1)
  }
  return next
}

export function normalizeNextGoal(
  text: string | undefined,
  files: readonly string[] | undefined,
): SessionGoal | null {
  const trimmedText = (text ?? '').trim()
  const deduped: string[] = []
  const seen = new Set<string>()
  for (const raw of files ?? []) {
    const trimmed = raw.trim()
    if (trimmed === '' || seen.has(trimmed)) continue
    seen.add(trimmed)
    deduped.push(trimmed)
  }
  if (trimmedText === '' && deduped.length === 0) return null
  return {
    ...(trimmedText !== '' ? { text: trimmedText } : {}),
    ...(deduped.length > 0 ? { files: deduped } : {}),
  }
}

export function applyGoalAction(
  current: SessionGoal | null | undefined,
  action: Exclude<GoalAction, { kind: 'show' }>,
): SessionGoal | null {
  const currentText = current?.text ?? ''
  const currentFiles = current?.files ?? []
  switch (action.kind) {
    case 'text':
      return normalizeNextGoal(action.text, currentFiles)
    case 'add':
      return normalizeNextGoal(currentText, [...currentFiles, ...action.files])
    case 'files':
      return normalizeNextGoal(currentText, action.files)
    case 'remove':
      return normalizeNextGoal(currentText, resolveRemoveFiles(currentFiles, action.files))
    case 'clear':
      if (action.target === 'all') return null
      if (action.target === 'text') return normalizeNextGoal('', currentFiles)
      return normalizeNextGoal(currentText, [])
  }
}
