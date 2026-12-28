// Markdown -> HTML for assistant prose, reasoning and plain messages.
//
// CommonMark plus GFM tables, strikethrough, task lists and bare-URL autolinks (what Qt's
// GitHub dialect gives the GUI). Raw HTML in the source is shown as text, never rendered; only
// attribute-free inline formatting tags and <br> become markup (inlineTags.ts). The output
// carries no `style` attributes and no remote images, so it also passes a strict CSP:
// table alignment becomes a class, Markdown images become links, and math becomes SVG data URLs.

import MarkdownIt from 'markdown-it'
import type { Token } from 'markdown-it'
import { LOCALES, translate } from '../i18n/index.ts'
import { colors } from '../theme/generated/theme.ts'
import { cjkFriendlyPlugin } from './cjkFriendly.ts'
import { inlineTagsPlugin, startsWithInlineTag } from './inlineTags.ts'
import { mathEngineVersion, mathPlugin } from './math.ts'
const TASK_MARKER = /^\[([ xX])\] +/
const EXTENDED_TASK_MARKER = /^\[([~-])\][ \t]+(?=[^ \t\r\n])/
const ALIGN_STYLE = /^text-align:\s*(left|center|right)$/

function parser(html: boolean) {
  const md = new MarkdownIt({ html, linkify: true, typographer: false })
  md.linkify.set({ fuzzyLink: false, fuzzyEmail: false })
  md.use(cjkFriendlyPlugin)
  md.use(mathPlugin)
  md.use(inlineTagsPlugin)
  return md
}

const markdown = parser(false)

// The GUI opens the same schemes (Links.qml); anything else stays plain text.
const LINK_SCHEMES = /^(https?|mailto):/i
const defaultValidateLink = markdown.validateLink
markdown.validateLink = (url) => defaultValidateLink(url) && LINK_SCHEMES.test(url.trim())

function addLinkAttributes(token: Token): void {
  token.attrSet('target', '_blank')
  token.attrSet('rel', 'noopener noreferrer')
  const href = token.attrGet('href')
  if (href) {
    token.attrSet('title', href)
  }
}

const defaultLinkOpen =
  markdown.renderer.rules.link_open ??
  ((tokens, index, options, _env, self) => self.renderToken(tokens, index, options))
markdown.renderer.rules.link_open = (tokens, index, options, env, self) => {
  if (!markdown.validateLink(String(tokens[index]!.attrGet('href') ?? ''))) return ''
  addLinkAttributes(tokens[index]!)
  return defaultLinkOpen(tokens, index, options, env, self)
}

const defaultTableOpen =
  markdown.renderer.rules.table_open ??
  ((tokens, index, options, _env, self) => self.renderToken(tokens, index, options))
const defaultTableClose =
  markdown.renderer.rules.table_close ??
  ((tokens, index, options, _env, self) => self.renderToken(tokens, index, options))
markdown.renderer.rules.table_open = (tokens, index, options, env, self) =>
  `<div class="table-wrap">\n${defaultTableOpen(tokens, index, options, env, self)}`
markdown.renderer.rules.table_close = (tokens, index, options, env, self) =>
  `${defaultTableClose(tokens, index, options, env, self)}</div>\n`

// ![alt](src) -> a link to src. Remote images are blocked by the CSP anyway.
markdown.renderer.rules.image = (tokens, index) => {
  const token = tokens[index]!
  const source = String(token.attrGet('src') ?? '')
  const href = markdown.utils.escapeHtml(source)
  const label = markdown.utils.escapeHtml(token.content || source)
  return `<a href="${href}" target="_blank" rel="noopener noreferrer" title="${href}">${label}</a>`
}

function opensItemParagraph(tokens: Token[], index: number): boolean {
  return (
    tokens[index]!.type === 'inline' &&
    tokens[index - 1]!.type === 'paragraph_open' &&
    tokens[index - 2]!.type === 'list_item_open'
  )
}

// Match before inline parsing resolves shortcut references, escapes and entities.
function markExtendedTasks({ tokens }: { tokens: Token[] }): void {
  for (let i = 2; i < tokens.length; i++) {
    if (!opensItemParagraph(tokens, i)) continue
    const inline = tokens[i]!
    const marker = EXTENDED_TASK_MARKER.exec(inline.content)
    if (!marker) continue
    inline.meta = { ...inline.meta, extendedTaskMark: marker[1] }
    inline.content = inline.content.slice(marker[0].length)
  }
}

