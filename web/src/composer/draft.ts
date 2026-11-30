// What is typed in one composer: text, shell mode and the attached images.
//
// An attached image is named by a token in the text ("[Image 1]"), as in the TUI. The model
// can refer to it by the token, and deleting the token from the text drops the image.

import type { ImageData, NamedImage } from '../proto/generated'

export interface Attachment {
  token: string
  image: ImageData
  name: string | undefined
}

export interface CommandSpan {
  start: number
  end: number
  name: string
}

export interface TokenSpan {
  start: number
  end: number
}

export interface Draft {
  text: string
  shell: boolean // `!` mode: the text is a shell command
  attachments: Attachment[]
  imageSeq: number // number of the last token handed out
  commandSpans: CommandSpan[]
}

export interface Submission {
  text: string
  images: ImageData[]
}

const IMAGE_TOKEN = /\[Image (\d+)\]/g
const PARAGRAPH_BREAK = '\n\n'
const IMAGE_PLACEHOLDER = '\u0000' // brackets a number while tokens are renumbered

const imageToken = (number: number) => `[Image ${number}]`
const placeholder = (index: number) => `${IMAGE_PLACEHOLDER}${index}${IMAGE_PLACEHOLDER}`

interface TextEdit {
  start: number
  prevEnd: number
  nextEnd: number
}

function computeTextEdit(prevText: string, nextText: string, nextCursor?: number): TextEdit {
  const prevLen = prevText.length
  const nextLen = nextText.length

  if (nextCursor !== undefined && nextCursor >= 0 && nextCursor <= nextLen) {
    if (nextLen > prevLen) {
      const inserted = nextLen - prevLen
      const editStart = nextCursor - inserted
      if (
        editStart >= 0 &&
        prevText.slice(0, editStart) === nextText.slice(0, editStart) &&
        prevText.slice(editStart) === nextText.slice(nextCursor)
      ) {
        return { start: editStart, prevEnd: editStart, nextEnd: nextCursor }
      }
    } else if (nextLen < prevLen) {
      const removed = prevLen - nextLen
      if (
        prevText.slice(0, nextCursor) === nextText.slice(0, nextCursor) &&
        prevText.slice(nextCursor + removed) === nextText.slice(nextCursor)
      ) {
        return { start: nextCursor, prevEnd: nextCursor + removed, nextEnd: nextCursor }
      }
    }
  }

  let prefix = 0
  while (prefix < prevLen && prefix < nextLen && prevText[prefix] === nextText[prefix]) {
    prefix++
  }

  let suffix = 0
  while (
    suffix < prevLen - prefix &&
    suffix < nextLen - prefix &&
    prevText[prevLen - 1 - suffix] === nextText[nextLen - 1 - suffix]
  ) {
    suffix++
  }

  return {
    start: prefix,
    prevEnd: prevLen - suffix,
    nextEnd: nextLen - suffix,
  }
}

function shiftSpansForRangeEdit(
  spans: readonly CommandSpan[],
  editStart: number,
  prevEditEnd: number,
  replacementLength: number,
): CommandSpan[] {
  const delta = replacementLength - (prevEditEnd - editStart)
  const shifted: CommandSpan[] = []
  for (const span of spans) {
    if (span.end <= editStart) {
      shifted.push({ ...span })
    } else if (span.start >= prevEditEnd) {
      shifted.push({ start: span.start + delta, end: span.end + delta, name: span.name })
    }
    // Otherwise the edit touched the interior of the span; drop it so no partial highlight remains.
  }
  return shifted
}

export function normalizeCommandSpans(text: string, spans: readonly CommandSpan[]): CommandSpan[] {
  if (spans.length === 0 || text === '') return []
  const sorted = [...spans].sort((a, b) => a.start - b.start || a.end - b.end)
  const result: CommandSpan[] = []
  let prevEnd = 0
  for (const span of sorted) {
    if (span.name === '' || span.start < prevEnd || span.start < 0 || span.end > text.length) continue
    const expected = `/${span.name}`
    if (span.end - span.start !== expected.length || text.slice(span.start, span.end) !== expected) continue
    result.push({ start: span.start, end: span.end, name: span.name })
    prevEnd = span.end
  }
  return result
}

export function syncCommandSpans(
  prevText: string,
  nextText: string,
  spans: readonly CommandSpan[],
  nextCursor?: number,
): CommandSpan[] {
  if (spans.length === 0) return []
  if (prevText === nextText) return normalizeCommandSpans(nextText, spans)
  const edit = computeTextEdit(prevText, nextText, nextCursor)
  const shifted = shiftSpansForRangeEdit(spans, edit.start, edit.prevEnd, edit.nextEnd - edit.start)
  return normalizeCommandSpans(nextText, shifted)
}

