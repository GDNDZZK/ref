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

async function tokenizeLines(code: string, languageName: string): Promise<HighlightToken[][] | undefined> {
  const language = languageFromName(languageName)
  if (!language || code.length > MAX_CHARS) return undefined

  const shiki = await core()
  if (!loaded.has(language)) {
    await shiki.loadLanguage(await loadLanguage(language))
    loaded.add(language)
  }
  const { tokens: lines } = shiki.codeToTokens(code, { lang: language, themes: THEMES, defaultColor: false })
  return lines.map((line) => line.map((token) => ({ content: token.content, style: token.htmlStyle ?? {} })))
}

// Tokens for `code` in the language named by a fence's info string, or undefined when there is no
// highlighting for it. Loads the grammar on first use.
export async function highlight(code: string, languageName: string): Promise<Highlighted | undefined> {
  const lines = await tokenizeLines(code, languageName)
  if (!lines) return undefined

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
): Promise<HighlightToken[][] | undefined> {
  if (lines.length === 0) return languageFromName(languageName) ? [] : undefined
  return tokenizeLines(lines.join('\n'), languageName)
}