function extendedCheckbox(mark: '~' | '-'): string {
  const taskClass = mark === '~' ? 'task-progress' : 'task-cancelled'
  const key = mark === '~' ? 'inProgress' : 'cancelled'
  let label: string
  try {
    label = translate(`todo.${key}`)
  } catch (error) {
    // Standalone Markdown rendering can run before the app sets up i18n.
    if (!(error instanceof Error) || error.message !== 'the interface language has not been set up') {
      throw error
    }
    label = LOCALES.en.todo[key]
  }
  return (
    `<span class="task-checkbox ${taskClass}" role="img" aria-label="${markdown.utils.escapeHtml(label)}">` +
    '<input type="checkbox" disabled aria-hidden="true"></span> '
  )
}

function taskLists(state: {
  tokens: Token[]
  Token: new (type: string, tag: string, nesting: 0 | 1 | -1) => Token
}): void {
  const { tokens } = state
  for (let i = 2; i < tokens.length; i++) {
    if (!opensItemParagraph(tokens, i)) continue
    const inline = tokens[i]!
    const mark = inline.meta?.extendedTaskMark
    let content: string
    if (mark === '~' || mark === '-') {
      content = extendedCheckbox(mark)
    } else {
      const first = inline.children?.[0]
      const marker = first?.type === 'text' ? TASK_MARKER.exec(first.content) : null
      if (!first || !marker) continue
      first.content = first.content.slice(marker[0].length)
      content = `<input class="task-checkbox" type="checkbox" disabled${marker[1] === ' ' ? '' : ' checked'}> `
    }
    const checkbox = new state.Token('html_inline', '', 0)
    checkbox.content = content
    inline.children!.unshift(checkbox)
    tokens[i - 2]!.attrJoin('class', 'task-list-item')
  }
}
markdown.core.ruler.before('inline', 'extended-tasks', markExtendedTasks)
markdown.core.ruler.after('inline', 'task-lists', taskLists)

// Table cell alignment: `style="text-align:center"` -> `class="align-center"`.
function alignmentClasses(state: { tokens: Token[] }): void {
  for (const token of state.tokens) {
    const isCell = token.type === 'th_open' || token.type === 'td_open'
    const style = isCell ? (token.attrGet('style') as string | null) : null
    const align = style ? ALIGN_STYLE.exec(style)?.[1] : undefined
    if (!align) continue
    token.attrs = (token.attrs ?? []).filter(([name]) => name !== 'style')
    token.attrSet('class', `align-${align}`)
  }
}
markdown.core.ruler.push('align-classes', alignmentClasses)

export function renderMarkdown(source: string, dark = false): string {
  void mathEngineVersion.value
  const mathColor = dark ? colors.dark.text : colors.light.text
  return markdown.render(source, { mathColor })
}

export interface PreviewAnchor {
  src: string
  alt: string
  title: string
  outerHref?: string
}

// Recognize and escape raw HTML. Only images get unnormalized destinations and local references.
const preview = parser(true)
preview.validateLink = markdown.validateLink
const raw = parser(true)
raw.normalizeLink = (src) => src
raw.validateLink = (src) => Boolean(src)

// Reuse the built-in rules, without changing how ordinary links are parsed.
const syntax = new MarkdownIt()
syntax.inline.ruler.enableOnly('image')
syntax.block.ruler.enableOnly('reference')
const parseImage = syntax.inline.ruler.getRules('')[0]!
const parseReference = syntax.block.ruler.getRules('')[0]!
syntax.block.ruler.enableOnly('html_block')
const parseHtmlBlock = syntax.block.ruler.getRules('')[0]!
for (const md of [preview, raw]) {
  // Keep allowed formatting inline instead of swallowing the paragraph as raw HTML.
  md.block.ruler.at(
    'html_block',
    (state, start, end, silent) => {
      const pos = state.bMarks[start]! + state.tShift[start]!
      if (startsWithInlineTag(state.src.slice(pos, state.eMarks[start]))) return false
      return parseHtmlBlock(state, start, end, silent)
    },
    { alt: ['paragraph', 'reference', 'blockquote'] },
  )
}
preview.inline.ruler.at('image', (state, silent) => {
  if (!state.src.startsWith('![', state.pos)) return false
  const { md, env } = state
  state.md = raw
  state.env = env.imageEnv as ImageEnvironment
  try {
    return parseImage(state, silent)
  } finally {
    state.md = md
    state.env = env
  }
})
preview.block.ruler.at('reference', (state, start, end, silent) => {
  // Keep unrelated local definitions visible as ordinary Markdown, just like renderMarkdown.
  const { md, env } = state
  state.md = raw
  state.env = {}
  try {
    if (!parseReference(state, start, end, silent)) return false
    if (silent) return true
    const label = state.tokens.at(-1)!.meta?.label as string
    if (env.references?.[label] || (env.imageLabels as Set<string>).has(label)) return true

    // Don't fall back to paragraph parsing: it would swallow adjacent image definitions.
    state.tokens.pop()
    state.push('paragraph_open', 'p', 1).map = [start, state.line]
    const inline = state.push('inline', '', 0)
    inline.content = state.getLines(start, state.line, state.blkIndent, false).trim()
    inline.map = [start, state.line]
    inline.children = []
    state.push('paragraph_close', 'p', -1)
    return true
  } finally {
    state.md = md
    state.env = env
  }
})
preview.core.ruler.before('inline', 'extended-tasks', markExtendedTasks)
preview.core.ruler.after('inline', 'escape-html', ({ tokens }) => {
  for (const token of tokens) {
    if (token.type === 'html_block') token.type = 'text'
    for (const child of token.children ?? []) {
      if (child.type === 'html_inline') child.type = 'text'
    }
  }
})
preview.core.ruler.push('task-lists', taskLists)
preview.core.ruler.push('align-classes', alignmentClasses)

