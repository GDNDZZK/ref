// Syntax highlighting with Shiki, which runs without WebAssembly or eval: the JavaScript regex
// engine and token output only, so the page's CSP stays strict. Colors come out as CSS custom
// properties for both themes (--shiki-light, --shiki-dark), so switching theme re-tokenizes nothing.

import type { HighlighterCore } from 'shiki/core'
import { BREEZE_DARK, BREEZE_LIGHT } from './breeze.ts'
import { languageFromName, loadLanguage } from './languages.ts'
import type { LanguageId } from './languages.ts'

export interface HighlightToken {
  content: string
  style: Record<string, string> // custom properties for the two themes
}

export interface Highlighted {
  tokens: HighlightToken[] // all lines in order, with "\n" tokens between lines
  text: string // what the tokens spell
}

const THEMES = { light: 'breeze-light', dark: 'breeze-dark' }
export const MAX_CHARS = 200_000 // beyond this, plain text: tokenizing it would stall the page

let highlighter: Promise<HighlighterCore> | undefined
const loaded = new Set<LanguageId>()

// Shiki itself is a chunk of its own, fetched when the first code block appears.
async function createCore(): Promise<HighlighterCore> {
  const [{ createHighlighterCore }, { createJavaScriptRegexEngine }] = await Promise.all([
    import('shiki/core'),
    import('shiki/engine/javascript'),
  ])
  return createHighlighterCore({
    themes: [BREEZE_LIGHT, BREEZE_DARK],
    langs: [],
    engine: createJavaScriptRegexEngine({ forgiving: true }),
  })
}

function core(): Promise<HighlighterCore> {
  highlighter ??= createCore()
  return highlighter
}

function raceAbort<T>(promise: Promise<T>, signal?: AbortSignal): Promise<T | undefined> {
  if (!signal) return promise
  if (signal.aborted) return Promise.resolve(undefined)
  return new Promise<T | undefined>((resolve, reject) => {
    const onAbort = () => resolve(undefined)
    signal.addEventListener('abort', onAbort, { once: true })
    promise.then(
      (value) => {
        signal.removeEventListener('abort', onAbort)
        resolve(signal.aborted ? undefined : value)
      },
      (error: unknown) => {
        signal.removeEventListener('abort', onAbort)
        if (signal.aborted) resolve(undefined)
        else reject(error)
      },
    )
  })
}

async function tokenizeLines(
  code: string,
  languageName: string,
  signal?: AbortSignal,
): Promise<HighlightToken[][] | undefined> {
  if (signal?.aborted) return undefined
  const language = languageFromName(languageName)
  if (!language || code.length > MAX_CHARS) return undefined

  const shiki = await raceAbort(core(), signal)
  if (!shiki || signal?.aborted) return undefined
  if (!loaded.has(language)) {
    const grammar = await raceAbort(loadLanguage(language), signal)
    if (!grammar || signal?.aborted) return undefined
    const ready = await raceAbort(
      shiki.loadLanguage(grammar).then(() => {
        loaded.add(language)
        return true
      }),
      signal,
    )
    if (!ready || signal?.aborted) return undefined
  }
  if (signal?.aborted) return undefined
  const { tokens: lines } = shiki.codeToTokens(code, { lang: language, themes: THEMES, defaultColor: false })
  return lines.map((line) => line.map((token) => ({ content: token.content, style: token.htmlStyle ?? {} })))
}

// Tokens for `code` in the language named by a fence's info string, or undefined when there is no
// highlighting for it. Loads the grammar on first use.
export async function highlight(
  code: string,
  languageName: string,
  signal?: AbortSignal,
): Promise<Highlighted | undefined> {
  const lines = await tokenizeLines(code, languageName, signal)
  if (!lines || signal?.aborted) return undefined

  const tokens: HighlightToken[] = []
  lines.forEach((line, index) => {
    if (index > 0) tokens.push({ content: '\n', style: {} })
    for (const token of line) tokens.push(token)
  })
  return { tokens, text: tokens.map((token) => token.content).join('') }
}

// Tokens per line for pre-split source or diff lines. Preserves `lines.length`.
export async function highlightLines(
  lines: readonly string[],
  languageName: string,
  signal?: AbortSignal,
): Promise<HighlightToken[][] | undefined> {
  if (signal?.aborted) return undefined
  if (lines.length === 0) return languageFromName(languageName) ? [] : undefined
  return tokenizeLines(lines.join('\n'), languageName, signal)
}
