import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { renderMarkdown } from './markdown.ts'

describe('renderMarkdown', () => {
  it('renders CommonMark', () => {
    expect(renderMarkdown('# Title\n\nSome *emphasis* and `code`.')).toBe(
      '<h1>Title</h1>\n<p>Some <em>emphasis</em> and <code>code</code>.</p>\n',
    )
  })

  it('shows raw HTML as text', () => {
    const html = renderMarkdown('<script>alert(1)</script>\n\n<b>x</b>')
    expect(html).not.toContain('<script>')
    expect(html).toContain('&lt;script&gt;')
    expect(html).not.toContain('<b>')
  })

  it('refuses javascript: links', () => {
    expect(renderMarkdown('[x](javascript:alert(1))')).not.toContain('href')
  })

  it('links only http, https and mailto, in any letter case', () => {
    for (const href of ['HTTPS://example.com/a', 'http://example.com', 'Mailto:a@example.com']) {
      expect(renderMarkdown(`[x](${href})`)).toContain(`<a href="${href}"`)
    }
    for (const href of [
      'ftp://example.com/a',
      '//host/x',
      'ms-msdt:/id',
      'search-ms:query=x',
      'data:image/png;base64,AAAA',
      'file:///etc/passwd',
      'docs/readme.md',
      '/etc/passwd',
    ]) {
      const html = renderMarkdown(`[x](${href})`)
      expect(html, href).not.toContain('<a ')
      expect(html, href).not.toContain('href')
    }
  })

  it('opens links in a new tab without opener', () => {
    expect(renderMarkdown('[a](https://example.com)')).toContain(
      '<a href="https://example.com" target="_blank" rel="noopener noreferrer">a</a>',
    )
  })

  it('links bare URLs but not bare domains', () => {
    expect(renderMarkdown('see https://example.com/x now')).toContain('<a href="https://example.com/x"')
    expect(renderMarkdown('see example.com now')).not.toContain('<a ')
  })

  it('renders GFM strikethrough', () => {
    expect(renderMarkdown('~~gone~~')).toContain('<s>gone</s>')
  })

  it('renders tables inside a horizontal scroll wrapper with alignment classes instead of style attributes', () => {
    const html = renderMarkdown('| a | b |\n|:-:|--:|\n| 1 | 2 |')
    expect(html).toMatch(/<div class="table-wrap">\s*<table>/)
    expect(html).toMatch(/<\/table>\s*<\/div>/)
    expect(html).toContain('<th class="align-center">a</th>')
    expect(html).toContain('<td class="align-right">2</td>')
    expect(html).not.toContain('style=')
  })

  it('keeps table columns readable with min-width and horizontal scroll in base.css', () => {
    const baseCss = readFileSync(resolve(process.cwd(), 'src/styles/base.css'), 'utf8')
    expect(baseCss).toMatch(/\.prose\s+\.table-wrap\s*\{[^}]*overflow-x:\s*auto;/s)
    expect(baseCss).toMatch(
      /\.prose\s+th,\s*\.prose\s+td\s*\{[^}]*min-width:\s*[^;]+;[^}]*overflow-wrap:\s*break-word;/s,
    )
  })

  it('renders task lists as disabled checkboxes', () => {
    const html = renderMarkdown('- [x] done\n- [ ] todo\n- plain')
    expect(html).toContain(
      '<li class="task-list-item"><input class="task-checkbox" type="checkbox" disabled checked> done</li>',
    )
    expect(html).toContain('<input class="task-checkbox" type="checkbox" disabled> todo')
    expect(html).toContain('<li>plain</li>')
  })

  it('turns images into links', () => {
    expect(renderMarkdown('![logo](https://example.com/a.png)')).toContain(
      '<a href="https://example.com/a.png"',
    )
    expect(renderMarkdown('![logo](https://example.com/a.png)')).not.toContain('<img')
  })
})
