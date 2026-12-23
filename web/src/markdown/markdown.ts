// Markdown -> HTML for assistant prose, reasoning and plain messages.
//
// CommonMark plus GFM tables, strikethrough, task lists and bare-URL autolinks (what Qt's
// GitHub dialect gives the GUI). Raw HTML in the source is shown as text, never rendered; only
// attribute-free inline formatting tags and <br> become markup (inlineTags.ts). The output
// carries no `style` attributes and no remote images, so it also passes a strict CSP:
// table alignment becomes a class, Markdown images become links, and math becomes SVG data URLs.

import MarkdownIt from 'markdown-it'
import type { Token } from 'markdown-it'
import { colors } from '../theme/generated/theme.ts'
import { cjkFriendlyPlugin } from './cjkFriendly.ts'
import { inlineTagsPlugin } from './inlineTags.ts'
import { mathEngineVersion, mathPlugin } from './math.ts'
const TASK_MARKER = /^\[([ xX])\] +/
const ALIGN_STYLE = /^text-align:\s*(left|center|right)$/

const markdown = new MarkdownIt({ html: false, linkify: true, typographer: false })
markdown.linkify.set({ fuzzyLink: false, fuzzyEmail: false })
markdown.use(cjkFriendlyPlugin)
markdown.use(mathPlugin)
markdown.use(inlineTagsPlugin)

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

// `- [x] done` -> a disabled checkbox in front of the item's text.
function taskLists(state: {
  tokens: Token[]
  Token: new (type: string, tag: string, nesting: 0 | 1 | -1) => Token
}): void {
  const { tokens } = state
  for (let i = 2; i < tokens.length; i++) {
    const inline = tokens[i]!
    const opensItemParagraph =
      inline.type === 'inline' &&
      tokens[i - 1]!.type === 'paragraph_open' &&
      tokens[i - 2]!.type === 'list_item_open'
    if (!opensItemParagraph) continue

    const first = inline.children?.[0]
    const marker = first?.type === 'text' ? TASK_MARKER.exec(first.content) : null
    if (!first || !marker) continue

    first.content = first.content.slice(marker[0].length)
    const checkbox = new state.Token('html_inline', '', 0)
    checkbox.content = `<input class="task-checkbox" type="checkbox" disabled${marker[1] === ' ' ? '' : ' checked'}> `
    inline.children!.unshift(checkbox)
    tokens[i - 2]!.attrJoin('class', 'task-list-item')
  }
}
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
