// Splits composer draft text into plain segments, `[Image N]` attachment tokens, and bound `/command` tokens.

import type { CommandSpan } from '../composer/draft.ts'
import { hasImageTokens, splitImageTokens } from './imageTokens.ts'

export type ComposerTokenKind = 'plain' | 'image' | 'command'

export interface ComposerSegment {
  text: string
  kind: ComposerTokenKind
}

export function hasComposerTokens(text: string, commandSpans: readonly CommandSpan[]): boolean {
  return commandSpans.length > 0 || hasImageTokens(text)
}

export function splitComposerTokens(text: string, commandSpans: readonly CommandSpan[]): ComposerSegment[] {
  if (text === '') return []
  if (commandSpans.length === 0) {
    return splitImageTokens(text).map((segment) => ({
      text: segment.text,
      kind: segment.isImageToken ? 'image' : 'plain',
    }))
  }

  const segments: ComposerSegment[] = []
  let pos = 0
  for (const span of commandSpans) {
    if (span.start < pos || span.start >= span.end || span.end > text.length) continue
    if (span.start > pos) {
      for (const segment of splitImageTokens(text.slice(pos, span.start))) {
        segments.push({
          text: segment.text,
          kind: segment.isImageToken ? 'image' : 'plain',
        })
      }
    }
    segments.push({ text: text.slice(span.start, span.end), kind: 'command' })
    pos = span.end
  }

  if (pos < text.length) {
    for (const segment of splitImageTokens(text.slice(pos))) {
      segments.push({
        text: segment.text,
        kind: segment.isImageToken ? 'image' : 'plain',
      })
    }
  }
  return segments
}
