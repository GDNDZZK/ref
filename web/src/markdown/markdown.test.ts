import { hash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { beforeAll, describe, expect, it } from 'vitest'
import { effectScope, nextTick, reactive } from 'vue'
import vectors from '../../../crates/proto/fixtures/markdown-images.json'
import { createAppI18n } from '../i18n/index.ts'
import { markdownImageId } from '../model/imagePreviews.ts'
import { colors } from '../theme/generated/theme.ts'
import { renderMarkdown, renderPreviewMarkdown } from './markdown.ts'
import { preloadMathEngine } from './math.ts'
import { useIncrementalMarkdown } from './useIncrementalMarkdown.ts'

describe('renderMarkdown', () => {
  it('keeps links, code and line breaks unchanged outside preview nodes', () => {
    const source = '`![code](skip)` <br> [报告](./report.pdf)'
    const baseline = renderMarkdown(source)
    expect(renderPreviewMarkdown(source, false, source).html).toBe(baseline)
    const mixed = `${source}\n\n![image](picture)`
    const { html, images } = renderPreviewMarkdown(mixed, false, mixed)
    expect(html).toContain(baseline)
    expect(images).toHaveLength(1)
  })

  it('preserves ordinary links and local reference text next to previews', () => {
    const link = '<br>\n[报告](https://example.invalid/)'
    const reference = '[报告][r]\n\n[r]: ./report.pdf'
    const source = `![x](pic)\n\n${link}\n\n${reference}\n\n![alt][i]\n\n[i]: ./pic.gif`
    const { html, images } = renderPreviewMarkdown(source, false, source)
    expect(html).toContain(renderMarkdown(link))
    expect(html).toContain(renderMarkdown(reference))
    expect(html).not.toContain('./pic.gif')
    expect(images.map((image) => image.src)).toEqual(['pic', './pic.gif'])
    const unsafe = '![x](pic)\n\n<br>\n<img src="![fake](skip)" onerror="alert(1)">'
    const result = renderPreviewMarkdown(unsafe, false, unsafe)
    expect(result.html).not.toContain('<img')
    expect(result.images).toHaveLength(1)
  })

  it('keeps standalone formatting tags inline and consumes only image definitions', () => {
    for (const tag of ['b', 'i', 'mark', 'sup', 'KBD']) {
      const link = `<${tag}>\n[报告](https://example.invalid/)\n</${tag}>`
      const mixed = `![x](pic)\n\n${link}`
      expect(renderPreviewMarkdown(mixed, false, mixed).html).toContain(renderMarkdown(link))
    }
    const literal = '<b onclick="x">\n![fake](skip)\n</b>'
    const ordinary = '[报告][r]\n\n[r]: ./report.pdf'
    const source = `![alt][i]\n\n${ordinary}\n[i]: ./pic.gif\n\n${literal}`
    const { html, images } = renderPreviewMarkdown(source, false, source)
    expect(html).toContain(renderMarkdown(ordinary))
    expect(html).not.toContain('./pic.gif')
    expect(html).not.toContain('<b onclick')
    expect(images.map((image) => image.src)).toEqual(['./pic.gif'])
  })

  it('preview destinations', () => {
    for (const { name, markdown, sources } of vectors) {
      const { html, images } = renderPreviewMarkdown(markdown, false, markdown)
      const actual = images.map((entry) => entry.src)
      expect(actual, name).toEqual(sources)
      expect(html).not.toContain('<img')
      for (const { src } of images) {
        const digest = hash('sha256', src)
        expect(markdownImageId('a:b', 2, src)).toBe(`a:b:m2:${digest}`)
      }
    }
    const source = '[before ![**bold** ![inner](skip)][r] after](https://page.example/)'
    const part = source + '\n\n```\n[r]: wrong\n```\n\n[r]: ./图.gif "标题"'
    const { html, images } = renderPreviewMarkdown(source, true, part)
    expect(images).toHaveLength(1)
    expect(images[0]).toEqual({
      src: './图.gif',
      title: '标题',
      alt: 'bold inner',
      outerHref: 'https://page.example/',
    })
    const host = document.createElement('div')
    host.innerHTML = html
    expect(host.querySelector('a [data-preview]')).toBeNull()
    expect(host.querySelectorAll('a[href="https://page.example/"]')).toHaveLength(2)
  })

  it('renders CommonMark', () => {
    expect(renderMarkdown('# Title\n\nSome *emphasis* and `code`.')).toBe(
      '<h1>Title</h1>\n<p>Some <em>emphasis</em> and <code>code</code>.</p>\n',
    )
  })

  it('shows raw HTML as text', () => {
    const html = renderMarkdown('<script>alert(1)</script>\n\n<span>x</span>')
    expect(html).not.toContain('<script>')
    expect(html).toContain('&lt;script&gt;')
    expect(html).not.toContain('<span>')
    expect(html).toContain('&lt;span&gt;')
  })

  it('renders bare <br> tags as line breaks', () => {
    expect(renderMarkdown('快速 / 深度思考<br>deepseek-flash')).toBe(
      '<p>快速 / 深度思考<br>\ndeepseek-flash</p>\n',
    )
    for (const tag of ['<br>', '<br/>', '<br />', '<BR>', '<Br >', '<br\t/>']) {
      expect(renderMarkdown(`a${tag}b`), tag).toBe('<p>a<br>\nb</p>\n')
    }
    expect(renderMarkdown('a<br><br>b')).toBe('<p>a<br>\n<br>\nb</p>\n')
    expect(renderMarkdown('a<br class="x">b')).toBe('<p>a&lt;br class=&quot;x&quot;&gt;b</p>\n')
    expect(renderMarkdown('a</br>b')).toBe('<p>a&lt;/br&gt;b</p>\n')
    expect(renderMarkdown('a<br/ >b')).toBe('<p>a&lt;br/ &gt;b</p>\n')
    expect(renderMarkdown('a<brx>b')).toBe('<p>a&lt;brx&gt;b</p>\n')
    expect(renderMarkdown('a<br\n>b')).not.toContain('<br>')
    expect(renderMarkdown('<br>')).toBe('<p><br>\n</p>\n')
  })

  it('renders attribute-free inline tags as formatting', () => {
    const cases: readonly (readonly [string, string])[] = [
      ['<b>粗</b><strong>体</strong>', '<p><strong>粗</strong><strong>体</strong></p>\n'],
      [
        '<i>a</i><em>b</em><u>c</u><ins>d</ins><s>e</s><del>f</del>',
        '<p><em>a</em><em>b</em><u>c</u><u>d</u><s>e</s><s>f</s></p>\n',
      ],
      ['x<sup>2</sup> H<sub>2</sub>O', '<p>x<sup>2</sup> H<sub>2</sub>O</p>\n'],
      [
        '<code>a*b*</code> <kbd>Ctrl</kbd>+<kbd>C</kbd> <mark>hi</mark>',
        '<p><code>a<em>b</em></code> <kbd>Ctrl</kbd>+<kbd>C</kbd> <mark>hi</mark></p>\n',
      ],
      ['<B>x</b>', '<p><strong>x</strong></p>\n'],
      ['<b><i>x</i></b>', '<p><strong><em>x</em></strong></p>\n'],
      ['<b>a\nb</b>', '<p><strong>a\nb</strong></p>\n'],
    ]
    for (const [input, expected] of cases) {
      const html = renderMarkdown(input)
      expect(html, input).toBe(expected)
      expect(html, input).not.toMatch(/<[a-z]+\s[^>]*style=/i)
    }

    const table = renderMarkdown('| a | b | c |\n|---|---|---|\n| <b>x</b> | <u>y | 快速<br>flash |')
    expect(table).toContain('<td><strong>x</strong></td>')
    expect(table).toContain('<td>&lt;u&gt;y</td>')
    expect(table).toContain('<td>快速<br>\nflash</td>')
    expect(table).not.toMatch(/<[a-z]+\s[^>]*style=/i)

    const link = renderMarkdown('[<b>a</b>](https://x.example)')
    expect(link).toContain('><strong>a</strong></a>')
    expect(link).not.toMatch(/<[a-z]+\s[^>]*style=/i)

    const list = renderMarkdown('- <b>a</b>')
    expect(list).toContain('<li><strong>a</strong></li>')
    expect(list).not.toMatch(/<[a-z]+\s[^>]*style=/i)
  })

  it('keeps unmatched, crossed, attributed and foreign tags literal', () => {
    const cases: readonly (readonly [string, string])[] = [
      ['hello <u>world', '<p>hello &lt;u&gt;world</p>\n'],
      ['</b> 把 <b> 改成 <strong>', '<p>&lt;/b&gt; 把 &lt;b&gt; 改成 &lt;strong&gt;</p>\n'],
      ['<b>x</strong>', '<p>&lt;b&gt;x&lt;/strong&gt;</p>\n'],
      ['<b><i>x</b></i>', '<p><strong>&lt;i&gt;x</strong>&lt;/i&gt;</p>\n'],
      ['**<b>x**</b>', '<p><strong>&lt;b&gt;x</strong>&lt;/b&gt;</p>\n'],
      ['<b>a\n\nb</b>', '<p>&lt;b&gt;a</p>\n<p>b&lt;/b&gt;</p>\n'],
      ['<b class="x">y</b>', '<p>&lt;b class=&quot;x&quot;&gt;y&lt;/b&gt;</p>\n'],
      ['<b onclick=alert(1)>y</b>', '<p>&lt;b onclick=alert(1)&gt;y&lt;/b&gt;</p>\n'],
      ['<mark style="color:red">y</mark>', '<p>&lt;mark style=&quot;color:red&quot;&gt;y&lt;/mark&gt;</p>\n'],
      ['<b >y</b>', '<p>&lt;b &gt;y&lt;/b&gt;</p>\n'],
      [
        '<script>x</script><span>y</span><a>z</a><div>w</div>',
        '<p>&lt;script&gt;x&lt;/script&gt;&lt;span&gt;y&lt;/span&gt;&lt;a&gt;z&lt;/a&gt;&lt;div&gt;w&lt;/div&gt;</p>\n',
      ],
      ['`<b>x</b>`', '<p><code>&lt;b&gt;x&lt;/b&gt;</code></p>\n'],
      ['```\n<b>x</b>\n```', '<pre><code>&lt;b&gt;x&lt;/b&gt;\n</code></pre>\n'],
      ['\\<b>x\\</b>', '<p>&lt;b&gt;x&lt;/b&gt;</p>\n'],
      ['&lt;b&gt;x&lt;/b&gt;', '<p>&lt;b&gt;x&lt;/b&gt;</p>\n'],
      ['<constructor>x</constructor>', '<p>&lt;constructor&gt;x&lt;/constructor&gt;</p>\n'],
    ]
    for (const [input, expected] of cases) {
      expect(renderMarkdown(input), input).toBe(expected)
    }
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

  it('opens links in a new tab without opener and previews destination URL in title', () => {
    expect(renderMarkdown('[a](https://example.com)')).toContain(
      '<a href="https://example.com" target="_blank" rel="noopener noreferrer" title="https://example.com">a</a>',
    )
  })

  it('overwrites attacker-crafted link titles with the real destination URL', () => {
    const html = renderMarkdown('[Bank](https://evil.example/phish "https://bank.example")')
    const host = document.createElement('div')
    host.innerHTML = html
    const anchor = host.querySelector('a')
    expect(anchor?.getAttribute('href')).toBe('https://evil.example/phish')
    expect(anchor?.getAttribute('title')).toBe('https://evil.example/phish')
    expect(html).not.toContain('https://bank.example')
  })

  it('links bare URLs but not bare domains', () => {
    expect(renderMarkdown('see https://example.com/x now')).toContain('<a href="https://example.com/x"')
    expect(renderMarkdown('see example.com now')).not.toContain('<a ')
  })

  it('renders GFM strikethrough', () => {
    expect(renderMarkdown('~~gone~~')).toContain('<s>gone</s>')
  })

  it('keeps single tildes literal and strikes through only ~~ pairs', async () => {
    const range = 'R1~R14 清单 ... SQL-1~5 只读核查'
    expect(renderMarkdown(range)).toBe(`<p>${range}</p>\n`)
    expect(renderMarkdown('- R1~R14 与 SQL-1~5\n- ~~旧~~ 新')).toBe(
      '<ul>\n<li>R1~R14 与 SQL-1~5</li>\n<li><s>旧</s> 新</li>\n</ul>\n',
    )
    expect(renderMarkdown('`R1`~`R14` 与 `SQL-1`~`5`')).toBe(
      '<p><code>R1</code>~<code>R14</code> 与 <code>SQL-1</code>~<code>5</code></p>\n',
    )
    expect(renderMarkdown('范围：~5 到 10~。')).toBe('<p>范围：~5 到 10~。</p>\n')
    expect(renderMarkdown('“甲”~“乙”与“丙”~“丁”')).toBe('<p>“甲”~“乙”与“丙”~“丁”</p>\n')
    expect(renderMarkdown('~~旧~值~~')).toBe('<p><s>旧~值</s></p>\n')
    expect(renderMarkdown('**a ~b** c~')).toBe('<p><strong>a ~b</strong> c~</p>\n')
    expect(renderMarkdown('~a ~~b~ c~~')).toBe('<p>~a <s>b~ c</s></p>\n')
    expect(renderMarkdown('~~~\na~b~c\n~~~')).toBe('<pre><code>a~b~c\n</code></pre>\n')
    expect(renderMarkdown('\\~a\\~ \\~\\~b\\~\\~')).toBe('<p>~a~ ~~b~~</p>\n')
    const linkHtml = renderMarkdown('[a~b](https://x.example/~u/a~b)')
    expect(linkHtml).toContain('href="https://x.example/~u/a~b"')
    expect(linkHtml).not.toContain('<s>')
    await preloadMathEngine()
    const mathHtml = renderMarkdown('$a~b$ 与 $c~d$')
    expect(mathHtml).toContain('math-inline')
    expect(mathHtml).not.toContain('<s>')
  })

  it('renders tables inside a horizontal scroll wrapper with alignment classes instead of style attributes', () => {
    const html = renderMarkdown('| a | b |\n|:-:|--:|\n| 1 | 2 |')
    expect(html).toMatch(/<div class="table-wrap">\s*<table>/)
    expect(html).toMatch(/<\/table>\s*<\/div>/)
    expect(html).toContain('<th class="align-center">a</th>')
    expect(html).toContain('<td class="align-right">2</td>')
    expect(html).not.toMatch(/\sstyle=/i)
  })

  it('keeps block code preformatted and horizontally scrollable', () => {
    for (const [file, selector] of [
      ['src/components/CodeBlock.vue', /\.source\s*\{([^}]*)\}/],
      ['src/components/DiagramCard.vue', /\.source\s*\{([^}]*)\}/],
      ['src/styles/base.css', /\.prose\s+pre\s*\{([^}]*)\}/],
    ] as const) {
      const css = readFileSync(resolve(process.cwd(), file), 'utf8')
      const rule = css.match(selector)?.[1]
      expect(rule, file).toMatch(/white-space:\s*pre;/)
      expect(rule, file).toMatch(/overflow-wrap:\s*normal;/)
      expect(rule, file).toMatch(/overflow-x:\s*auto;/)
      expect(rule, file).toMatch(/max-width:\s*100%;/)
    }

    const host = document.createElement('div')
    host.innerHTML = renderMarkdown('      indented\n\n> ~~~\n>   nested\n> ~~~\n\n`inline`')
    expect(host.querySelector('pre > code')?.textContent).toBe('  indented\n')
    expect(host.querySelector('blockquote pre > code')?.textContent).toBe('  nested\n')
    expect(host.querySelector('p > code')?.textContent).toBe('inline')
    expect(host.querySelectorAll('pre')).toHaveLength(2)
  })

  it('keeps table columns readable with min-width and horizontal scroll in base.css', () => {
    const baseCss = readFileSync(resolve(process.cwd(), 'src/styles/base.css'), 'utf8')
    expect(baseCss).toMatch(/\.prose\s+\.table-wrap\s*\{[^}]*overflow-x:\s*auto;/s)
    expect(baseCss).toMatch(
      /\.prose\s+th,\s*\.prose\s+td\s*\{[^}]*min-width:\s*[^;]+;[^}]*overflow-wrap:\s*break-word;/s,
    )
  })

  it('styles kbd, mark and scripts from theme variables in base.css', () => {
    const baseCss = readFileSync(resolve(process.cwd(), 'src/styles/base.css'), 'utf8')
    expect(baseCss).toMatch(/\.prose\s+kbd\s*\{[^}]*var\(--code-background\)[^}]*var\(--border\)/s)
    expect(baseCss).toMatch(/\.prose\s+mark\s*\{[^}]*var\(--match-background\)/s)
    expect(baseCss).toMatch(/\.prose\s+sub,\s*\.prose\s+sup\s*\{[^}]*line-height:\s*0;/s)
  })

  it('renders task lists as disabled checkboxes', () => {
    const html = renderMarkdown('- [x] done\n- [ ] todo\n- plain')
    expect(html).toContain(
      '<li class="task-list-item"><input class="task-checkbox" type="checkbox" disabled checked> done</li>',
    )
    expect(html).toContain('<input class="task-checkbox" type="checkbox" disabled> todo')
    expect(html).toContain('<li>plain</li>')
  })

  it('renders extended tasks in prose and previews', (): void => {
    const source = [
      '- [ ] todo',
      '- [~]\t![one](https://example.org/1.png) **处理** [link](https://example.org/)',
      '- [X] done',
      '- [-]  [x] 取消 ![two][pic] <img src=x onerror="alert(1)">',
      '- plain',
      '',
      '[~]: https://example.org/shortcut',
      '[pic]: ./2.png',
    ].join('\n')
    const host = document.createElement('div')
    const preview = renderPreviewMarkdown(source, false, source)
    expect(preview.images.map((image) => image.src)).toEqual(['https://example.org/1.png', './2.png'])
    host.innerHTML = preview.html
    expect(host.querySelectorAll('[data-preview]')).toHaveLength(2)
    expect(host.querySelector('[data-preview="0"]')?.textContent).toBe('one')
    expect(host.querySelector('[data-preview="1"]')?.textContent).toBe('two')

    for (const html of [renderMarkdown(source), preview.html]) {
      host.innerHTML = html
      expect(host.querySelectorAll('li.task-list-item')).toHaveLength(4)
      expect(host.querySelectorAll('input')).toHaveLength(4)
      expect(host.querySelectorAll('input[type="checkbox"][disabled]')).toHaveLength(4)
      expect(host.querySelectorAll('input[checked]')).toHaveLength(1)
      expect(host.querySelector('input[checked]')?.parentElement?.textContent).toContain('done')
      for (const [status, label] of [
        ['progress', 'In progress'],
        ['cancelled', 'Cancelled'],
      ]) {
        const box = host.querySelector(`li.task-list-item > span.task-checkbox.task-${status}`)
        expect(box?.getAttribute('role')).toBe('img')
        expect(box?.getAttribute('aria-label')).toBe(label)
        expect(box?.querySelectorAll('input[aria-hidden="true"]')).toHaveLength(1)
      }
      expect(host.querySelector('strong')?.textContent).toBe('处理')
      expect(host.querySelector('a[href="https://example.org/"]')?.textContent).toBe('link')
      expect(host.querySelector('img, [onerror], [style], s, del')).toBeNull()
      expect(host.textContent).toContain('<img src=x onerror="alert(1)">')
      expect(host.textContent).toContain('[x] 取消')
      expect(host.textContent).not.toMatch(/\[[~-]\]/)
      expect(html).not.toContain('/shortcut')
    }

    createAppI18n(['zh-CN'])
    try {
      host.innerHTML = renderMarkdown('> 1. [~] 正在处理\n>    - [-] 不再执行')
      expect(host.querySelector('blockquote ol .task-progress')?.getAttribute('aria-label')).toBe('进行中')
      expect(host.querySelector('ol ul .task-cancelled')?.getAttribute('aria-label')).toBe('已取消')
    } finally {
      createAppI18n(['en'])
    }

    const css = readFileSync(resolve(process.cwd(), 'src/styles/base.css'), 'utf8')
    expect(css).toMatch(/\.prose \.task-checkbox\s*\{[^}]*vertical-align: middle;/)
    expect(css).toMatch(/span\.task-checkbox\s*\{[^}]*display: inline-flex;[^}]*pointer-events: none;/)
    expect(css).toMatch(/span\.task-checkbox > input\s*\{[^}]*margin: 0;/)
    expect(css).toMatch(/\.task-progress::after\s*\{[^}]*inset: 1px 50% 1px 1px;[^}]*var\(--text-muted\)/)
    expect(css).toMatch(/\.task-cancelled::after\s*\{[^}]*height: 2px;[^}]*var\(--text-muted\)/)
    expect(css).not.toMatch(/\.task-[^{]+\{[^}]*(?:animation|transition):/)
  })

  it('keeps non-task markers literal', (): void => {
    const source = [
      '[~] paragraph',
      '',
      '- middle [-] text',
      '- \\[~] escaped',
      '- [&#45;] entity',
      '- [~]foo',
      '- [?] unknown',
      '- [-]\t  \n  next line',
      '- [~](https://example.org/)',
      '- [-][ref]',
      '- ~~删除~~ and `[~] inline`',
      '- first paragraph\n\n  [-] second paragraph',
      '- ```\n  - [~] fenced\n  ```',
      '',
      '[ref]: https://example.org/ref',
    ].join('\n')
    const mixed = `![image](pic)\n\n${source}`
    for (const html of [renderMarkdown(source), renderPreviewMarkdown(mixed, false, mixed).html]) {
      expect(html).not.toMatch(/task-list-item|task-checkbox|<input/)
      expect(html).toContain('[~] paragraph')
      expect(html).toContain('middle [-] text')
      expect(html).toContain('[~]foo')
      expect(html).toContain('[~] escaped')
      expect(html).toContain('[-] entity')
      expect(html).toContain('[-] second paragraph')
      expect(html).toContain('>~</a>')
      expect(html).toContain('>-</a>')
      expect(html).toContain('<s>删除</s>')
      expect(html).toContain('<code>[~] inline</code>')
      expect(html).toContain('<pre><code>- [~] fenced')
    }
  })

  it('streams task markers like full rendering', async (): Promise<void> => {
    await preloadMathEngine()
    const state = reactive({ text: '', streaming: true, isDark: false })
    const scope = effectScope()
    const segments = scope.run(() => useIncrementalMarkdown(() => state))!
    async function compare(): Promise<string> {
      await nextTick()
      const html = segments.value.map((segment) => segment.html).join('')
      expect(html).toBe(renderMarkdown(state.text, state.isDark))
      return html
    }

    try {
      for (const char of '- [~] 内容') {
        state.text += char
        const html = await compare()
        expect(html.includes('task-progress')).toBe(state.text.includes('内'))
      }
      state.text = '- [-] 内容 $x$\n\n尾段'
      const light = await compare()
      expect(light).toContain('task-cancelled')
      expect(light).not.toContain('task-progress')
      expect(light).toContain('math-inline')
      state.isDark = true
      expect(await compare()).not.toBe(light)
      state.streaming = false
      await compare()
    } finally {
      scope.stop()
    }
  })

  it('turns images into links with destination URL preview title', () => {
    const html = renderMarkdown('![logo](https://example.com/a.png)')
    expect(html).toContain(
      '<a href="https://example.com/a.png" target="_blank" rel="noopener noreferrer" title="https://example.com/a.png">logo</a>',
    )
    expect(html).not.toContain('<img')

    const spoofed = renderMarkdown('![pic](https://evil.example/a.png "https://bank.example")')
    expect(spoofed).toContain('title="https://evil.example/a.png"')
    expect(spoofed).not.toContain('https://bank.example')
  })

  describe('math rendering', () => {
    const SVG_PREFIX = 'data:image/svg+xml;charset=utf-8,'

    function extractSvgPayloads(html: string): string[] {
      const host = document.createElement('div')
      host.innerHTML = html
      return [...host.querySelectorAll('img')]
        .map((img) => img.getAttribute('src') ?? '')
        .filter((src) => src.startsWith(SVG_PREFIX))
        .map((src) => decodeURIComponent(src.slice(SVG_PREFIX.length)))
    }

    beforeAll(async () => {
      await preloadMathEngine()
    })

    it('renders single-line $$...$$ block formulas as CSP-safe SVG images without style attributes', () => {
      const f1 = renderMarkdown(
        '$$\\sum_{k=0}^{63} 2^k = 2^{64} - 1 = 18{,}446{,}744{,}073{,}709{,}551{,}615 \\approx 1.8\\times10^{19}$$',
      )
      const f2 = renderMarkdown('$$\\frac{10^{303}}{1.8\\times10^{19}} \\approx 5.4\\times10^{283}$$')
      for (const html of [f1, f2]) {
        expect(html).toContain('<div class="math-block">')
        expect(html).toContain('<img class="math-block-svg"')
        expect(html).toContain(`src="${SVG_PREFIX}`)
        expect(html).not.toMatch(/\sstyle=/i)
        const svgs = extractSvgPayloads(html)
        expect(svgs).toHaveLength(1)
        expect(svgs[0]).toContain('<svg')
        expect(svgs[0]).toContain('xmlns="http://www.w3.org/2000/svg"')
        expect(svgs[0]).not.toMatch(/\sstyle=/i)
        expect(svgs[0]).not.toContain('currentColor')
        expect(svgs[0]).toContain(colors.light.text)
      }
    })

    it('uses light and dark foreground colors in rendered SVG math', () => {
      const lightHtml = renderMarkdown('$E = mc^2$', false)
      const darkHtml = renderMarkdown('$E = mc^2$', true)
      const [lightSvg] = extractSvgPayloads(lightHtml)
      const [darkSvg] = extractSvgPayloads(darkHtml)
      expect(lightSvg).toBeDefined()
      expect(darkSvg).toBeDefined()
      expect(lightSvg).toContain(colors.light.text)
      expect(lightSvg).not.toContain(colors.dark.text)
      expect(darkSvg).toContain(colors.dark.text)
      expect(darkSvg).not.toContain(colors.light.text)
    })

    it('renders multi-line $$...$$ and \\[...\\] block formulas including inside numbered lists without interfering with fenced code', () => {
      const multiline = renderMarkdown('$$\n\\begin{aligned}\na &= b + c \\\\\nd &= e\n\\end{aligned}\n$$')
      expect(multiline).toContain('<div class="math-block">')
      expect(multiline).toContain('<img class="math-block-svg"')
      expect(multiline).not.toMatch(/\sstyle=/i)

      const bracketSingle = renderMarkdown('\\[E = mc^2\\]')
      expect(bracketSingle).toContain('<div class="math-block">')
      expect(bracketSingle).toContain('<img class="math-block-svg"')
      expect(bracketSingle).not.toMatch(/\sstyle=/i)

      const bracketMulti = renderMarkdown('\\[\n\\int_0^1 x^2 \\, dx = \\frac{1}{3}\n\\]')
      expect(bracketMulti).toContain('<div class="math-block">')
      expect(bracketMulti).toContain('<img class="math-block-svg"')
      expect(bracketMulti).not.toMatch(/\sstyle=/i)

      const inNumberedList = renderMarkdown(
        [
          '1. First derivation:',
          '',
          '   $$',
          '   \\begin{aligned}',
          '   a &= b + c \\\\',
          '   d &= e',
          '   \\end{aligned}',
          '   $$',
          '',
          '2. Second derivation:',
          '',
          '   \\[',
          '   \\begin{aligned}',
          '   f &= g + h \\\\',
          '   i &= j',
          '   \\end{aligned}',
          '   \\]',
        ].join('\n'),
      )
      expect(inNumberedList).toContain('<ol>')
      expect(inNumberedList).toContain('<li>')
      expect(extractSvgPayloads(inNumberedList)).toHaveLength(2)
      expect(inNumberedList).not.toContain('$$')
      expect(inNumberedList).not.toContain('\\[')

      const fenced = renderMarkdown('```tex\n$$x^2$$\n\\[y^2\\]\n```')
      expect(fenced).not.toContain('math-block')
      expect(fenced).not.toContain('<img')
      expect(fenced).toContain('$$x^2$$')
    })

    it('renders inline $...$ and \\(...\\) formulas centered around y=-250 while ignoring currency, shell vars, code, and escapes', () => {
      const inlineDollar = renderMarkdown('Given $x^2 + y^2 = z^2$ and $n=1$.')
      expect(inlineDollar).toContain('<span class="math-inline">')
      expect(inlineDollar).toContain('<img class="math-inline-svg"')
      expect(inlineDollar).not.toMatch(/\sstyle=/i)
      const inlineSvgs = extractSvgPayloads(inlineDollar)
      expect(inlineSvgs).toHaveLength(2)
      for (const svg of inlineSvgs) {
        const vbMatch = /viewBox="([^"]+)"/.exec(svg)
        expect(vbMatch).not.toBeNull()
        const parts = vbMatch![1]!.split(/\s+/).map(Number)
        expect(parts).toHaveLength(4)
        expect(parts[1]! + parts[3]! / 2).toBeCloseTo(-250, 3)
      }

      const inlineCjk = renderMarkdown('当$x > 0$时成立，($x$), $x$.')
      expect(inlineCjk).toContain('<span class="math-inline">')
      expect(inlineCjk).toContain('<img class="math-inline-svg"')
      expect(inlineCjk).toContain('当<span class="math-inline">')
      expect(inlineCjk).toContain('</span>时成立')

      const inlineParen = renderMarkdown('Compute \\(a + b = c\\) here.')
      expect(inlineParen).toContain('<span class="math-inline">')
      expect(inlineParen).toContain('<img class="math-inline-svg"')
      expect(inlineParen).not.toMatch(/\sstyle=/i)

      const currency = renderMarkdown('It costs $5 and $10 or $5-$10 today.')
      expect(currency).not.toContain('math-inline')
      expect(currency).not.toContain('<img')
      expect(currency).toContain('$5 and $10 or $5-$10')

      const shell = renderMarkdown('Echo $HOME and $HOME/$USER and $$ and $ x$ and $x $ and \\$y$.')
      expect(shell).not.toContain('math-inline')
      expect(shell).not.toContain('<img')
      expect(shell).toContain('$HOME')
      expect(shell).toContain('$HOME/$USER')
      expect(shell).toContain('$$')
      expect(shell).toContain('$y$')

      const code = renderMarkdown('Keep `$x$` literal in code.')
      expect(code).not.toContain('math-inline')
      expect(code).not.toContain('<img')
      expect(code).toContain('<code>$x$</code>')
    })

    it('falls back safely to escaped source on invalid LaTeX without style attributes', () => {
      const badBlock = renderMarkdown('$$\\frac{1}{$$')
      expect(badBlock).toContain('<div class="math-block">')
      expect(badBlock).toContain('$$\\frac{1}{$$')
      expect(badBlock).not.toContain('<img')
      expect(badBlock).not.toContain('<svg')
      expect(badBlock).not.toMatch(/\sstyle=/i)

      const badInline = renderMarkdown('Bad $\\frac{1}{$ inline')
      expect(badInline).toContain('<span class="math-inline">')
      expect(badInline).toContain('$\\frac{1}{$')
      expect(badInline).not.toContain('<img')
      expect(badInline).not.toContain('<svg')
      expect(badInline).not.toMatch(/\sstyle=/i)
    })

    it('keeps math layout and SVG rules in base.css without style attributes', () => {
      const pmb = renderMarkdown('$$\\pmb{x} + \\fcolorbox{red}{blue}{y}$$')
      expect(pmb).toContain('<img class="math-block-svg"')
      expect(pmb).not.toMatch(/\sstyle=/i)
      const [svg] = extractSvgPayloads(pmb)
      expect(svg).toBeDefined()
      expect(svg).not.toMatch(/\sstyle=/i)
      const baseCss = readFileSync(resolve(process.cwd(), 'src/styles/base.css'), 'utf8')
      expect(baseCss).toMatch(/\.prose\s+\.math-block\s*\{[^}]*overflow-x:\s*auto;/s)
      expect(baseCss).toMatch(/\.prose\s+\.math-block-svg\s*\{[^}]*display:\s*block;/s)
      expect(baseCss).toMatch(/\.prose\s+\.math-inline\s*\{/)
      expect(baseCss).toMatch(/\.prose\s+\.math-inline-svg\s*\{[^}]*vertical-align:\s*middle;/s)
    })
  })

  describe('CJK-friendly emphasis', () => {
    it('renders bold around quoted CJK phrases and multiple adjacent quoted bolds', () => {
      expect(renderMarkdown('想要**“除浏览器外一切照常自动打开”**且不想被更新覆盖')).toBe(
        '<p>想要<strong>“除浏览器外一切照常自动打开”</strong>且不想被更新覆盖</p>\n',
      )
      expect(renderMarkdown('想要**“一”**和**“二”**吗')).toBe(
        '<p>想要<strong>“一”</strong>和<strong>“二”</strong>吗</p>\n',
      )
    })

    it('handles one-sided CJK punctuation across Chinese, Korean, Japanese, and mixed ASCII', () => {
      expect(renderMarkdown('**注意，**这里要改')).toBe('<p><strong>注意，</strong>这里要改</p>\n')
      expect(renderMarkdown('**这句话。**这句话')).toBe('<p><strong>这句话。</strong>这句话</p>\n')
      expect(renderMarkdown('**一，**二**三**')).toBe('<p><strong>一，</strong>二<strong>三</strong></p>\n')
      expect(renderMarkdown('**(이 문장)**이 문장')).toBe('<p><strong>(이 문장)</strong>이 문장</p>\n')
      expect(renderMarkdown('**この文。**この文')).toBe('<p><strong>この文。</strong>この文</p>\n')
      expect(renderMarkdown('a**「b」**c')).toBe('<p>a<strong>「b」</strong>c</p>\n')
    })

    it('supports single italic, triple bold-italic, and GFM strikethrough with CJK quotes', () => {
      expect(renderMarkdown('想要*“旧方案”*且保留')).toBe('<p>想要<em>“旧方案”</em>且保留</p>\n')
      expect(renderMarkdown('想要***“重要”***且保留')).toBe(
        '<p>想要<em><strong>“重要”</strong></em>且保留</p>\n',
      )
      expect(renderMarkdown('想要~~“旧方案”~~且保留')).toBe('<p>想要<s>“旧方案”</s>且保留</p>\n')
    })

    it('supports IVS, ambiguous quotes with U+FE01, and CJK pseudo-emoji', () => {
      expect(renderMarkdown('葛\u{E0101}**(a)**')).toBe('<p>葛\u{E0101}<strong>(a)</strong></p>\n')
      expect(renderMarkdown('**(\u{201D}\u{FE01}**a')).toBe('<p><strong>(\u{201D}\u{FE01}</strong>a</p>\n')
      expect(renderMarkdown('**(\u{201D}**a')).toBe('<p>**(\u{201D}**a</p>\n')
      expect(renderMarkdown('**a”\u{FE01}**b')).toBe('<p><strong>a”\u{FE01}</strong>b</p>\n')
      expect(renderMarkdown('**a”\u{FE00}**b')).toBe('<p>**a”\u{FE00}**b</p>\n')
      expect(renderMarkdown('**\u{2018}a\u{2019}\u{FE01}**b')).toBe(
        '<p><strong>\u{2018}a\u{2019}\u{FE01}</strong>b</p>\n',
      )
      expect(renderMarkdown('\u{201C}\u{FE01}**(a)**')).toBe('<p>\u{201C}\u{FE01}<strong>(a)</strong></p>\n')
      expect(renderMarkdown('x \u{FE01}**(a)**')).toBe('<p>x \u{FE01}**(a)**</p>\n')
      for (const ch of ['〰', '㊗', '㊙', '🈂', '🈷']) {
        expect(renderMarkdown(`a**${ch}**b`), ch).toBe(`<p>a<strong>${ch}</strong>b</p>\n`)
      }
    })

    it('preserves non-CJK CommonMark 0.31.2 delimiter rules', () => {
      expect(renderMarkdown('a**"b"**c')).toBe('<p>a**&quot;b&quot;**c</p>\n')
      expect(renderMarkdown('a*b*c')).toBe('<p>a<em>b</em>c</p>\n')
      expect(renderMarkdown('foo_bar_baz')).toBe('<p>foo_bar_baz</p>\n')
      expect(renderMarkdown('🚀**(a)**🚀')).toBe('<p>🚀<strong>(a)</strong>🚀</p>\n')
      expect(renderMarkdown('a**🚀**b')).toBe('<p>a**🚀**b</p>\n')
      expect(renderMarkdown('*a**「b」*')).toBe('<p><em>a**「b」</em></p>\n')
    })

    it('does not alter code spans, fenced blocks, escaped markers, link URLs, or inline math', async () => {
      expect(renderMarkdown('`想要**“一”**`')).toBe('<p><code>想要**“一”**</code></p>\n')
      expect(renderMarkdown('```\n想要**“一”**\n```')).toBe('<pre><code>想要**“一”**\n</code></pre>\n')
      expect(renderMarkdown('想要\\*\\*“一”\\*\\*吗')).toBe('<p>想要**“一”**吗</p>\n')
      expect(renderMarkdown('想要\\*“一”\\*吗')).toBe('<p>想要*“一”*吗</p>\n')
      expect(renderMarkdown('[想要**“一”**吗](https://example.com/a**b**c)')).toBe(
        '<p><a href="https://example.com/a**b**c" target="_blank" rel="noopener noreferrer" title="https://example.com/a**b**c">想要<strong>“一”</strong>吗</a></p>\n',
      )
      await preloadMathEngine()
      const mathHtml = renderMarkdown('想要**“$x^2$”**吗')
      expect(mathHtml).toContain('想要<strong>“<span class="math-inline"><img class="math-inline-svg"')
      expect(mathHtml).toContain('”</strong>吗')
    })
  })

  it('keeps raw SVG outside diagram fences inert', (): void => {
    const html = renderMarkdown('<svg onload="alert(1)"><rect width="10" height="10"/></svg>')
    const host = document.createElement('div')
    host.innerHTML = html
    expect(host.querySelector('svg')).toBeNull()
    expect(host.textContent).toContain('<svg onload="alert(1)">')
  })
})
