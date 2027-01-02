import { beforeEach, describe, expect, it } from 'vitest'
import {
  MermaidLruCache,
  completeMermaidPrefix,
  mermaidCache,
  postProcessMermaidSvg,
  renderMermaidSvg,
  safeMermaidExport,
  type MermaidThemeColors,
} from './render.ts'

const LIGHT_THEME: MermaidThemeColors = {
  bg: '#ffffff',
  fg: '#1d1d1f',
  line: '#222222',
  accent: '#356889',
  muted: '#6b6d75',
  surface: '#f1f1ef',
  surfaceAlt: '#e7e7e4',
  border: '#c8c8c4',
  error: '#d23f45',
  fontFamily: 'Inter, sans-serif',
  fontFamilyMono: 'JetBrains Mono, monospace',
}

const DARK_THEME: MermaidThemeColors = {
  bg: '#16171a',
  fg: '#e6e6e9',
  line: '#d0d0d5',
  accent: '#7aa2f7',
  muted: '#8e909a',
  surface: '#1f2024',
  surfaceAlt: '#292a2f',
  border: '#2d2f35',
  error: '#ec6f73',
  fontFamily: 'Inter, sans-serif',
  fontFamilyMono: 'JetBrains Mono, monospace',
}

describe('postProcessMermaidSvg', () => {
  it('replaces private and pele CSS variables and removes --_* declarations', () => {
    const raw =
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50" ' +
      'style="max-width:100%;height:auto;--_bg:var(--pele-bg,#fff);--_fg:var(--pele-fg,#000);--_r:var(--pele-radius,4px);--_tw:var(--pele-title-weight,bold)">' +
      '<rect fill="var(--_s)" stroke="var(--_b)" style="rx:var(--_r)" />' +
      '<path stroke="var(--_l)" fill="var(--_c)" />' +
      '<circle fill="var(--_a)" stroke="var(--pele-critical,#e45756)" />' +
      '<circle fill="var(--pele-series-1,#4c78a8)" />' +
      '<text fill="var(--_m)" font-family="var(--_fm)" font-weight="var(--_hw)">--_keep:text</text>' +
      '<text font-weight="var(--_w)">bold</text>' +
      '</svg>'

    const out = postProcessMermaidSvg(raw, LIGHT_THEME)

    expect(out).not.toContain('var(--_')
    expect(out).not.toContain('var(--pele-')
    expect(out).not.toContain('--_bg:')
    expect(out).not.toContain('--_fg:')
    expect(out).toContain('max-width:100%;height:auto')
    expect(out).toContain(`fill="${LIGHT_THEME.surface}"`)
    expect(out).toContain(`stroke="${LIGHT_THEME.border}"`)
    expect(out).toContain(`stroke="${LIGHT_THEME.line}"`)
    expect(out).toContain(`fill="${LIGHT_THEME.accent}"`)
    expect(out).toContain(`fill="${LIGHT_THEME.surfaceAlt}"`)
    expect(out).toContain(`stroke="${LIGHT_THEME.error}"`)
    expect(out).toContain('fill="#4c78a8"')
    expect(out).toContain(`fill="${LIGHT_THEME.muted}"`)
    expect(out).toContain(`font-family="${LIGHT_THEME.fontFamilyMono}"`)
    expect(out).toContain('font-weight="bold"')
    expect(out).toContain('--_keep:text')
  })

  it('computes sRGB color-mix expressions and preserves malformed ones', () => {
    const raw =
      '<svg xmlns="http://www.w3.org/2000/svg">' +
      '<rect fill="color-mix(in srgb, #ff0000 50%, #0000ff)" />' +
      '<rect fill="color-mix(in srgb, #fff 25%, #000)" />' +
      '<rect fill="color-mix(in srgb, #ff0000 50%, transparent)" />' +
      '<rect fill="color-mix(in srgb, var(--_a) 50%, var(--_bg))" />' +
      '<rect fill="color-mix(in srgb, badcolor 50%, #000)" />' +
      '<rect fill="color-mix(in srgb, #ff0000 150%, #000)" />' +
      '</svg>'

    const out = postProcessMermaidSvg(raw, LIGHT_THEME)

    expect(out).toContain('fill="#800080"')
    expect(out).toContain('fill="#404040"')
    expect(out).toContain('fill="#ff8080"')
    expect(out).toContain('fill="#f3f3f2"')
    expect(out).toContain('fill="color-mix(in srgb, badcolor 50%, #000)"')
    expect(out).toContain('fill="color-mix(in srgb, #ff0000 150%, #000)"')
  })

  it('converts style="rx:Npx" to rx/ry attributes and ensures root svg font attributes', () => {
    const raw =
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">' +
      '<rect x="0" y="0" width="10" height="10" style="rx:4px" />' +
      '<rect x="1" y="1" width="8" height="8" style="rx:8px;fill:#fff;" />' +
      '</svg>'

    const out = postProcessMermaidSvg(raw, LIGHT_THEME)

    expect(out).toContain('<rect x="0" y="0" width="10" height="10" rx="4" ry="4" />')
    expect(out).toContain('<rect x="1" y="1" width="8" height="8" style="fill:#fff" rx="8" ry="8" />')
    expect(out).toContain(`font-family="${LIGHT_THEME.fontFamily}"`)
    expect(out).toContain('font-size="16"')
    expect(out).toContain(`<rect width="100%" height="100%" fill="${LIGHT_THEME.bg}" />`)
  })
})

