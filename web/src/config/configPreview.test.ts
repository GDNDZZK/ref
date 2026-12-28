import { describe, expect, it } from 'vitest'
import { MAX_CHARS } from '../highlight/highlighter.ts'
import { indentedConfigPreview, readConfig, updateVisual, visualRoundTripSafe } from './configPreview.ts'
import { setAt } from './jsonPatch.ts'
import { draftChanges, resetTarget } from './subscriptionEdits.ts'

describe('config source and preview', () => {
  it('indents tokens, not JS values, including duplicate keys, escapes and trailing commas', () => {
    const text = String.raw`{"k":[{},[],9007199254740993,-0,1.00e+03,],"k":"//\u0041\"{}",}`
    expect(indentedConfigPreview(`\uFEFF${text}\r\n`)).toBe(
      String.raw`{
  "k": [
    {},
    [],
    9007199254740993,
    -0,
    1.00e+03,
  ],
  "k": "//\u0041\"{}",
}`,
    )
    expect(visualRoundTripSafe(text)).toBe(false)
  })

  it.each([
    '{}',
    '[]',
    '{\n"a":1}',
    '{"a":/* inline */0}',
    '{"a":1}// comment',
    '{"a":1}/*',
    '{"a":,}',
    '{"a":1,,}',
    '{"a":true}false',
  ])('falls back to the original for case %#', (text) => {
    expect(indentedConfigPreview(text)).toBeUndefined()
  })

  it('applies separate input and output budgets without truncating', () => {
    const large = `{"x":"${'a'.repeat(2 * 1024 * 1024 - 8)}"}`
    expect(indentedConfigPreview(large)).toBeUndefined()
    expect(indentedConfigPreview(large + '\n')).toBeUndefined()
    const expanded = `{"a":[${'0,'.repeat(MAX_CHARS / 5)}]}`
    expect(indentedConfigPreview(expanded)).toBeUndefined()
    const deep = `{"x":${'['.repeat(500)}1${']'.repeat(500)}}`
    expect(indentedConfigPreview(deep)).toBeUndefined()
  })

  it('rejects lossy visual conversions but retains raw numeric and ordered changes', () => {
    expect(visualRoundTripSafe('{"x":9007199254740993}')).toBe(false)
    expect(visualRoundTripSafe('{"x":0.10000000000000001}')).toBe(false)
    expect(visualRoundTripSafe('{"x":1,"\\u0078":2}')).toBe(false)
    expect(visualRoundTripSafe('{"permission":{"z":true,"1":false}}')).toBe(false)
    expect(visualRoundTripSafe('{"x":1.00e+03, "y":-0,}')).toBe(true)
    const a = readConfig('{"x":9007199254740992,"delay":{"b":0,"a":1}}')
    const b = readConfig('{"x":9007199254740993,"delay":{"a":1,"b":0}}')
    expect(draftChanges(a, b, [])?.map((change) => change.path)).toEqual([['x'], ['delay']])
  })

  it('patches visual fields without rewriting unrelated JSONC or accessing inherited names', () => {
    const source = '\uFEFF{\r\n// keep\r\n"__proto__":{"a.b/c":null},"n":1.00e+03,"s":"\\u0061",}'
    const doc = readConfig(source)!
    const edited = setAt(doc.value, ['__proto__', 'a.b/c'], false)
    expect(updateVisual(doc, edited)).toBe(source.replace('null', 'false'))
    expect(Object.hasOwn(Object.prototype, 'a.b/c')).toBe(false)
    const changed = updateVisual(doc, setAt(setAt(edited, ['n'], undefined), ['extra'], 0))!
    expect(readConfig(changed)?.value).toEqual(setAt(setAt(edited, ['n'], undefined), ['extra'], 0))
    expect(changed).toContain('// keep\r\n')
  })

  it('patches only the renamed key token, including escaped non-final names and JSONC trivia', () => {
    const raw = [
      '{"provider":{',
      '  "\\u0041" /* label */ : {"x":1.00e3},',
      '  "B": { // sibling',
      '    "name":"\\u0062", "n":1.00e3,',
      '  },',
      '}}',
    ].join('\r\n')
    const doc = readConfig(raw)!
    const { A, B } = doc.value.provider as Record<string, unknown>
    const next = { provider: { 'C"': A, B } }
    expect(updateVisual(doc, next)).toBe(raw.replace('"\\u0041"', '"C\\""'))
    expect(updateVisual(doc, { provider: { A, C: B } })).toBe(raw.replace('"B"', '"C"'))
    expect(updateVisual(doc, { provider: { C: { x: 2 }, B } })).toBeUndefined()
    expect(updateVisual(doc, { provider: { A, C: {}, B } })).toBeUndefined()
  })

  it('moves whole ordered members without normalizing their numbers or names', () => {
    const doc = readConfig('{"delay":{"bash":1.00e3,"\\u002a":0.0},"x":-0}')!
    expect(updateVisual(doc, { delay: { '*': 0, bash: 1000 }, x: -0 })).toBe(
      '{"delay":{"\\u002a":0.0,"bash":1.00e3},"x":-0}',
    )
  })

  it('distinguishes integer runtime fields but compares unknown metadata by decimal magnitude', () => {
    const raw =
      '{"x":1.00e3,"mcp":{"s":{"timeout":1000.0}},"provider":{"p":{' +
      '"options":{"chunkTimeout":1000.0},"models":{"m":{"limit":{"context":1000.0}}}}}}'
    const next = raw.replaceAll('1000.0', '1000').replace('1.00e3', '1000')
    const changes = draftChanges(readConfig(raw), readConfig(next), [])
    expect(changes?.map((change) => change.path)).toEqual([
      ['mcp', 's', 'timeout'],
      ['provider', 'p', 'options', 'chunkTimeout'],
      ['provider', 'p', 'models', 'm', 'limit', 'context'],
    ])
    for (const number of ['0.10000000000000001', '9007199254740993', '1e-400']) {
      expect(visualRoundTripSafe(`{"n":${number}}`)).toBe(false)
    }
  })

  it('marks only actual leaf differences and sends whole arrays / ordered blocks', () => {
    const before = readConfig('{"a.b":1,"remove":null,"list":[1,1],"agent":{"x":{"permission":{}}}}')
    const draft = readConfig('{"a.b":1.0,"a":{"b":false},"list":[1],"agent":{"x":{"permission":{"y":1}}}}')
    const changes = draftChanges(before, draft, [])!
    expect(changes).toHaveLength(4)
    expect(resetTarget(changes, [['a.b']])).toBeUndefined()
    expect(resetTarget(changes, [['list', '0']])).toBeUndefined()
    expect(resetTarget(changes, [['agent', 'x', 'permission', 'y']])).toBeUndefined()
    expect(resetTarget(changes, [['a', 'b'], ['remove']])).toEqual({
      kind: 'items',
      ids: [],
      draft_paths: [['remove'], ['a', 'b']],
    })
  })
})
