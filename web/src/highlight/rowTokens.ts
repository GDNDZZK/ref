import type { DiffRow, SourceRow } from '../model/toolContent.ts'
import { BREEZE_DARK, BREEZE_LIGHT } from './breeze.ts'
import { MAX_CHARS, highlightLines } from './highlighter.ts'
import type { HighlightToken } from './highlighter.ts'
import { languageFromPath } from './languages.ts'

export type RowTokens = readonly (readonly HighlightToken[] | undefined)[]

export const MAX_DIFF_SIDE_CHARS = 32 * 1024
const DIFF_BUDGET_MS = 4
const DIFF_SIDES_PER_YIELD = 8

interface DiffYieldBudget {
  yieldedFirst: boolean
  sliceStart: number
  sidesSinceYield: number
}

const DEFAULT_LIGHT_FG = BREEZE_LIGHT.colors?.['editor.foreground']?.toLowerCase()
const DEFAULT_DARK_FG = BREEZE_DARK.colors?.['editor.foreground']?.toLowerCase()

function stripDefaultForeground(token: HighlightToken): HighlightToken {
  const light = token.style['--shiki-light']
  const dark = token.style['--shiki-dark']
  const dropLight = DEFAULT_LIGHT_FG !== undefined && light?.toLowerCase() === DEFAULT_LIGHT_FG
  const dropDark = DEFAULT_DARK_FG !== undefined && dark?.toLowerCase() === DEFAULT_DARK_FG
  if (!dropLight && !dropDark) return token

  const style: Record<string, string> = {}
  for (const [key, value] of Object.entries(token.style)) {
    if (dropLight && key === '--shiki-light') continue
    if (dropDark && key === '--shiki-dark') continue
    style[key] = value
  }
  return { content: token.content, style }
}

function stripLine(line: readonly HighlightToken[]): readonly HighlightToken[] {
  return line.map(stripDefaultForeground)
}

function totalSourceChars(rows: readonly SourceRow[]): number {
  let total = 0
  for (const row of rows) {
    total += (row === 'gap' ? 0 : row.text.length) + 1
  }
  return total
}

function totalDiffChars(rows: readonly DiffRow[]): number {
  let total = 0
  for (const row of rows) {
    total += row.text.length + 1
  }
  return total
}

export async function highlightSourceRows(
  rows: readonly SourceRow[],
  path: string,
): Promise<RowTokens | undefined> {
  const language = languageFromPath(path)
  if (!language || totalSourceChars(rows) > MAX_CHARS) return undefined

  const result: (readonly HighlightToken[] | undefined)[] = Array.from({ length: rows.length })
  let index = 0

  while (index < rows.length) {
    if (rows[index] === 'gap') {
      index++
      continue
    }

    const start = index
    const lines: string[] = []
    while (index < rows.length) {
      const row = rows[index]
      if (row === undefined || row === 'gap') break
      lines.push(row.text)
      index++
    }

    const tokenized = await highlightLines(lines, language)
    if (!tokenized) return undefined
    for (let offset = 0; offset < tokenized.length; offset++) {
      const line = tokenized[offset]
      if (line) result[start + offset] = stripLine(line)
    }
  }

  return result
}

function totalLinesChars(lines: readonly string[]): number {
  if (lines.length === 0) return 0
  let total = lines.length - 1
  for (const line of lines) total += line.length
  return total
}

