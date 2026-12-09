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
    expect(html).not.toMatch(/\sstyle=/i)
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

  it('renders single-line $$...$$ block formulas as MathML without style attributes', () => {
    const f1 = renderMarkdown(
      '$$\\sum_{k=0}^{63} 2^k = 2^{64} - 1 = 18{,}446{,}744{,}073{,}709{,}551{,}615 \\approx 1.8\\times10^{19}$$',
    )
    const f2 = renderMarkdown('$$\\frac{10^{303}}{1.8\\times10^{19}} \\approx 5.4\\times10^{283}$$')
    for (const html of [f1, f2]) {
      expect(html).toContain('<div class="math-block">')
      expect(html).toContain('<math')
      expect(html).toContain('display="block"')
      expect(html).not.toMatch(/\sstyle=/i)
    }
  })
  it('renders multi-line $$...$$ and \\[...\\] block formulas without interfering with fenced code', () => {
    const multiline = renderMarkdown('$$\n\\begin{aligned}\na &= b + c \\\\\nd &= e\n\\end{aligned}\n$$')
    expect(multiline).toContain('<div class="math-block">')
    expect(multiline).toContain('<math')
    expect(multiline).not.toMatch(/\sstyle=/i)

    const bracketSingle = renderMarkdown('\\[E = mc^2\\]')
    expect(bracketSingle).toContain('<div class="math-block">')
    expect(bracketSingle).toContain('<math')
    expect(bracketSingle).not.toMatch(/\sstyle=/i)

    const bracketMulti = renderMarkdown('\\[\n\\int_0^1 x^2 \\, dx = \\frac{1}{3}\n\\]')
    expect(bracketMulti).toContain('<div class="math-block">')
    expect(bracketMulti).toContain('<math')
    expect(bracketMulti).not.toMatch(/\sstyle=/i)

    const fenced = renderMarkdown('```tex\n$$x^2$$\n\\[y^2\\]\n```')
    expect(fenced).not.toContain('math-block')
    expect(fenced).not.toContain('<math')
    expect(fenced).toContain('$$x^2$$')
  })

  it('renders inline $...$ and \\(...\\) formulas while ignoring currency, shell vars, code, and escapes', () => {
    const inlineDollar = renderMarkdown('Given $x^2 + y^2 = z^2$ and $n=1$.')
    expect(inlineDollar).toContain('<span class="math-inline">')
    expect(inlineDollar).toContain('<math')
    expect(inlineDollar).not.toMatch(/\sstyle=/i)

    const inlineCjk = renderMarkdown('当$x > 0$时成立，($x$), $x$.')
    expect(inlineCjk).toContain('<span class="math-inline">')
    expect(inlineCjk).toContain('<math')
    expect(inlineCjk).toContain('当<span class="math-inline">')
    expect(inlineCjk).toContain('</span>时成立')

    const inlineParen = renderMarkdown('Compute \\(a + b = c\\) here.')
    expect(inlineParen).toContain('<span class="math-inline">')
    expect(inlineParen).toContain('<math')
    expect(inlineParen).not.toMatch(/\sstyle=/i)

    const currency = renderMarkdown('It costs $5 and $10 or $5-$10 today.')
    expect(currency).not.toContain('math-inline')
    expect(currency).not.toContain('<math')
    expect(currency).toContain('$5 and $10 or $5-$10')

    const shell = renderMarkdown('Echo $HOME and $HOME/$USER and $$ and $ x$ and $x $ and \\$y$.')
    expect(shell).not.toContain('math-inline')
    expect(shell).not.toContain('<math')
    expect(shell).toContain('$HOME')
    expect(shell).toContain('$HOME/$USER')
    expect(shell).toContain('$$')
    expect(shell).toContain('$y$')

    const code = renderMarkdown('Keep `$x$` literal in code.')
    expect(code).not.toContain('math-inline')
    expect(code).not.toContain('<math')
    expect(code).toContain('<code>$x$</code>')
  })

  it('falls back safely to escaped source on invalid LaTeX without style attributes', () => {
    const badBlock = renderMarkdown('$$\\frac{1}{$$')
    expect(badBlock).toContain('<div class="math-block">')
    expect(badBlock).toContain('$$\\frac{1}{$$')
    expect(badBlock).not.toContain('<math')
    expect(badBlock).not.toMatch(/\sstyle=/i)

    const badInline = renderMarkdown('Bad $\\frac{1}{$ inline')
    expect(badInline).toContain('<span class="math-inline">')
    expect(badInline).toContain('$\\frac{1}{$')
    expect(badInline).not.toContain('<math')
    expect(badInline).not.toMatch(/\sstyle=/i)
  })

  it('keeps math layout and overflow rules in base.css without stripping style guarantee', () => {
    const pmb = renderMarkdown('$$\\pmb{x} + \\fcolorbox{red}{blue}{y}$$')
    expect(pmb).toContain('<math')
    expect(pmb).not.toMatch(/\sstyle=/i)
    const baseCss = readFileSync(resolve(process.cwd(), 'src/styles/base.css'), 'utf8')
    expect(baseCss).toMatch(/\.prose\s+\.math-block\s*\{[^}]*overflow-x:\s*auto;/s)
    expect(baseCss).toMatch(/\.prose\s+\.math-inline\s*\{/)
  })
})
