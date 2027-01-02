import { MAX_CHARS } from '../highlight/highlighter.ts'
import { isPlainObject, setOwn, type JsonObject } from './jsonPatch.ts'

// Source offsets are UTF-16 offsets into the *original* draft, never into the preview.
export interface ConfigNode {
  value: unknown
  start: number
  end: number
  fields?: Map<string, ConfigNode>
  items?: ConfigNode[]
  memberStart?: number
  comma?: number
}

export interface ConfigDocument {
  raw: string
  root: ConfigNode
  value: JsonObject
  visualSafe: boolean
  duplicate: boolean
}

// Compare decimal magnitudes without rounding either side through Number.
export function decimalKey(text: string): string {
  const [mantissa, exponent] = text.toLowerCase().split('e')
  const [integer = '', fraction = ''] = mantissa!.replace(/^-/, '').split('.')
  const digits = (integer + fraction).replace(/^0+/, '')
  const magnitude = (exponent ?? '').replace(/^[+-]?0*/, '')
  const exact = `token:${text}`
  if (magnitude.length > 19) return exact
  const degree = BigInt(magnitude) * (exponent?.startsWith('-') ? -1n : 1n)
  if (BigInt.asIntN(64, degree) !== degree) return exact
  if (!digits) return '0'
  let end = digits.length
  while (digits[end - 1] === '0') end--
  const coefficient = digits.slice(0, end)
  const power = degree + BigInt(digits.length - coefficient.length - fraction.length)
  if (BigInt.asIntN(64, power) !== power) return exact
  return `${text.startsWith('-') ? '-' : ''}${coefficient}e${power}`
}

function configToken(): RegExp {
  return /"(?:[^"\\\r\n]|\\.)*"|-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}[\],:]/y
}

export function readConfig(raw: string, onToken?: (token: string) => void): ConfigDocument | undefined {
  const token = configToken()
  const trivia = /[ \t\r\n]+|\/\/[^\n]*|\/\*[\s\S]*?\*\//y
  let cursor = raw.startsWith('\uFEFF') ? 1 : 0
  let visualSafe = true
  let duplicate = false
  let nodes = 0

  function skip(): void {
    trivia.lastIndex = cursor
    while (trivia.test(raw)) {
      if (onToken && raw[cursor] === '/') throw new Error('Comment')
      cursor = trivia.lastIndex
    }
  }

  function take(): string {
    token.lastIndex = cursor
    const match = token.exec(raw)
    if (!match) throw new Error('Invalid token')
    cursor = token.lastIndex
    onToken?.(match[0])
    return match[0]
  }

  function parse(depth: number): ConfigNode {
    if (depth > 128 || ++nodes > 250_000) throw new Error('Document too complex')
    skip()
    const start = cursor
    const text = take()
    if (text !== '{' && text !== '[') {
      const value: unknown = JSON.parse(text)
      const node: ConfigNode = { start, end: cursor, value }
      if (typeof value === 'number') {
        if (Math.abs(value) > Number.MAX_SAFE_INTEGER) {
          visualSafe = false
        } else if (text !== String(value) && decimalKey(text) !== decimalKey(String(value))) {
          visualSafe = false
        }
      }
      return node
    }
    const object: JsonObject = {}
    const fields = new Map<string, ConfigNode>()
    const items: ConfigNode[] = []
    const close = text === '{' ? '}' : ']'
    skip()
    while (raw[cursor] !== close) {
      let child: ConfigNode
      if (text === '{') {
        const memberStart = cursor
        const key: unknown = JSON.parse(take())
        skip()
        if (typeof key !== 'string' || take() !== ':') throw new Error('Invalid member')
        if (fields.has(key)) duplicate = true
        child = parse(depth + 1)
        child.memberStart = memberStart
        setOwn(object, key, child.value)
        fields.set(key, child)
      } else {
        child = parse(depth + 1)
        items.push(child)
      }
      skip()
      if (raw[cursor] === close) break
      child.comma = cursor
      if (take() !== ',') throw new Error('Missing comma')
      skip()
    }
    take()
    if (text === '[') return { start, end: cursor, items, value: items.map((item) => item.value) }
    // JS enumerates array-index keys first, which can change ordered rules.
    const keys = Object.keys(object)
    let index = 0
    for (const key of fields.keys()) {
      if (keys[index++] !== key) visualSafe = false
    }
    return { start, end: cursor, fields, value: object }
  }

  try {
    const root = parse(0)
    skip()
    if (cursor !== raw.length || !isPlainObject(root.value)) return undefined
    return { raw, root, value: root.value, visualSafe: visualSafe && !duplicate, duplicate }
  } catch {
    return undefined
  }
}