describe('renderMermaidSvg', () => {
  beforeEach(() => {
    mermaidCache.clear()
  })

  it('returns an error for empty source', () => {
    expect(renderMermaidSvg('   \n  ', LIGHT_THEME)).toEqual({
      ok: false,
      error: 'Empty diagram',
    })
  })

  it('renders a flowchart with Chinese labels to a post-processed SVG and dataUrl', () => {
    const result = renderMermaidSvg('flowchart TD\n  A[开始] --> B[结束]', LIGHT_THEME)
    expect(result.ok).toBe(true)
    if (!result.ok) return

    expect(result.width).toBeGreaterThan(0)
    expect(result.height).toBeGreaterThan(0)
    expect(result.svg).toContain('<svg')
    expect(result.svg).toContain('开始')
    expect(result.svg).toContain('结束')
    expect(result.svg).not.toContain('var(--_')
    expect(result.svg).not.toContain('style="rx:')
    expect(result.svg).toMatch(/<svg\b[^>]*\swidth="\d+"/)
    expect(result.svg).toMatch(/<svg\b[^>]*\sheight="\d+"/)
    expect(result.dataUrl.startsWith('data:image/svg+xml;charset=utf-8,')).toBe(true)
    expect(decodeURIComponent(result.dataUrl.slice('data:image/svg+xml;charset=utf-8,'.length))).toBe(
      result.svg,
    )
  })

  it('renders a sequence diagram', () => {
    const result = renderMermaidSvg('sequenceDiagram\n  Alice->>Bob: Hello', LIGHT_THEME)
    expect(result.ok).toBe(true)
    if (!result.ok) return

    expect(result.svg).toContain('Alice')
    expect(result.svg).toContain('Bob')
    expect(result.svg).toContain('Hello')
    expect(result.svg).not.toContain('var(--_')
  })

  it('returns ok: false without throwing on invalid Mermaid syntax', () => {
    const result = renderMermaidSvg('not a valid mermaid diagram %%%%', LIGHT_THEME)
    expect(result.ok).toBe(false)
    if (result.ok) return

    expect(result.error.length).toBeGreaterThan(0)
  })

  it('caches rendered diagrams per theme and evicts LRU entries', () => {
    const first = renderMermaidSvg('flowchart LR\n  A --> B', LIGHT_THEME)
    const second = renderMermaidSvg('flowchart LR\n  A --> B', LIGHT_THEME)
    expect(first).toBe(second)

    const dark = renderMermaidSvg('flowchart LR\n  A --> B', DARK_THEME)
    expect(dark).not.toBe(first)
    expect(dark.ok).toBe(true)
    if (dark.ok) {
      expect(dark.svg).toContain(DARK_THEME.surface)
    }

    const lru = new MermaidLruCache<number>(2)
    lru.set('a', 1)
    lru.set('b', 2)
    expect(lru.get('a')).toBe(1)
    lru.set('c', 3)
    expect(lru.size).toBe(2)
    expect(lru.get('b')).toBeUndefined()
    expect(lru.get('a')).toBe(1)
    expect(lru.get('c')).toBe(3)
  })

  it('reads existing cache hits without writing to cache when cache is false', () => {
    const uncachedSource = 'flowchart LR\n  X --> Y'
    const first = renderMermaidSvg(uncachedSource, LIGHT_THEME, { cache: false })
    expect(first.ok).toBe(true)
    expect(mermaidCache.size).toBe(0)

    const cached = renderMermaidSvg(uncachedSource, LIGHT_THEME)
    expect(cached.ok).toBe(true)
    expect(mermaidCache.size).toBe(1)

    const hit = renderMermaidSvg(uncachedSource, LIGHT_THEME, { cache: false })
    expect(hit).toBe(cached)
    expect(mermaidCache.size).toBe(1)
  })
})