function yieldDiffTask(signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) return Promise.resolve()
  return new Promise((resolve) => {
    let timer: ReturnType<typeof setTimeout> | undefined
    const onAbort = () => {
      if (timer !== undefined) clearTimeout(timer)
      resolve()
    }
    timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, 0)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

async function maybeYieldDiffTask(budget: DiffYieldBudget, signal?: AbortSignal): Promise<boolean> {
  if (signal?.aborted) return false
  const needsYield =
    !budget.yieldedFirst ||
    budget.sidesSinceYield >= DIFF_SIDES_PER_YIELD ||
    (budget.sidesSinceYield > 0 && performance.now() - budget.sliceStart >= DIFF_BUDGET_MS)
  if (!needsYield) return true
  await yieldDiffTask(signal)
  if (signal?.aborted) return false
  budget.yieldedFirst = true
  budget.sliceStart = performance.now()
  budget.sidesSinceYield = 0
  return true
}

async function highlightDiffSide(
  lines: readonly string[],
  language: string,
  signal?: AbortSignal,
  budget?: DiffYieldBudget,
): Promise<HighlightToken[][] | 'skipped' | undefined> {
  if (signal?.aborted) return undefined
  if (lines.length === 0 || totalLinesChars(lines) > MAX_DIFF_SIDE_CHARS) return 'skipped'
  if (budget && !(await maybeYieldDiffTask(budget, signal))) return undefined
  if (signal?.aborted) return undefined
  const tokens = await highlightLines(lines, language, signal)
  if (signal?.aborted || !tokens) return undefined
  if (budget) budget.sidesSinceYield++
  return tokens
}

async function highlightDiffSegment(
  rows: readonly DiffRow[],
  start: number,
  end: number,
  language: string,
  result: (readonly HighlightToken[] | undefined)[],
  signal?: AbortSignal,
  budget?: DiffYieldBudget,
): Promise<boolean> {
  if (signal?.aborted) return false
  const oldIndices: number[] = []
  const oldLines: string[] = []
  const newLines: string[] = []
  let hasAdded = false

  for (let i = start; i < end; i++) {
    const row = rows[i]
    if (!row) continue
    if (row.kind === 'removed') {
      oldIndices.push(i)
      oldLines.push(row.text)
    } else if (row.kind === 'added') {
      hasAdded = true
      newLines.push(row.text)
    } else {
      oldIndices.push(i)
      oldLines.push(row.text)
      newLines.push(row.text)
    }
  }

  const oldTokens = await highlightDiffSide(oldLines, language, signal, budget)
  if (oldTokens === undefined || signal?.aborted) return false

  const newTokens = hasAdded ? await highlightDiffSide(newLines, language, signal, budget) : 'skipped'
  if (newTokens === undefined || signal?.aborted) return false

  if (oldTokens !== 'skipped') {
    for (let k = 0; k < oldIndices.length; k++) {
      const target = oldIndices[k]
      const line = oldTokens[k]
      if (target !== undefined && line) result[target] = stripLine(line)
    }
  }

  if (newTokens !== 'skipped') {
    let newCursor = 0
    for (let i = start; i < end; i++) {
      const row = rows[i]
      if (!row || row.kind === 'removed') continue
      const line = row.kind === 'added' ? newTokens[newCursor] : undefined
      if (line) result[i] = stripLine(line)
      newCursor++
    }
  }

  return true
}

export async function highlightDiffRows(
  rows: readonly DiffRow[],
  path: string,
  signal?: AbortSignal,
): Promise<RowTokens | undefined> {
  if (signal?.aborted) return undefined
  const language = languageFromPath(path)
  if (!language || totalDiffChars(rows) > MAX_CHARS) return undefined

  const result: (readonly HighlightToken[] | undefined)[] = Array.from({ length: rows.length })
  const budget: DiffYieldBudget = { yieldedFirst: false, sliceStart: 0, sidesSinceYield: 0 }
  let index = 0

  while (index < rows.length) {
    if (signal?.aborted) return undefined
    const current = rows[index]
    if (!current || current.kind === 'hunk' || current.kind === 'file') {
      index++
      continue
    }

    const start = index
    while (index < rows.length) {
      const row = rows[index]
      if (!row || row.kind === 'hunk' || row.kind === 'file') break
      index++
    }

    const ok = await highlightDiffSegment(rows, start, index, language, result, signal, budget)
    if (!ok || signal?.aborted) return undefined
  }

  return signal?.aborted ? undefined : result
}
