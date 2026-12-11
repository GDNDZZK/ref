// CommonMark CJK-friendly emphasis extension (tats-u/markdown-cjk-friendly, Unicode 18).
// Overrides StateInline.prototype.scanDelims to treat CJK characters (EAW W/F/H minus
// Emoji_Presentation, union Hangul), IVS, and CJK-ambiguous quotes with U+FE01 as
// valid context for flanking delimiters around punctuation.

import type { MarkdownIt } from 'markdown-it'

const HIGH_SURROGATE_MIN = 0xd800
const HIGH_SURROGATE_MAX = 0xdbff
const LOW_SURROGATE_MIN = 0xdc00
const LOW_SURROGATE_MAX = 0xdfff
const CHAR_SPACE = 0x20
const CHAR_REPLACEMENT = 0xfffd
const CJK_MIN = 0x1100

const UNICODE_ZS_RE = /^\p{Zs}$/u

// Sorted inclusive Unicode 18 CJK code-point ranges from tats-u/markdown-cjk-friendly (ranges.md):
// UAX #11 East_Asian_Width W/F/H minus UTS #51 Emoji_Presentation, union Hangul.
const CJK_RANGES: readonly (readonly [number, number])[] = [
  [0x1100, 0x11ff],
  [0x20a9, 0x20a9],
  [0x2329, 0x232a],
  [0x2630, 0x2637],
  [0x268a, 0x268f],
  [0x2e80, 0x2e99],
  [0x2e9b, 0x2ef3],
  [0x2f00, 0x2fd5],
  [0x2ff0, 0x303e],
  [0x3041, 0x3096],
  [0x3099, 0x30ff],
  [0x3105, 0x312f],
  [0x3131, 0x318e],
  [0x3190, 0x31e5],
  [0x31ef, 0x321e],
  [0x3220, 0x3247],
  [0x3250, 0xa48c],
  [0xa490, 0xa4c6],
  [0xa960, 0xa97c],
  [0xac00, 0xd7a3],
  [0xd7b0, 0xd7c6],
  [0xd7cb, 0xd7fb],
  [0xf900, 0xfaff],
  [0xfe10, 0xfe19],
  [0xfe30, 0xfe52],
  [0xfe54, 0xfe66],
  [0xfe68, 0xfe6b],
  [0xff01, 0xffbe],
  [0xffc2, 0xffc7],
  [0xffca, 0xffcf],
  [0xffd2, 0xffd7],
  [0xffda, 0xffdc],
  [0xffe0, 0xffe6],
  [0xffe8, 0xffee],
  [0x16fe0, 0x16fe4],
  [0x16ff0, 0x16ff6],
  [0x17000, 0x18cda],
  [0x18cff, 0x18d20],
  [0x18d80, 0x18df2],
  [0x18e00, 0x19191],
  [0x191a0, 0x191d2],
  [0x1aff0, 0x1aff3],
  [0x1aff5, 0x1affb],
  [0x1affd, 0x1affe],
  [0x1b000, 0x1b128],
  [0x1b132, 0x1b132],
  [0x1b150, 0x1b152],
  [0x1b155, 0x1b155],
  [0x1b164, 0x1b168],
  [0x1b170, 0x1b2fb],
  [0x1d300, 0x1d356],
  [0x1d360, 0x1d376],
  [0x1f1ae, 0x1f1ae],
  [0x1f200, 0x1f200],
  [0x1f202, 0x1f202],
  [0x1f210, 0x1f219],
  [0x1f21b, 0x1f22e],
  [0x1f230, 0x1f231],
  [0x1f237, 0x1f237],
  [0x1f23b, 0x1f23b],
  [0x1f240, 0x1f248],
  [0x1f260, 0x1f265],
  [0x1f7da, 0x1f7da],
  [0x20000, 0x3fffd],
]

function isCjkCodePoint(cp: number): boolean {
  if (cp < CJK_MIN) return false
  let low = 0
  let high = CJK_RANGES.length - 1
  while (low <= high) {
    const mid = (low + high) >>> 1
    const [start, end] = CJK_RANGES[mid]!
    if (cp < start) {
      high = mid - 1
      continue
    }
    if (cp > end) {
      low = mid + 1
      continue
    }
    return true
  }
  return false
}

function isIdeographicVS(cp: number): boolean {
  return cp >= 0xe0100 && cp <= 0xe01ef
}

function isNonEmojiGeneralUseVS(cp: number): boolean {
  return cp >= 0xfe00 && cp <= 0xfe0e
}