describe('completeMermaidPrefix', () => {
  const vectors: ReadonlyArray<readonly [string, string, string]> = [
    ['no newline skips', 'a', ''],
    ['header only after trim skips', 'graph TD\nA-->B', ''],
    ['header plus at least one complete statement renders prefix', 'graph TD\nA-->B\nC', 'graph TD\nA-->B'],
    ['blank line after header still skips', 'graph TD\n\nA', ''],
    ['single non-empty line before blank lines skips', 'a\n\nb', ''],
  ]

  it.each(vectors)('%s', (_name, input, expected) => {
    expect(completeMermaidPrefix(input)).toBe(expected)
  })
})

describe('safeMermaidExport', () => {
  it('sanitizes real pele flowchart with CJK labels and sequence diagram into clean static SVG', () => {
    const flow = renderMermaidSvg('flowchart TD\n  A[开始] --> B[结束]', LIGHT_THEME, { cache: false })
    expect(flow.ok).toBe(true)
    if (!flow.ok) return
    const safeFlow = safeMermaidExport(flow.svg)
    expect(safeFlow).toBeDefined()
    expect(safeFlow).toContain('xmlns="http://www.w3.org/2000/svg"')
    expect(safeFlow).toContain('开始')
    expect(safeFlow).toContain('结束')
    expect(safeFlow).not.toContain('style=')
    expect(safeFlow).not.toContain('<script')
    expect(safeFlow).not.toContain('xmlns=""')

    const seq = renderMermaidSvg('sequenceDiagram\n  Alice->>Bob: 你好\n  Bob-->>Alice: 收到', DARK_THEME, {
      cache: false,
    })
    expect(seq.ok).toBe(true)
    if (!seq.ok) return
    const safeSeq = safeMermaidExport(seq.svg)
    expect(safeSeq).toBeDefined()
    expect(safeSeq).toContain('Alice')
    expect(safeSeq).toContain('你好')
    expect(safeSeq).not.toContain('style=')
  })

  it('preserves valid same-document marker and gradient references and converts safe inline styles', () => {
    const input = [
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80" width="120" height="80"',
      ' style="max-width:100%;height:auto;color:#111;font:14px sans-serif;font-family:Inter, sans-serif;text-transform:none">',
      '  <defs>',
      '    <marker id="arrow" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto">',
      '      <path d="M 0 0 L 10 5 L 0 10 z" fill="#222" />',
      '    </marker>',
      '    <linearGradient id="g1" x1="0%" y1="0%" x2="100%" y2="0%">',
      '      <stop offset="0%" style="stop-color:#356889;stop-opacity:0.9" />',
      '      <stop offset="100%" stop-color="#7aa2f7" />',
      '    </linearGradient>',
      '  </defs>',
      '  <rect x="4" y="4" width="112" height="72" style="fill:url(#g1);rx:6px" />',
      '  <path d="M 10 40 L 100 40" stroke="#222" marker-end="url(#arrow)" />',
      '  <text x="60" y="30" xml:space="preserve" style="text-decoration:underline;font-weight:bold">Hi</text>',
      '</svg>',
    ].join('\n')

    const out = safeMermaidExport(input)
    expect(out).toBeDefined()
    expect(out).not.toContain('style=')
    expect(out).toContain('fill="url(#g1)"')
    expect(out).toContain('marker-end="url(#arrow)"')
    expect(out).toContain('rx="6"')
    expect(out).toContain('stop-color="#356889"')
    expect(out).toContain('text-decoration="underline"')
    expect(out).toContain('font-weight="bold"')
    expect(out).toContain('xml:space="preserve"')
  })

  it('rejects DTD, scripts, events, animations, external URLs, dangling refs, and unsafe CSS', () => {
    const rejected = [
      '<!DOCTYPE svg [<!ENTITY xxe "bad">]><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><text>&xxe;</text></svg>',
      '<?xml-stylesheet type="text/css" href="https://evil.invalid/a.css"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"/>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><script>alert(1)</script></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" onload="alert(1)"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><animate attributeName="x" from="0" to="10" dur="1s"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><foreignObject width="10" height="10"><div>x</div></foreignObject></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><image href="https://evil.invalid/a.png" width="10" height="10"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><a href="https://evil.invalid"><rect width="10" height="10"/></a></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M0 0 L10 10" marker-end="url(#missing)"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="url(https://evil.invalid/g.svg#g)"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" style="background:url(https://evil.invalid/x.png)"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://evil.invalid" viewBox="0 0 10 10"><x:rect/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" style="fill:var(--_bg)"/></svg>',
    ]
    for (const sample of rejected) {
      expect(safeMermaidExport(sample)).toBeUndefined()
    }
  })
})
