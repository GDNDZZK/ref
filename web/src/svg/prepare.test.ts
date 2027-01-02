import { describe, expect, it } from 'vitest'
import { completeSvgStreamingPrefix, prepareSvgPreview } from './prepare.ts'

const SAMPLE_SVG = [
  '<svg viewBox="-10 0 360 120">',
  '  <defs>',
  '    <style>',
  "      .title { fill:#f0f0f2; font-family:'Noto Sans CJK SC', sans-serif; font-size:20px; font-weight:700; text-anchor:middle; }",
  '      .note { fill:rgba(255,255,255,0.88); }',
  '    </style>',
  '    <linearGradient id="g"><stop offset="0" stop-color="#325aaf"/><stop offset="1" stop-color="#69429a"/></linearGradient>',
  '  </defs>',
  '  <rect x="10" y="8" width="320" height="50" rx="8" fill="url(#g)"/>',
  '  <text x="170" y="40" class="title">中文标题</text>',
  '  <text x="170" y="90" class="note" text-anchor="middle">半透明说明</text>',
  '</svg>',
].join('\n')

function parseOutput(svg: string): Document {
  return new DOMParser().parseFromString(svg, 'image/svg+xml')
}

describe('prepareSvgPreview', () => {
  it('normalizes the synthetic sample with namespace, dimensions, styles, gradient, and alpha', (): void => {
    const result = prepareSvgPreview(SAMPLE_SVG)
    expect(result.ok).toBe(true)
    if (!result.ok) return

    expect(result.width).toBe(360)
    expect(result.height).toBe(120)
    expect(result.svg).toContain('xmlns="http://www.w3.org/2000/svg"')
    expect(result.svg).not.toContain('xmlns=""')
    expect(result.svg).not.toContain('<style')
    expect(result.svg).not.toContain('style=')
    expect(result.svg).not.toContain('class=')

    const doc = parseOutput(result.svg)
    const root = doc.documentElement
    expect(root.tagName).toBe('svg')
    expect(root.getAttribute('viewBox')).toBe('-10 0 360 120')
    expect(root.getAttribute('width')).toBe('360')
    expect(root.getAttribute('height')).toBe('120')

    const rect = doc.querySelector('rect')
    expect(rect?.getAttribute('fill')).toBe('url(#g)')

    const texts = Array.from(doc.querySelectorAll('text'))
    expect(texts).toHaveLength(2)
    expect(texts[0]?.textContent).toBe('中文标题')
    expect(texts[0]?.getAttribute('fill')).toBe('#f0f0f2')
    expect(texts[0]?.getAttribute('font-weight')).toBe('700')
    expect(texts[0]?.getAttribute('font-size')).toBe('20px')
    expect(texts[0]?.getAttribute('text-anchor')).toBe('middle')

    expect(texts[1]?.textContent).toBe('半透明说明')
    expect(texts[1]?.getAttribute('fill')).toBe('#ffffff')
    expect(texts[1]?.getAttribute('fill-opacity')).toBe('0.88')
    expect(texts[1]?.getAttribute('text-anchor')).toBe('middle')
  })

  it('derives missing dimensions, synthesizes viewBox, and handles BOM, UTF-8 XML decl, comments, and CDATA', (): void => {
    const widthOnly = prepareSvgPreview(
      '<svg viewBox="0 0 200 100" width="400"><rect width="200" height="100"/></svg>',
    )
    expect(widthOnly).toMatchObject({ ok: true, width: 400, height: 200 })

    const heightOnly = prepareSvgPreview(
      '<svg viewBox="0 0 200 100" height="50px"><rect width="200" height="100"/></svg>',
    )
    expect(heightOnly).toMatchObject({ ok: true, width: 100, height: 50 })

    const percentRoot = prepareSvgPreview(
      '<svg viewBox="0 0 180 90" width="100%" height="100%"><circle cx="45" cy="45" r="20"/></svg>',
    )
    expect(percentRoot).toMatchObject({ ok: true, width: 180, height: 90 })
    const noViewBox = prepareSvgPreview(
      [
        '\uFEFF<?xml version="1.0" encoding="UTF-8"?><!-- drop me -->',
        '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"',
        ' width="120" height="60">',
        '<text x="10" y="20">A &amp; B <![CDATA[<raw>]]> &#65; &#x42;</text></svg>',
      ].join(''),
    )
    expect(noViewBox.ok).toBe(true)
    if (!noViewBox.ok) return
    expect(noViewBox.width).toBe(120)
    expect(noViewBox.height).toBe(60)
    expect(noViewBox.svg).toContain('viewBox="0 0 120 60"')
    expect(noViewBox.svg).not.toContain('drop me')
    expect(noViewBox.svg).not.toContain('xmlns:xlink')
    const doc = parseOutput(noViewBox.svg)
    expect(doc.querySelector('text')?.textContent).toBe('A & B <raw> A B')
  })

  it('resolves CSS specificity, font shorthand, rgba alpha multiplication, and inherited opacity without double-multiplying', (): void => {
    const svg = [
      '<svg viewBox="0 0 200 100">',
      '  <style>',
      '    rect { fill: #111111; }',
      '    .box { fill: #222222; }',
      "    rect.box { fill: rgba(255, 255, 255, 0.88); font: bold 14px 'Noto Sans', sans-serif; }",
      '  </style>',
      '  <g opacity="0.7" fill-opacity="0.5">',
      '    <rect class="box" width="50" height="50"/>',
      '  </g>',
      '  <g fill="rgba(255, 255, 255, 0.5)">',
      '    <rect id="inherits" width="10" height="10"/>',
      '    <rect id="overrides" fill="#ff0000" width="10" height="10"/>',
      '  </g>',
      '  <defs>',
      '    <radialGradient id="rg"><stop offset="50%" stop-color="rgba(16, 32, 48, 0.5)" stop-opacity="0.5"/></radialGradient>',
      '  </defs>',
      '  <circle cx="100" cy="50" r="20" fill="url(#rg)" style="stroke: #abcdef; stroke-width: 2px"/>',
      '</svg>',
    ].join('\n')

    const result = prepareSvgPreview(svg)
    expect(result.ok).toBe(true)
    if (!result.ok) return

    const doc = parseOutput(result.svg)
    const groups = Array.from(doc.querySelectorAll('g'))
    expect(groups[0]?.getAttribute('opacity')).toBe('0.7')

    const box = groups[0]?.querySelector('rect')
    expect(box?.getAttribute('fill')).toBe('#ffffff')
    expect(box?.getAttribute('fill-opacity')).toBe('0.44')
    expect(box?.getAttribute('font-weight')).toBe('bold')
    expect(box?.getAttribute('font-size')).toBe('14px')

    const inheritsRect = doc.querySelector('#inherits')
    expect(inheritsRect?.getAttribute('fill-opacity')).toBeNull()
    const overridesRect = doc.querySelector('#overrides')
    expect(overridesRect?.getAttribute('fill')).toBe('#ff0000')
    expect(overridesRect?.getAttribute('fill-opacity')).toBe('1')

    const stop = doc.querySelector('stop')
    expect(stop?.getAttribute('stop-color')).toBe('#102030')
    expect(stop?.getAttribute('stop-opacity')).toBe('0.25')

    const circle = doc.querySelector('circle')
    expect(circle?.getAttribute('fill')).toBe('url(#rg)')
    expect(circle?.getAttribute('stroke')).toBe('#abcdef')
    expect(circle?.getAttribute('stroke-width')).toBe('2')
  })

  it.each<[string, string]>([
    ['empty input', ''],
    ['NUL byte', '<svg viewBox="0 0 10 10">\u0000<rect width="5" height="5"/></svg>'],
    ['non-UTF-8 encoding', '<?xml version="1.0" encoding="ISO-8859-1"?><svg viewBox="0 0 10 10"/>'],
    ['DOCTYPE', '<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://evil"><svg viewBox="0 0 10 10"/>'],
    ['ENTITY', '<!ENTITY x "a"><svg viewBox="0 0 10 10"/>'],
    ['xml-stylesheet PI', '<?xml-stylesheet href="evil.css"?><svg viewBox="0 0 10 10"/>'],
    ['custom entity ref', '<svg viewBox="0 0 10 10"><text>&xxe;</text></svg>'],
    ['second root element', '<svg viewBox="0 0 10 10"/><svg viewBox="0 0 10 10"/>'],
    ['trailing text', '<svg viewBox="0 0 10 10"/>junk'],
    ['malformed XML', '<svg viewBox="0 0 10 10"><rect></svg>'],
    ['wrong root namespace', '<svg xmlns="http://www.w3.org/1999/xhtml" viewBox="0 0 10 10"/>'],
    ['subtree namespace rebind', '<svg viewBox="0 0 10 10"><g xmlns="http://www.w3.org/1999/xhtml"/></svg>'],
    ['prefixed root', '<svg:svg xmlns:svg="http://www.w3.org/2000/svg" viewBox="0 0 10 10"/>'],
    ['nested svg', '<svg viewBox="0 0 10 10"><svg viewBox="0 0 5 5"/></svg>'],
    ['script element', '<svg viewBox="0 0 10 10"><script>alert(1)</script></svg>'],
    ['onload handler', '<svg viewBox="0 0 10 10" onload="alert(1)"/>'],
    ['onclick handler', '<svg viewBox="0 0 10 10"><rect width="5" height="5" onClick="alert(1)"/></svg>'],
    ['foreignObject', '<svg viewBox="0 0 10 10"><foreignObject width="10" height="10"/></svg>'],
    ['anchor element', '<svg viewBox="0 0 10 10"><a href="https://example.com"><rect/></a></svg>'],
    ['image with http href', '<svg viewBox="0 0 10 10"><image href="https://example.com/a.png"/></svg>'],
    ['image with xlink:href', '<svg viewBox="0 0 10 10"><image xlink:href="/etc/passwd"/></svg>'],
    ['image with relative path', '<svg viewBox="0 0 10 10"><image href="./a.png"/></svg>'],
    ['image with UNC path', '<svg viewBox="0 0 10 10"><image href="\\\\server\\share\\a.png"/></svg>'],
    ['image with file URI', '<svg viewBox="0 0 10 10"><image href="file:///etc/passwd"/></svg>'],
    ['image with data URI', '<svg viewBox="0 0 10 10"><image href="data:image/png;base64,AA=="/></svg>'],
    ['image with qrc URI', '<svg viewBox="0 0 10 10"><image href="qrc:/icon.png"/></svg>'],
    ['use element', '<svg viewBox="0 0 10 10"><use href="#a"/></svg>'],
    ['filter element', '<svg viewBox="0 0 10 10"><filter id="f"/></svg>'],
    ['animate element', '<svg viewBox="0 0 10 10"><animate attributeName="x" from="0" to="10"/></svg>'],
    ['set element', '<svg viewBox="0 0 10 10"><set attributeName="x" to="10"/></svg>'],
    ['xml:base attribute', '<svg viewBox="0 0 10 10" xml:base="https://evil.test/"/>'],
    ['external url() fill', '<svg viewBox="0 0 10 10"><rect fill="url(https://evil.test/#g)"/></svg>'],
    ['missing gradient ref', '<svg viewBox="0 0 10 10"><rect fill="url(#missing)"/></svg>'],
    [
      'duplicate gradient id',
      '<svg viewBox="0 0 10 10"><defs><linearGradient id="g"/><linearGradient id="g"/></defs><rect fill="url(#g)"/></svg>',
    ],
    [
      'gradient inheritance href',
      '<svg viewBox="0 0 10 10"><defs><linearGradient id="a"/><linearGradient id="b" href="#a"/></defs></svg>',
    ],
    ['CSS @import', '<svg viewBox="0 0 10 10"><style>@import url("x.css");</style></svg>'],
    ['CSS @font-face', '<svg viewBox="0 0 10 10"><style>@font-face { font-family: x; }</style></svg>'],
    ['CSS escape obfuscation', '<svg viewBox="0 0 10 10"><style>.a { \\66 ill: red; }</style></svg>'],
    ['CSS comment', '<svg viewBox="0 0 10 10"><style>/* c */ .a { fill: red; }</style></svg>'],
    ['CSS var()', '<svg viewBox="0 0 10 10"><style>.a { fill: var(--x); }</style></svg>'],
    ['CSS !important', '<svg viewBox="0 0 10 10"><style>.a { fill: red !important; }</style></svg>'],
    ['CSS pseudo-class', '<svg viewBox="0 0 10 10"><style>rect:hover { fill: red; }</style></svg>'],
    ['CSS descendant selector', '<svg viewBox="0 0 10 10"><style>g rect { fill: red; }</style></svg>'],
    ['unsupported preserveAspectRatio', '<svg viewBox="0 0 10 10" preserveAspectRatio="xMidYMid slice"/>'],
    ['missing size and viewBox', '<svg><rect width="10" height="10"/></svg>'],
    ['zero width', '<svg width="0" height="10"><rect width="10" height="10"/></svg>'],
    ['negative height', '<svg width="10" height="-10"><rect width="10" height="10"/></svg>'],
    ['non-100% width', '<svg viewBox="0 0 10 10" width="50%" height="10"/>'],
    ['invalid viewBox unit', '<svg viewBox="0 0 10px 10"/>'],
    ['oversized width', '<svg viewBox="0 0 5000 100"/>'],
    ['excessive area', '<svg viewBox="0 0 4096 2049"/>'],
    ['extreme aspect ratio', '<svg viewBox="0 0 650 10"/>'],
    ['extreme transform scale', '<svg viewBox="0 0 10 10"><g transform="scale(2000)"><rect/></g></svg>'],
  ])('rejects %s', (_label, input): void => {
    expect(prepareSvgPreview(input).ok).toBe(false)
  })

  it('enforces UTF-8 byte, element, depth, CSS rule, and path limits', (): void => {
    // Multi-byte UTF-8 boundary (> 256 KiB bytes with < 256 KiB characters).
    const utf8Over = `<svg viewBox="0 0 10 10"><text>${'中'.repeat(90_000)}</text></svg>`
    expect(prepareSvgPreview(utf8Over)).toEqual({ ok: false, reason: 'limit' })

    // Nesting depth > 32.
    const deep = `<svg viewBox="0 0 10 10">${'<g>'.repeat(33)}<rect/>${'</g>'.repeat(33)}</svg>`
    expect(prepareSvgPreview(deep)).toEqual({ ok: false, reason: 'limit' })

    // Element count > 2048.
    const many = `<svg viewBox="0 0 10 10">${'<rect/>'.repeat(2049)}</svg>`
    expect(prepareSvgPreview(many)).toEqual({ ok: false, reason: 'limit' })

    // CSS rule count > 128.
    const rules = Array.from({ length: 129 }, (_, i) => `.c${i} { fill: #000; }`).join('\n')
    expect(prepareSvgPreview(`<svg viewBox="0 0 10 10"><style>${rules}</style></svg>`)).toEqual({
      ok: false,
      reason: 'limit',
    })

    // Path data > 64 KiB.
    const hugePath = `<svg viewBox="0 0 10 10"><path d="M0 0 ${'L1 1 '.repeat(14_000)}"/></svg>`
    expect(prepareSvgPreview(hugePath)).toEqual({ ok: false, reason: 'limit' })
  })

  it('rejects ReDoS-shaped rgb(), numeric suffixes, and transform attributes quickly', (): void => {
    const cases: readonly string[] = [
      `<svg viewBox="0 0 10 10"><rect fill="rgb(${' '.repeat(2500)}1, 2, 3)"/></svg>`,
      `<svg viewBox="0 0 10 10"><rect fill="rgba(${' '.repeat(40_000)}1, 2, 3, 1)"/></svg>`,
      `<svg viewBox="0 0 10 10"><rect x="${'1'.repeat(3000)}x" width="5" height="5"/></svg>`,
      `<svg viewBox="0 0 10 10"><rect stroke-width="${'9'.repeat(40_000)}pxx" width="5" height="5"/></svg>`,
      `<svg viewBox="0 0 10 10"><g transform="${'a'.repeat(3000)}"><rect/></g></svg>`,
      `<svg viewBox="0 0 10 10"><g transform="${'a'.repeat(40_000)}"><rect/></g></svg>`,
    ]
    const start = performance.now()
    for (const input of cases) {
      expect(prepareSvgPreview(input).ok).toBe(false)
    }
    expect(performance.now() - start).toBeLessThan(200)
  })

  it('rejects cumulative matrix/skew scale amplification and tiny viewBox rounding to zero', (): void => {
    expect(
      prepareSvgPreview('<svg viewBox="0 0 100 100"><g transform="skewX(89) skewY(89)"><rect/></g></svg>'),
    ).toEqual({ ok: false, reason: 'limit' })
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 100 100"><g transform="skewX(89)"><g transform="skewY(89)"><rect/></g></g></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 100 100"><g transform="matrix(1 0 40 1 0 0) matrix(1 40 0 1 0 0)"><rect/></g></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 0.5 0.5" width="100" height="100"><g transform="scale(10)"><rect/></g></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
    expect(
      prepareSvgPreview(
        '<svg width="100" height="100" viewBox="0 0 0.00001 0.00001"><rect width="0.00001" height="0.00001"/></svg>',
      ),
    ).toEqual({ ok: false, reason: 'invalid' })
    const validTransform = prepareSvgPreview(
      '<svg viewBox="0 0 100 100"><g transform="skewX(30) rotate(15)"><rect width="10" height="10"/></g></svg>',
    )
    expect(validTransform.ok).toBe(true)
  })

  it('computes transform matrices from formatted output parameters', (): void => {
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 100 100"><g transform="scale(0.00006)"><g transform="scale(1000)"><g transform="scale(1000)"><rect transform="scale(16)" width="1" height="1"/></g></g></g></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 100 100"><g transform="scale(0.00006) scale(1000) scale(1000) scale(16)"><rect width="1" height="1"/></g></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
  })

  it('uses uniform xMidYMid meet root scaling for viewBox-to-viewport transform', (): void => {
    const meetValid = prepareSvgPreview(
      '<svg width="1000" height="1000" viewBox="0 0 1 100"><g transform="scale(20)"><rect width="1" height="10"/></g></svg>',
    )
    expect(meetValid.ok).toBe(true)
    expect(
      prepareSvgPreview(
        '<svg width="1000" height="1000" viewBox="0 0 1 100"><g transform="scale(120)"><rect width="1" height="10"/></g></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
  })

  it('validates gradientTransform composed with referencing element CTM', (): void => {
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 100 100"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" gradientTransform="scale(100)"><stop offset="0" stop-color="#000"/><stop offset="1" stop-color="#fff"/></linearGradient></defs><rect transform="scale(200)" width="10" height="10" fill="url(#g)"/></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 100 100"><defs><style>.g { fill: url(#g); }</style><linearGradient id="g" gradientUnits="userSpaceOnUse" gradientTransform="scale(100)"><stop offset="0" stop-color="#000"/></linearGradient></defs><rect class="g" transform="scale(200)" width="10" height="10"/></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
    expect(
      prepareSvgPreview(
        '<svg viewBox="0 0 100 100"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" gradientTransform="scale(100)"><stop offset="0" stop-color="#000"/></linearGradient></defs><rect transform="scale(200)" style="stroke: url(#g)" width="10" height="10"/></svg>',
      ),
    ).toEqual({ ok: false, reason: 'limit' })
    const validGrad = prepareSvgPreview(
      '<svg viewBox="0 0 100 100"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" gradientTransform="scale(2)"><stop offset="0" stop-color="#000"/><stop offset="1" stop-color="#fff"/></linearGradient></defs><rect transform="scale(4)" width="10" height="10" fill="url(#g)"/></svg>',
    )
    expect(validGrad.ok).toBe(true)
  })
})

describe('completeSvgStreamingPrefix', () => {
  it('returns undefined until root has started, defs/style are closed, and a visible element exists', (): void => {
    expect(completeSvgStreamingPrefix('')).toBeUndefined()
    expect(completeSvgStreamingPrefix('<div>not svg</div>')).toBeUndefined()
    expect(completeSvgStreamingPrefix('<svg viewBox="0 0 100 100">')).toBeUndefined()
    expect(completeSvgStreamingPrefix('<svg viewBox="0 0 100 100"><defs><style>.a{fill:red}')).toBeUndefined()
    expect(
      completeSvgStreamingPrefix(
        '<svg viewBox="0 0 100 100"><defs><linearGradient id="g"><stop offset="0" stop-color="#000"/>',
      ),
    ).toBeUndefined()
    expect(
      completeSvgStreamingPrefix('<!DOCTYPE svg><svg viewBox="0 0 100 100"><rect width="10" height="10"/>'),
    ).toBeUndefined()
    expect(
      completeSvgStreamingPrefix(
        '<?xml-stylesheet href="a.css"?><svg viewBox="0 0 100 100"><rect width="10" height="10"/>',
      ),
    ).toBeUndefined()
  })

  it('truncates partial trailing tags, handles > inside quotes and comments, and closes nested groups', (): void => {
    const partial = [
      '<svg viewBox="0 0 200 100">',
      '  <!-- comment with > inside -->',
      '  <g>',
      '    <rect x="0" y="0" width="50" height="50" fill="#325aaf"/>',
      '    <rect x="60" y="0" data-note="a > b"',
    ].join('\n')

    const candidate = completeSvgStreamingPrefix(partial)
    expect(candidate).toBeDefined()
    expect(candidate).toContain('<rect x="0" y="0" width="50" height="50" fill="#325aaf"/>')
    expect(candidate).not.toContain('data-note')
    expect(candidate?.endsWith('</g></svg>')).toBe(true)

    const prepared = prepareSvgPreview(candidate!)
    expect(prepared.ok).toBe(true)

    // Unclosed comment at tail is dropped cleanly.
    const withUnclosedComment = '<svg viewBox="0 0 100 100"><circle cx="50" cy="50" r="20"/><!-- unclosed >'
    const fromComment = completeSvgStreamingPrefix(withUnclosedComment)
    expect(fromComment).toBe('<svg viewBox="0 0 100 100"><circle cx="50" cy="50" r="20"/></svg>')

    // Text becomes visible once </text> closes.
    expect(completeSvgStreamingPrefix('<svg viewBox="0 0 100 100"><text x="10" y="20">Hi')).toBeUndefined()
    const withText = completeSvgStreamingPrefix('<svg viewBox="0 0 100 100"><text x="10" y="20">Hi</text>')
    expect(withText).toBe('<svg viewBox="0 0 100 100"><text x="10" y="20">Hi</text></svg>')
  })

  it('keeps trial rendering safe when streaming prefix contains script or image elements', (): void => {
    const withScript = '<svg viewBox="0 0 100 100"><rect width="10" height="10"/><script>alert(1)</script>'
    const scriptCandidate = completeSvgStreamingPrefix(withScript)
    if (scriptCandidate !== undefined) {
      expect(prepareSvgPreview(scriptCandidate).ok).toBe(false)
    }

    const withImage =
      '<svg viewBox="0 0 100 100"><rect width="10" height="10"/><image href="https://evil.test/a.png"/>'
    const imageCandidate = completeSvgStreamingPrefix(withImage)
    if (imageCandidate !== undefined) {
      expect(prepareSvgPreview(imageCandidate).ok).toBe(false)
    }
  })
})