export function visualRoundTripSafe(raw: string): boolean {
  return readConfig(raw)?.visualSafe === true
}

const UTF8_BOM = '\uFEFF'

function trailingLineEnding(raw: string): string {
  if (raw.endsWith('\r\n')) return '\r\n'
  if (raw.endsWith('\n')) return '\n'
  return ''
}

export function formatConfigForEditing(raw: string): string {
  if (raw.length > MAX_CHARS) return raw
  const bom = raw.startsWith(UTF8_BOM) ? UTF8_BOM : ''
  const newline = raw.includes('\r\n') ? '\r\n' : '\n'
  const trailing = trailingLineEnding(raw)
  const limit = MAX_CHARS - trailing.length
  let depth = 0
  let previous = ''
  let output = bom
  if (output.length > limit) return raw
  const document = readConfig(raw, (text) => {
    const closing = text === '}' || text === ']'
    const opened = previous === '{' || previous === '['
    if (closing) depth--
    let space = ''
    if ((opened && !closing) || (closing && !opened) || previous === ',') {
      if (output.length + newline.length + depth * 2 > limit) throw new Error('Preview too large')
      space = newline + '  '.repeat(depth)
    } else if (previous === ':') {
      space = ' '
    }
    if (output.length + space.length + text.length > limit) throw new Error('Preview too large')
    output += space + text
    if (text === '{' || text === '[') depth++
    previous = text
  })
  if (!document?.root.fields?.size) return raw
  return output + trailing
}

export interface ConfigTextMeta {
  hasBom: boolean
  eol: '\r\n' | '\r' | '\n'
}

export function configTextMeta(raw: string): ConfigTextMeta {
  const hasBom = raw.startsWith(UTF8_BOM)
  let eol: '\r\n' | '\r' | '\n' = '\n'
  if (raw.includes('\r\n')) eol = '\r\n'
  else if (raw.includes('\r')) eol = '\r'
  return { hasBom, eol }
}

function lineEndingStyle(raw: string, fallback?: ConfigTextMeta['eol']): string {
  if (raw.includes('\r\n')) return '\r\n'
  if (raw.includes('\r')) return '\r'
  if (raw.includes('\n')) return '\n'
  return fallback ?? '\n'
}

// Map an LF textarea edit onto the previous display/source baseline while keeping
// untouched original line endings and any leading UTF-8 BOM intact.
export function mergeConfigEdit(previousRaw: string, nextDisplay: string, meta?: ConfigTextMeta): string {
  if (nextDisplay.length === 0) return ''
  const preserveBom =
    (previousRaw.startsWith(UTF8_BOM) || meta?.hasBom === true) && !nextDisplay.startsWith(UTF8_BOM)
  const bom = preserveBom ? UTF8_BOM : ''
  const raw = preserveBom && previousRaw.startsWith(UTF8_BOM) ? previousRaw.slice(1) : previousRaw
  const fallbackEol = meta?.eol
  if (!raw.includes('\r')) {
    if (fallbackEol && fallbackEol !== '\n') {
      const display = nextDisplay.includes('\r') ? nextDisplay.replace(/\r\n?/g, '\n') : nextDisplay
      return bom + display.replaceAll('\n', fallbackEol)
    }
    return bom + nextDisplay
  }
  const display = nextDisplay.includes('\r') ? nextDisplay.replace(/\r\n?/g, '\n') : nextDisplay
  let rawStart = 0
  let nextStart = 0
  while (rawStart < raw.length && nextStart < display.length) {
    const ch = raw.charCodeAt(rawStart)
    if (ch === 13) {
      if (display.charCodeAt(nextStart) !== 10) break
      rawStart += raw.charCodeAt(rawStart + 1) === 10 ? 2 : 1
      nextStart++
    } else if (ch === display.charCodeAt(nextStart)) {
      rawStart++
      nextStart++
    } else {
      break
    }
  }
  if (rawStart === raw.length && nextStart === display.length) return previousRaw
  let rawEnd = raw.length
  let nextEnd = display.length
  while (rawEnd > rawStart && nextEnd > nextStart) {
    const ch = raw.charCodeAt(rawEnd - 1)
    if (ch === 10) {
      if (display.charCodeAt(nextEnd - 1) !== 10) break
      rawEnd -= rawEnd - 1 > rawStart && raw.charCodeAt(rawEnd - 2) === 13 ? 2 : 1
      nextEnd--
    } else if (ch === 13) {
      if (display.charCodeAt(nextEnd - 1) !== 10) break
      rawEnd--
      nextEnd--
    } else if (ch === display.charCodeAt(nextEnd - 1)) {
      rawEnd--
      nextEnd--
    } else {
      break
    }
  }
  const eol = lineEndingStyle(raw, fallbackEol)
  const middle = display.slice(nextStart, nextEnd).replaceAll('\n', eol)
  return bom + raw.slice(0, rawStart) + middle + raw.slice(rawEnd)
}