export function safeLink(src: string): string | undefined {
  const href = markdown.normalizeLink(src)
  return markdown.validateLink(href) ? href : undefined
}

function imageText(tokens: Token[]): string {
  return tokens.map((token) => (token.children ? imageText(token.children) : token.content)).join('')
}

function placeholder(token: Token, images: PreviewAnchor[], outerHref?: string): void {
  const src = String(token.attrGet('src') ?? '')
  const alt = imageText(token.children ?? [])
  token.type = 'text'
  token.content = alt
  if (!src) return
  const index = images.length
  images.push({ src, alt, title: String(token.attrGet('title') ?? ''), outerHref })
  token.type = 'html_inline'
  const label = markdown.utils.escapeHtml(alt)
  token.content = `<span data-preview="${index}"><span hidden>${label}</span></span>`
}

// Keep the text in a wrapped image link clickable, but never wrap a preview button in <a>.
function prepareInline(tokens: Token[], images: PreviewAnchor[]): Token[] {
  const result: Token[] = []
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i]!
    if (token.type === 'image') placeholder(token, images)
    if (token.type !== 'link_open') {
      result.push(token)
      continue
    }
    const href = safeLink(String(token.attrGet('href') ?? ''))
    if (href) token.attrSet('href', href)
    const start = ++i
    while (i < tokens.length && tokens[i]!.type !== 'link_close') i++
    const contents = tokens.slice(start, i)
    const close = tokens[i]!
    if (href && !contents.some((child) => child.type === 'image')) {
      result.push(token, ...contents, close)
      continue
    }
    for (const child of contents) {
      if (child.type === 'image') placeholder(child, images, href)
      else if (href && child.nesting === 0 && child.content.trim()) {
        result.push(token, child, close)
        continue
      }
      result.push(child)
    }
  }
  return result
}

type ImageEnvironment = { references?: Record<string, { href: string; title: string }> }
const definitions = new WeakMap<object, ReturnType<typeof partDefinitions>>()

function partDefinitions(text: string) {
  const imageEnv: ImageEnvironment = {}
  const blocks: Token[] = []
  if (text.includes(']:')) raw.block.parse(text.replace(/\r\n?/g, '\n'), raw, imageEnv, blocks)
  const references: NonNullable<ImageEnvironment['references']> = Object.create(null)
  for (const [key, ref] of Object.entries(imageEnv.references ?? {})) {
    const href = safeLink(ref.href)
    if (href) references[key] = { ...ref, href }
  }
  const imageLabels = new Set<string>()
  for (const block of blocks) {
    if (block.type !== 'inline' || !block.content.includes('![')) continue
    const tokens: Token[] = []
    raw.inline.parse(block.content, raw, imageEnv, tokens)
    for (const token of tokens) {
      const label = token.meta?.label
      if (token.type === 'image' && typeof label === 'string') imageLabels.add(label)
    }
  }
  return { imageEnv, imageLabels, references }
}

export function renderPreviewMarkdown(source: string, dark: boolean, partText: string, part?: object) {
  void mathEngineVersion.value
  const refs = (part && definitions.get(part)) ?? partDefinitions(partText)
  if (part) definitions.set(part, refs)
  const env = { ...refs, mathColor: dark ? colors.dark.text : colors.light.text }
  const tokens = preview.parse(source, env)
  const images: PreviewAnchor[] = []
  for (const token of tokens) {
    if (token.type === 'inline') token.children = prepareInline(token.children ?? [], images)
  }
  if (!images.length) return { html: renderMarkdown(source, dark), images }
  const html = markdown.renderer.render(tokens, markdown.options, env)
  return { html, images }
}