function replaceAllShiftingSpans(
  text: string,
  spans: readonly CommandSpan[],
  needle: string,
  replacement: string,
): { text: string; spans: CommandSpan[] } {
  if (needle === '' || !text.includes(needle)) {
    return { text, spans: spans.map((span) => ({ ...span })) }
  }
  let current = text
  let currentSpans = spans.map((span) => ({ ...span }))
  let from = 0
  while (true) {
    const idx = current.indexOf(needle, from)
    if (idx < 0) break
    current = current.slice(0, idx) + replacement + current.slice(idx + needle.length)
    currentSpans = shiftSpansForRangeEdit(currentSpans, idx, idx + needle.length, replacement.length)
    from = idx + replacement.length
  }
  return { text: current, spans: currentSpans }
}

export function emptyDraft(): Draft {
  return { text: '', shell: false, attachments: [], imageSeq: 0, commandSpans: [] }
}

export function isDraftEmpty(draft: Draft): boolean {
  return draft.text.trim() === '' && draft.attachments.length === 0
}

// Replaces [replaceStart, replaceEnd) in `draft.text` with `replacement`, updating existing commandSpans,
// and optionally registers `commandName` as a bound CommandSpan at `replaceStart`. Returns the new cursor.
export function replaceTextWithCommandSpan(
  draft: Draft,
  replaceStart: number,
  replaceEnd: number,
  replacement: string,
  commandName?: string,
): number {
  const prevText = draft.text
  const nextText = prevText.slice(0, replaceStart) + replacement + prevText.slice(replaceEnd)
  const updated = shiftSpansForRangeEdit(draft.commandSpans, replaceStart, replaceEnd, replacement.length)
  if (commandName !== undefined && commandName !== '') {
    updated.push({ start: replaceStart, end: replaceStart + 1 + commandName.length, name: commandName })
  }
  draft.text = nextText
  draft.commandSpans = normalizeCommandSpans(nextText, updated)
  dropOrphanAttachments(draft)
  return replaceStart + replacement.length
}

// Inserts `token` at `cursor` (space-padded on the left unless the text before it already ends in
// a space or line break) and returns the cursor after it.
export function insertToken(draft: Draft, token: string, cursor: number = draft.text.length): number {
  const before = draft.text.slice(0, cursor)
  const needsPad = before !== '' && !/[ \n]$/.test(before)
  const inserted = `${needsPad ? ' ' : ''}${token} `
  const prevText = draft.text
  const nextText = before + inserted + draft.text.slice(cursor)
  const nextCursor = before.length + inserted.length
  draft.text = nextText
  draft.commandSpans = syncCommandSpans(prevText, nextText, draft.commandSpans, nextCursor)
  return nextCursor
}

// Inserts the token for `image` at `cursor` (space-padded on the left unless the text before it
// already ends in a space or line break) and returns the cursor after it.
export function attachImage(
  draft: Draft,
  image: ImageData,
  name: string | undefined,
  cursor: number = draft.text.length,
): number {
  draft.imageSeq++
  const token = imageToken(draft.imageSeq)
  draft.attachments.push({ token, image, name })
  return insertToken(draft, token, cursor)
}

// Drops the attachments whose token was deleted from the text.
export function dropOrphanAttachments(draft: Draft): void {
  draft.attachments = draft.attachments.filter((attachment) => draft.text.includes(attachment.token))
  if (draft.attachments.length === 0) draft.imageSeq = 0
}

export function tokenSpansOf(draft: Draft): TokenSpan[] {
  const spans: TokenSpan[] = []
  for (const attachment of draft.attachments) {
    let from = 0
    while (from < draft.text.length) {
      const at = draft.text.indexOf(attachment.token, from)
      if (at < 0) break
      spans.push({ start: at, end: at + attachment.token.length })
      from = at + attachment.token.length
    }
  }
  for (const span of draft.commandSpans) {
    spans.push({ start: span.start, end: span.end })
  }
  spans.sort((a, b) => a.start - b.start || a.end - b.end)
  return spans
}

export function snapCursor(draft: Draft, cursor: number, previousCursor?: number): number {
  const clamped = Math.max(0, Math.min(cursor, draft.text.length))
  for (const span of tokenSpansOf(draft)) {
    if (clamped > span.start && clamped < span.end) {
      if (previousCursor !== undefined) {
        if (previousCursor <= span.start) return span.end
        if (previousCursor >= span.end) return span.start
      }
      return clamped - span.start < span.end - clamped ? span.start : span.end
    }
  }
  return clamped
}