function isCjkAmbiguousPunctuation(base: number, vs: number): boolean {
  return vs === 0xfe01 && (base === 0x2018 || base === 0x2019 || base === 0x201c || base === 0x201d)
}

function isPreviousCjk(lastChar: number, twoPrevChar: number | null): boolean {
  if (twoPrevChar !== null) {
    return isCjkCodePoint(twoPrevChar) || isCjkAmbiguousPunctuation(twoPrevChar, lastChar)
  }
  return isCjkCodePoint(lastChar) || isIdeographicVS(lastChar)
}

function isUnicodeZs(cp: number): boolean {
  return UNICODE_ZS_RE.test(String.fromCodePoint(cp))
}

function isHighSurrogate(code: number): boolean {
  return code >= HIGH_SURROGATE_MIN && code <= HIGH_SURROGATE_MAX
}

function isLowSurrogate(code: number): boolean {
  return code >= LOW_SURROGATE_MIN && code <= LOW_SURROGATE_MAX
}

function decodeSurrogatePair(high: number, low: number): number {
  return 0x10000 + ((high - HIGH_SURROGATE_MIN) << 10) + (low - LOW_SURROGATE_MIN)
}

function getLastCodePoint(src: string, pos: number): [number, number] {
  if (pos <= 0) return [CHAR_SPACE, -1]
  const lastIdx = pos - 1
  const code = src.charCodeAt(lastIdx)
  if (isLowSurrogate(code)) {
    if (lastIdx > 0) {
      const prev = src.charCodeAt(lastIdx - 1)
      if (isHighSurrogate(prev)) {
        return [decodeSurrogatePair(prev, code), lastIdx - 1]
      }
    }
    return [CHAR_REPLACEMENT, lastIdx]
  }
  if (isHighSurrogate(code)) {
    return [CHAR_REPLACEMENT, lastIdx]
  }
  return [code, lastIdx]
}

function getNextCodePoint(src: string, pos: number, max: number): number {
  if (pos >= max) return CHAR_SPACE
  const code = src.charCodeAt(pos)
  if (isHighSurrogate(code)) {
    if (pos + 1 < max) {
      const low = src.charCodeAt(pos + 1)
      if (isLowSurrogate(low)) {
        return decodeSurrogatePair(code, low)
      }
    }
    return CHAR_REPLACEMENT
  }
  if (isLowSurrogate(code)) {
    return CHAR_REPLACEMENT
  }
  return code
}

export function cjkFriendlyPlugin(md: MarkdownIt): void {
  const PreviousState = md.inline.State

  class CjkFriendlyState extends PreviousState {
    override scanDelims(
      start: number,
      canSplitWord: boolean,
    ): { can_open: boolean; can_close: boolean; length: number } {
      const max = this.posMax
      const marker = this.src.charCodeAt(start)

      const [lastChar, lastCharPos] = getLastCodePoint(this.src, start)
      let lastMainChar = lastChar
      let twoPrevChar: number | null = null
      if (isNonEmojiGeneralUseVS(lastChar) && lastCharPos > 0) {
        const [prevCp] = getLastCodePoint(this.src, lastCharPos)
        twoPrevChar = prevCp
        if (!isUnicodeZs(prevCp)) {
          lastMainChar = prevCp
        }
      }

      let pos = start
      while (pos < max && this.src.charCodeAt(pos) === marker) {
        pos++
      }
      const count = pos - start
      const nextChar = getNextCodePoint(this.src, pos, max)

      const isLastWhiteSpace = this.md.utils.isWhiteSpace(lastMainChar)
      const isNextWhiteSpace = this.md.utils.isWhiteSpace(nextChar)
      if (isLastWhiteSpace || isNextWhiteSpace) {
        return {
          can_open: !isNextWhiteSpace,
          can_close: !isLastWhiteSpace,
          length: count,
        }
      }

      const isLastPunct =
        this.md.utils.isMdAsciiPunct(lastMainChar) || this.md.utils.isPunctCharCode(lastMainChar)
      const isNextPunct = this.md.utils.isMdAsciiPunct(nextChar) || this.md.utils.isPunctCharCode(nextChar)
      let canOpen = isLastPunct
      let canClose = isNextPunct

      if (canSplitWord) {
        const isEitherCjk = isCjkCodePoint(nextChar) || isPreviousCjk(lastChar, twoPrevChar)
        canOpen ||= isEitherCjk || !isNextPunct
        canClose ||= isEitherCjk || !isLastPunct
      }

      return {
        can_open: canOpen,
        can_close: canClose,
        length: count,
      }
    }
  }

  md.inline.State = CjkFriendlyState
}
