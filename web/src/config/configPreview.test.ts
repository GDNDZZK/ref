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
