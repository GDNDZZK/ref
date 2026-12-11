// Splits prose outside fenced code blocks into Markdown prose and display LaTeX math blocks
// delimited by `$$...$$` or `\[...\]` (single-line or multi-line).
// Ported from gui/src/session/math_splitter.cpp; keep the two in step.

export type MathEvent = { type: 'mathOpened' } | { type: 'mathClosed' } | { type: 'text'; text: string }

type Delimiter = 'dollar' | 'bracket'

const TAB_WIDTH = 4
const MAX_MATH_INDENT = 3
// A `$$text` or `\[text` line is held back until its closer; a paragraph that is still open after this many lines is prose.
const MAX_BUFFERED_MATH_LINES = 64

function stripTrailingCr(line: string): string {
  return line.endsWith('\r') ? line.slice(0, -1) : line
}

function indentOf(line: string): number {
  let columns = 0
  for (let i = 0; i < line.length; i++) {
    const ch = line.charAt(i)
    if (ch === ' ') columns += 1
    else if (ch === '\t') columns += TAB_WIDTH - (columns % TAB_WIDTH)
    else break
  }
  return columns
}

function countLeadingSpace(line: string): number {
  let i = 0
  while (i < line.length && (line.charAt(i) === ' ' || line.charAt(i) === '\t')) i++
  return i
}

function isUnescaped(text: string, pos: number): boolean {
  let backslashes = 0
  while (pos > backslashes && text.charAt(pos - 1 - backslashes) === '\\') {
    backslashes++
  }
  return backslashes % 2 === 0
}

function findClosingPair(text: string, pair: string): number {
  let pos = 0
  while (pos <= text.length - pair.length) {
    const found = text.indexOf(pair, pos)
    if (found < 0) return -1
    if (isUnescaped(text, found)) return found
    pos = found + 1
  }
  return -1
}

function mayBecomeMathOpener(partialLine: string): boolean {
  const clean = stripTrailingCr(partialLine)
  if (indentOf(clean) > MAX_MATH_INDENT) return false
  const rest = clean.slice(countLeadingSpace(clean))
  if (rest === '' || rest === '$' || rest === '\\') return true
  return rest.startsWith('$$') || rest.startsWith('\\[')
}

export class MathSplitter {
  private openDelimiter: Delimiter | undefined
  private heldLine = ''
  private lineReleased = false
  private mathHasContent = false
  private mathPendingBreaks = 0
  private buffered = false
  private bufferedProse = ''
  private bufferedMathLines: string[] = []
  private pendingProseBreaks = 0
  private atProseStart = true

  feed(delta: string): MathEvent[] {
    const events: MathEvent[] = []
    let pos = 0
    for (;;) {
      const lineBreak = delta.indexOf('\n', pos)
      if (lineBreak < 0) {
        this.appendToLine(delta.slice(pos), events)
        return events
      }
      this.appendToLine(delta.slice(pos, lineBreak), events)
      this.endLine(events, false)
      pos = lineBreak + 1
    }
  }

  finish(): MathEvent[] {
    const events: MathEvent[] = []
    this.endLine(events, true)
    return events
  }

  private appendToLine(text: string, events: MathEvent[]): void {
    if (this.openDelimiter) {
      this.heldLine += text
      return
    }
    if (this.lineReleased) {
      this.emitProse(text, events)
      return
    }
    this.heldLine += text
    if (mayBecomeMathOpener(this.heldLine)) return
    this.lineReleased = true
    this.emitProse(this.heldLine, events)
    this.heldLine = ''
  }

