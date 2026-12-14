import type { DiffRow, SourceRow } from '../model/toolContent.ts'
import { BREEZE_DARK, BREEZE_LIGHT } from './breeze.ts'
import { MAX_CHARS, highlightLines } from './highlighter.ts'
import type { HighlightToken } from './highlighter.ts'
import { languageFromPath } from './languages.ts'

export type RowTokens = readonly (readonly HighlightToken[] | undefined)[]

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

async function highlightDiffSegment(
  rows: readonly DiffRow[],
  start: number,
  end: number,
  language: string,
  result: (readonly HighlightToken[] | undefined)[],
): Promise<boolean> {
  const oldIndices: number[] = []
  const oldLines: string[] = []
  const newLines: string[] = []

  for (let i = start; i < end; i++) {
    const row = rows[i]
    if (!row) continue
    if (row.kind === 'removed') {
      oldIndices.push(i)
      oldLines.push(row.text)
    } else if (row.kind === 'added') {
      newLines.push(row.text)
    } else {
      oldIndices.push(i)
      oldLines.push(row.text)
      newLines.push(row.text)
    }
  }

  const oldTokens = await highlightLines(oldLines, language)
  const newTokens = await highlightLines(newLines, language)
  if (!oldTokens || !newTokens) return false

  for (let k = 0; k < oldIndices.length; k++) {
    const target = oldIndices[k]
    const line = oldTokens[k]
    if (target !== undefined && line) result[target] = stripLine(line)
  }

  let newCursor = 0
  for (let i = start; i < end; i++) {
    const row = rows[i]
    if (!row || row.kind === 'removed') continue
    if (row.kind === 'added') {
      const line = newTokens[newCursor]
      if (line) result[i] = stripLine(line)
    }
    newCursor++
  }

  return true
}

export async function highlightDiffRows(
  rows: readonly DiffRow[],
  path: string,
): Promise<RowTokens | undefined> {
  const language = languageFromPath(path)
  if (!language || totalDiffChars(rows) > MAX_CHARS) return undefined

  const result: (readonly HighlightToken[] | undefined)[] = Array.from({ length: rows.length })
  let index = 0

  while (index < rows.length) {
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

    const ok = await highlightDiffSegment(rows, start, index, language, result)
    if (!ok) return undefined
  }

  return result
}