export function expandSelection(
  draft: Draft,
  start: number,
  end: number,
): { start: number; end: number; changed: boolean } {
  const rawLo = Math.max(0, Math.min(Math.min(start, end), draft.text.length))
  const rawHi = Math.max(0, Math.min(Math.max(start, end), draft.text.length))
  if (rawLo === rawHi) return { start: rawLo, end: rawHi, changed: false }
  let lo = rawLo
  let hi = rawHi
  for (const span of tokenSpansOf(draft)) {
    if (lo < span.end && hi > span.start) {
      lo = Math.min(lo, span.start)
      hi = Math.max(hi, span.end)
    }
  }
  return { start: lo, end: hi, changed: lo !== rawLo || hi !== rawHi }
}

export function deleteTokenAt(draft: Draft, cursor: number, backward: boolean): number | undefined {
  const clamped = Math.max(0, Math.min(cursor, draft.text.length))
  for (const span of tokenSpansOf(draft)) {
    const hitBackward = backward && (clamped === span.end || (clamped > span.start && clamped < span.end))
    const hitForward = !backward && (clamped === span.start || (clamped > span.start && clamped < span.end))
    if (!hitBackward && !hitForward) continue
    let delStart = span.start
    let delEnd = span.end
    if (delEnd < draft.text.length && draft.text[delEnd] === ' ') {
      delEnd++
    } else if (delStart > 0 && draft.text[delStart - 1] === ' ') {
      delStart--
    }
    const prevText = draft.text
    draft.text = prevText.slice(0, delStart) + prevText.slice(delEnd)
    draft.commandSpans = syncCommandSpans(prevText, draft.text, draft.commandSpans, delStart)
    dropOrphanAttachments(draft)
    return delStart
  }
  return undefined
}
function tokenNumbers(text: string): number[] {
  return [...text.matchAll(IMAGE_TOKEN)].map((match) => Number(match[1]))
}

// Puts a prompt that was sent before back, after a blank line if the box is not empty.
// The old tokens are bound to `images` in number order and renumbered after the draft's own;
// images without a token get one at the end. Returns the cursor, at the end of the text.
export function restoreInto(
  draft: Draft,
  text: string,
  images: readonly NamedImage[],
  commandSpans: readonly CommandSpan[] = [],
): number {
  if (text.trim() === '' && images.length === 0) return draft.text.length

  const numbers = [...new Set(tokenNumbers(text))].sort((a, b) => a - b)
  const bound = numbers.slice(0, images.length)
  const rest = images.slice(bound.length)

  // Two passes through placeholders, so a renumbered token is never renumbered again.
  let restored = text
  let restoredSpans = normalizeCommandSpans(text, commandSpans)
  bound.forEach((number, index) => {
    const next = replaceAllShiftingSpans(restored, restoredSpans, imageToken(number), placeholder(index))
    restored = next.text
    restoredSpans = next.spans
  })
  bound.forEach((_, index) => {
    draft.imageSeq++
    const token = imageToken(draft.imageSeq)
    const next = replaceAllShiftingSpans(restored, restoredSpans, placeholder(index), token)
    restored = next.text
    restoredSpans = next.spans
    draft.attachments.push(attachmentOf(token, images[index]!))
  })

  const keep = draft.text.trimEnd()
  const prefixOffset = keep === '' ? 0 : keep.length + PARAGRAPH_BREAK.length
  const nextText = keep === '' ? restored : keep + PARAGRAPH_BREAK + restored
  const keptSpans = keep === '' ? [] : draft.commandSpans.filter((span) => span.end <= keep.length)
  const shiftedRestored = restoredSpans.map((span) => ({
    start: span.start + prefixOffset,
    end: span.end + prefixOffset,
    name: span.name,
  }))
  draft.text = nextText
  draft.commandSpans = normalizeCommandSpans(nextText, [...keptSpans, ...shiftedRestored])
  let cursor = draft.text.length
  for (const image of rest) cursor = attachImage(draft, image, image.name ?? undefined, cursor)
  return cursor
}

function attachmentOf(token: string, image: NamedImage): Attachment {
  const { name, ...data } = image
  return { token, image: data, name: name ?? undefined }
}

// The text and images to send: the attached images whose token is still in the text, in the
// order they were attached (which is the order of their numbers).
export function submissionOf(draft: Draft): Submission {
  const images = draft.attachments
    .filter((attachment) => draft.text.includes(attachment.token))
    .map((attachment) => attachment.image)
  return { text: draft.text, images }
}

export function clearDraft(draft: Draft): void {
  draft.text = ''
  draft.shell = false
  draft.attachments = []
  draft.imageSeq = 0
  draft.commandSpans = []
}