  private endLine(events: MathEvent[], endOfInput: boolean): void {
    if (this.openDelimiter) {
      const line = this.heldLine
      this.heldLine = ''
      const clean = stripTrailingCr(line)
      const trimmed = clean.trim()
      const closeToken = this.openDelimiter === 'dollar' ? '$$' : '\\]'
      const isClosingToken = trimmed === closeToken
      const endsWithClosingToken =
        !isClosingToken &&
        trimmed.endsWith(closeToken) &&
        isUnescaped(trimmed, trimmed.length - closeToken.length)

      if (this.buffered) {
        this.bufferedProse += line
        if (isClosingToken || endsWithClosingToken) {
          this.pendingProseBreaks = 0
          this.atProseStart = true
          events.push({ type: 'mathOpened' })
          for (const mathLine of this.bufferedMathLines) {
            this.emitMathLine(mathLine, events)
          }
          if (endsWithClosingToken) {
            const body = trimmed.slice(0, -closeToken.length).trim()
            if (body !== '') this.emitMathLine(body, events)
          }
          this.closeMath(events)
          return
        }
        const paragraphBreak = trimmed === ''
        const overLineCap = this.bufferedMathLines.length >= MAX_BUFFERED_MATH_LINES
        if (endOfInput || paragraphBreak || overLineCap) {
          this.abandonBufferedMath(events, paragraphBreak && !endOfInput)
          if (!endOfInput) this.pendingProseBreaks++
          return
        }
        if (!endOfInput) this.bufferedProse += '\n'
        this.bufferedMathLines.push(clean)
        return
      }

      if (isClosingToken) {
        this.closeMath(events)
        return
      }
      if (endsWithClosingToken) {
        const body = trimmed.slice(0, -closeToken.length).trim()
        if (body !== '') this.emitMathLine(body, events)
        this.closeMath(events)
        return
      }
      this.emitMathLine(clean, events)
      if (endOfInput) this.closeMath(events)
      return
    }

    if (this.lineReleased) {
      this.lineReleased = false
      this.heldLine = ''
      if (!endOfInput) this.pendingProseBreaks++
      return
    }

    const line = this.heldLine
    this.heldLine = ''
    const clean = stripTrailingCr(line)
    if (indentOf(clean) <= MAX_MATH_INDENT) {
      const trimmed = clean.trim()
      if (trimmed === '$$') {
        if (!endOfInput) {
          this.pendingProseBreaks = 0
          this.atProseStart = true
          this.openDelimiter = 'dollar'
          this.mathHasContent = false
          this.mathPendingBreaks = 0
          events.push({ type: 'mathOpened' })
          return
        }
      } else if (trimmed.startsWith('$$')) {
        const rest = trimmed.slice(2)
        const closePos = findClosingPair(rest, '$$')
        if (closePos >= 0) {
          if (rest.slice(closePos + 2).trim() === '') {
            const body = rest.slice(0, closePos).trim()
            if (body !== '') {
              this.pendingProseBreaks = 0
              this.atProseStart = true
              events.push({ type: 'mathOpened' })
              events.push({ type: 'text', text: body })
              events.push({ type: 'mathClosed' })
              return
            }
          }
        } else if (!endOfInput) {
          this.openDelimiter = 'dollar'
          this.mathHasContent = false
          this.mathPendingBreaks = 0
          this.buffered = true
          this.bufferedProse = `${line}\n`
          this.bufferedMathLines = []
          const firstBody = rest.trim()
          if (firstBody !== '') this.bufferedMathLines.push(firstBody)
          return
        }
      } else if (trimmed === '\\[') {
        if (!endOfInput) {
          this.pendingProseBreaks = 0
          this.atProseStart = true
          this.openDelimiter = 'bracket'
          this.mathHasContent = false
          this.mathPendingBreaks = 0
          events.push({ type: 'mathOpened' })
          return
        }
      } else if (trimmed.startsWith('\\[')) {
        const rest = trimmed.slice(2)
        const closePos = findClosingPair(rest, '\\]')
        if (closePos >= 0) {
          if (rest.slice(closePos + 2).trim() === '') {
            const body = rest.slice(0, closePos).trim()
            if (body !== '') {
              this.pendingProseBreaks = 0
              this.atProseStart = true
              events.push({ type: 'mathOpened' })
              events.push({ type: 'text', text: body })
              events.push({ type: 'mathClosed' })
              return
            }
          }
        } else if (!endOfInput) {
          this.openDelimiter = 'bracket'
          this.mathHasContent = false
          this.mathPendingBreaks = 0
          this.buffered = true
          this.bufferedProse = `${line}\n`
          this.bufferedMathLines = []
          const firstBody = rest.trim()
          if (firstBody !== '') this.bufferedMathLines.push(firstBody)
          return
        }
      }
    }

    if (line === '') {
      if (!endOfInput) this.pendingProseBreaks++
      return
    }
    this.emitProse(line, events)
    if (!endOfInput) this.pendingProseBreaks++
  }

  private emitMathLine(line: string, events: MathEvent[]): void {
    if (line.trim() === '') {
      if (this.mathHasContent) this.mathPendingBreaks++
      return
    }
    const prefix = this.mathHasContent ? '\n'.repeat(1 + this.mathPendingBreaks) : ''
    this.mathHasContent = true
    this.mathPendingBreaks = 0
    events.push({ type: 'text', text: prefix + line })
  }

  private closeMath(events: MathEvent[]): void {
    this.openDelimiter = undefined
    this.mathHasContent = false
    this.mathPendingBreaks = 0
    this.buffered = false
    this.bufferedProse = ''
    this.bufferedMathLines = []
    this.pendingProseBreaks = 0
    this.atProseStart = true
    events.push({ type: 'mathClosed' })
  }

  private abandonBufferedMath(events: MathEvent[], deferTrailingBreak: boolean): void {
    let prose = this.bufferedProse
    let extraBreak = false
    if (deferTrailingBreak && prose.endsWith('\n')) {
      prose = prose.slice(0, -1)
      extraBreak = true
    }
    this.emitProse(prose, events)
    if (extraBreak) this.pendingProseBreaks++
    this.openDelimiter = undefined
    this.mathHasContent = false
    this.mathPendingBreaks = 0
    this.buffered = false
    this.bufferedProse = ''
    this.bufferedMathLines = []
  }

  private emitProse(text: string, events: MathEvent[]): void {
    if (text === '') return
    const startsProse = this.atProseStart
    this.atProseStart = false
    const lineBreaks = this.pendingProseBreaks
    this.pendingProseBreaks = 0
    const released = (startsProse ? '' : '\n'.repeat(lineBreaks)) + text
    const previous = events.at(-1)
    if (previous?.type === 'text') {
      previous.text += released
      return
    }
    events.push({ type: 'text', text: released })
  }
}