// Only serialize changed leaves. Keep comments, line endings and number/string spellings
// elsewhere, including while a reset is pending. A reorder is an explicit block edit.
export function updateVisual(document: ConfigDocument, next: JsonObject): string | undefined {
  if (!document.visualSafe) return undefined
  const { raw } = document
  const edits: { start: number; end: number; text: string }[] = []
  const token = configToken()
  let unsafe = false

  function visit(node: ConfigNode, value: unknown): void {
    if (JSON.stringify(node.value) === JSON.stringify(value)) return
    if (node.fields && isPlainObject(value)) {
      const fields = node.fields
      const keys = Object.keys(value)
      const before = [...fields.keys()]
      const kept = before.filter((key) => Object.hasOwn(value, key))
      if (keys.length === before.length && kept.length === keys.length - 1) {
        const index = before.findIndex((key, i) => key !== keys[i])
        const old = fields.get(before[index]!)!
        const replacement = keys[index]!
        if (
          before.every((key, i) => i === index || key === keys[i]) &&
          JSON.stringify(old.value) === JSON.stringify(value[replacement])
        ) {
          // The colon may be separated by whitespace or comments; replace just the
          // original string token, whose escape spelling can differ from its value.
          const start = old.memberStart!
          token.lastIndex = start
          if (!token.test(raw)) {
            unsafe = true
            return
          }
          edits.push({ start, end: token.lastIndex, text: JSON.stringify(replacement) })
          for (const key of kept) visit(fields.get(key)!, value[key])
          return
        }
      }
      if (kept.every((key, index) => keys[index] === key)) {
        patchFields(node, fields, value, keys.slice(kept.length), kept.length)
        return
      }
      // An explicit rule move may reorder existing members. Reuse their original
      // tokens, rather than re-encoding the entire object (including unrelated keys).
      if (kept.length === keys.length && keys.length === before.length) {
        for (const [index, key] of keys.entries()) {
          const from = fields.get(key)!
          const to = fields.get(before[index]!)!
          if (JSON.stringify(from.value) !== JSON.stringify(value[key])) {
            unsafe = true
            return
          }
          if (from !== to) {
            const text = raw.slice(from.memberStart!, from.end)
            edits.push({ start: to.memberStart!, end: to.end, text })
          }
        }
        return
      }
      unsafe = true
      return
    }
    edits.push({ start: node.start, end: node.end, text: JSON.stringify(value) })
  }

  function patchFields(
    node: ConfigNode,
    fields: Map<string, ConfigNode>,
    value: JsonObject,
    added: string[],
    count: number,
  ): void {
    let last: ConfigNode | undefined
    for (const [key, child] of fields) {
      if (Object.hasOwn(value, key)) {
        last = child
        visit(child, value[key])
      } else {
        edits.push({ start: child.memberStart!, end: child.end, text: '' })
        if (child.comma !== undefined) edits.push({ start: child.comma, end: child.comma + 1, text: '' })
      }
    }
    if (!added.length) {
      if (last?.comma !== undefined && count < fields.size && [...fields.values()].at(-1)?.comma == null) {
        edits.push({ start: last.comma, end: last.comma + 1, text: '' })
      }
      return
    }
    const prefix = last && last.comma === undefined ? ', ' : ''
    const text = added.map((key) => `${JSON.stringify(key)}: ${JSON.stringify(value[key])}`).join(', ')
    edits.push({ start: node.end - 1, end: node.end - 1, text: prefix + text })
  }

  visit(document.root, next)
  if (unsafe) return undefined
  let output = ''
  let cursor = 0
  for (const edit of edits.sort((a, b) => a.start - b.start)) {
    output += raw.slice(cursor, edit.start) + edit.text
    cursor = edit.end
  }
  output += raw.slice(cursor)
  const check = readConfig(output)
  return check?.visualSafe && JSON.stringify(check.value) === JSON.stringify(next) ? output : undefined
}
