import { describe, expect, it } from 'vitest'
import { MAX_CHARS } from '../highlight/highlighter.ts'
import {
  configTextMeta,
  formatConfigForEditing,
  mergeConfigEdit,
  readConfig,
  updateVisual,
  visualRoundTripSafe,
} from './configPreview.ts'
import { setAt } from './jsonPatch.ts'
import { draftChanges, equivalentDraft, resetTarget } from './subscriptionEdits.ts'

describe('config source and preview', () => {
  it('formats tokens, not JS values, keeping BOM, CRLF, duplicates, escapes and commas', () => {
    const text = String.raw`{"k":[{},[],9007199254740993,-0,1.00e+03,],"k":"//\u0041\"/*{}",}`
    const expectedBody = String.raw`{
  "k": [
    {},
    [],
    9007199254740993,
    -0,
    1.00e+03,
  ],
  "k": "//\u0041\"/*{}",
}`
    expect(formatConfigForEditing(text)).toBe(expectedBody)
    expect(formatConfigForEditing(`\uFEFF${text}\r\n`)).toBe(
      `\uFEFF${expectedBody.replaceAll('\n', '\r\n')}\r\n`,
    )
    const big = '{"big":18446744073709551616}'
    expect(formatConfigForEditing(big)).toBe('{\n  "big": 18446744073709551616\n}')
    expect(visualRoundTripSafe(text)).toBe(false)
  })

  it('formats both single-line and multi-line valid objects while preserving key order and endings', () => {
    expect(formatConfigForEditing('{\n"b":1,\n"1":2,\n"\\u0062":3\n}\n')).toBe(
      '{\n  "b": 1,\n  "1": 2,\n  "\\u0062": 3\n}\n',
    )
    expect(formatConfigForEditing('{\r\n"a":1,\r\n"b":{"c":true}\r\n}')).toBe(
      '{\r\n  "a": 1,\r\n  "b": {\r\n    "c": true\r\n  }\r\n}',
    )
    expect(formatConfigForEditing('\uFEFF{"a":1}\n')).toBe('\uFEFF{\n  "a": 1\n}\n')
  })

  it.each([
    '{}',
    '\uFEFF{}\r\n',
    '[]',
    '{"a":/* inline */0}',
    '{"a":1}// comment',
    '// leading\n{"a":1}',
    '{"a":1}/*',
    '{"a":,}',
    '{"a":1,,}',
    '{"a":true}false',
  ])('falls back to the original for case %#', (text) => {
    expect(formatConfigForEditing(text)).toBe(text)
  })

  it('applies separate input and output budgets without truncating', () => {
    const exactOverhead = '{\n  "x": ""\n}\n'.length
    const exact = `{"x":"${'a'.repeat(MAX_CHARS - exactOverhead)}"}\n`
    const formattedExact = formatConfigForEditing(exact)
    expect(formattedExact).toHaveLength(MAX_CHARS)
    expect(formattedExact.startsWith('{\n  "x": "')).toBe(true)
    const overByOne = `{"x":"${'a'.repeat(MAX_CHARS - exactOverhead + 1)}"}\n`
    expect(formatConfigForEditing(overByOne)).toBe(overByOne)
    const large = `{"x":"${'a'.repeat(2 * 1024 * 1024 - 8)}"}`
    expect(formatConfigForEditing(large)).toBe(large)
    expect(formatConfigForEditing(large + '\n')).toBe(large + '\n')
    const expanded = `{"a":[${'0,'.repeat(MAX_CHARS / 5)}]}`
    expect(formatConfigForEditing(expanded)).toBe(expanded)
    const deep = `{"x":${'['.repeat(500)}1${']'.repeat(500)}}`
    expect(formatConfigForEditing(deep)).toBe(deep)
  })

  it('merges LF edits onto a baseline while preserving CRLF, mixed endings and BOM', () => {
    const crlf = '\uFEFF{\r\n  "a": 1,\r\n  "b": 2\r\n}\r\n'
    expect(mergeConfigEdit(crlf, '\uFEFF{\n  "a": 1,\n  "b": 2\n}\n')).toBe(crlf)
    expect(mergeConfigEdit(crlf, '\uFEFF{\n  "a": 9,\n  "b": 2\n}\n')).toBe(
      '\uFEFF{\r\n  "a": 9,\r\n  "b": 2\r\n}\r\n',
    )
    expect(mergeConfigEdit(crlf, '{\n  "a": 9,\n  "b": 2\n}\n')).toBe(
      '\uFEFF{\r\n  "a": 9,\r\n  "b": 2\r\n}\r\n',
    )
    expect(mergeConfigEdit(crlf, '\uFEFF{\n  "a": 1,\n  "c": 3,\n  "b": 2\n}\n')).toBe(
      '\uFEFF{\r\n  "a": 1,\r\n  "c": 3,\r\n  "b": 2\r\n}\r\n',
    )
    expect(mergeConfigEdit('{\r\n  "a": 1,\n  "b": 2\r\n}\n', '{\n  "a": 9,\n  "b": 2\n}\n')).toBe(
      '{\r\n  "a": 9,\n  "b": 2\r\n}\n',
    )
    expect(mergeConfigEdit('\uFEFF{"a":1}', '')).toBe('')
    expect(mergeConfigEdit('{"a":1}\n', '\uFEFF{"a":2}\n')).toBe('\uFEFF{"a":2}\n')
    const meta = configTextMeta(crlf)
    expect(mergeConfigEdit(crlf, '', meta)).toBe('')
    expect(mergeConfigEdit('', '{\n  "a": 9\n}\n', meta)).toBe('\uFEFF{\r\n  "a": 9\r\n}\r\n')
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

  it.each([
    ['{"n":1.00e3}', '{"n":1000}', true],
    ['{"n":1e-400}', '{"n":0}', false],
    ['{"n":0.10000000000000001}', '{"n":0.1}', false],
    ['{"n":9007199254740993}', '{"n":9007199254740992}', false],
    ['{"n":10e-9007199254740993}', '{"n":1e-9007199254740991}', false],
    ['{"n":10e-9007199254740993}', '{"n":1e-9007199254740992}', true],
    ['{"n":10e9223372036854775807}', '{"n":1e9223372036854775808}', false],
    ['{"mcp":{"s":{"timeout":1000.0}}}', '{"mcp":{"s":{"timeout":1e3}}}', true],
    ['{"mcp":{"s":{"timeout":1000.0}}}', '{"mcp":{"s":{"timeout":1000}}}', false],
    ['{"mcp":{"s":{"timeout":-0}}}', '{"mcp":{"s":{"timeout":0}}}', false],
    [
      '{"mcp":{"s":{"timeout":18446744073709551615}}}',
      '{"mcp":{"s":{"timeout":18446744073709551615.0}}}',
      false,
    ],
    [
      '{"mcp":{"s":{"timeout":18446744073709551616}}}',
      '{"mcp":{"s":{"timeout":18446744073709551616.0}}}',
      true,
    ],
    ['{"mcp":{"s":{"env":[[1.0]]}}}', '{"mcp":{"s":{"env":[[1]]}}}', false],
    ['{"provider":{"p":{"options":{"n":1.0}}}}', '{"provider":{"p":{"options":{"n":1}}}}', true],
    [
      '{"provider":{"p":{"options":{"headers":[1.0]}}}}',
      '{"provider":{"p":{"options":{"headers":[1]}}}}',
      false,
    ],
    ['{"agent":{"a":{"steps":1.0}}}', '{"agent":{"a":{"steps":1}}}', true],
    ['{"agent":{"a":{"extra":1.0}}}', '{"agent":{"a":{"extra":1}}}', false],
    ['{"mode":{"a":{"options":{"x":-0}}}}', '{"mode":{"a":{"options":{"x":0}}}}', false],
    ['{"agent":{"a":{"tools":[{"b":2,"a":1}]}}}', '{"agent":{"a":{"tools":[{"a":1,"b":2}]}}}', false],
    ['{"permission":{"x":{"b":2,"a":1}}}', '{"permission":{"x":{"a":1,"b":2}}}', false],
    ['{"x":{"b":2,"\\u0061":1}}', '{"x":{"a":1,"b":2}}', true],
  ] as const)('subscription comparator matches server scopes #%#', (left, right, expected) => {
    const draft = readConfig(left)
    expect(equivalentDraft(draft, right)).toBe(expected)
    expect(draftChanges(draft, readConfig(right), [])?.length === 0).toBe(expected)
  })

  it('never uses duplicate keys or an exhausted display budget to prove equality', () => {
    const draft = readConfig('{}')
    const many = JSON.stringify(Object.fromEntries(Array.from({ length: 4097 }, (_, i) => [i, true])))
    expect(draftChanges(draft, readConfig(many), [])).toBeUndefined()
    expect(equivalentDraft(draft, many)).toBe(false)
    expect(equivalentDraft(readConfig(many), many)).toBe(true)
    expect(equivalentDraft(readConfig('{"a":1}'), '{"a":1,"a":1}')).toBe(false)
    expect(equivalentDraft(readConfig('{"a":1,"a":1}'), '{"a":1}')).toBe(false)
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
