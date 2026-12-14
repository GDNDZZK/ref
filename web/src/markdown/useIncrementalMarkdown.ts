// Incremental paragraph-level Markdown segment rendering during streaming.

import { shallowRef, watch } from 'vue'
import type { Ref } from 'vue'
import { renderMarkdown } from './markdown.ts'
import { mathEngineVersion } from './math.ts'
import { findSafeCommitOffset, hasLinkReferenceDefinition } from './streamCommit.ts'

export interface MarkdownSegment {
  readonly key: number
  readonly html: string
}

interface CommittedSegment {
  readonly key: number
  readonly source: string
  html: string
}

export function useIncrementalMarkdown(
  source: () => { text: string; streaming: boolean; isDark: boolean },
): Readonly<Ref<readonly MarkdownSegment[]>> {
  const segments = shallowRef<readonly MarkdownSegment[]>([])
  let committed: CommittedSegment[] = []
  let committedOffset = 0
  let lastText = ''
  let wasStreaming = false
  let lastDark = false
  let lastMathVer = mathEngineVersion.value
  let nextKey = 0

  function update(): void {
    const { text, streaming, isDark } = source()
    const mathVer = mathEngineVersion.value

    if (lastText !== '' && !text.startsWith(lastText)) {
      committed = []
      committedOffset = 0
      wasStreaming = false
    }

    if (!streaming && !wasStreaming) {
      segments.value = text.trim() === '' ? [] : [{ key: 0, html: renderMarkdown(text, isDark) }]
      lastText = text
      lastDark = isDark
      lastMathVer = mathVer
      return
    }

    if (isDark !== lastDark || mathVer !== lastMathVer) {
      for (const seg of committed) {
        seg.html = renderMarkdown(seg.source, isDark)
      }
    }

    if (streaming) {
      wasStreaming = true
      const tail = text.slice(committedOffset)
      const delta = findSafeCommitOffset(tail)
      if (delta > 0) {
        committedOffset += delta
        const newSrc = tail.slice(0, delta)
        const html = renderMarkdown(newSrc, isDark)
        if (html.trim() !== '') {
          committed.push({ key: nextKey++, source: newSrc, html })
        }
      }

      const activeTail = text.slice(committedOffset)
      const tailHtml = activeTail.trim() === '' ? '' : renderMarkdown(activeTail, isDark)
      const nextSegments: MarkdownSegment[] = committed.map(({ key, html }) => ({ key, html }))
      if (tailHtml.trim() !== '') {
        nextSegments.push({ key: nextKey, html: tailHtml })
      }
      segments.value = nextSegments
    } else if (hasLinkReferenceDefinition(text)) {
      committed = []
      committedOffset = 0
      wasStreaming = false
      segments.value = [{ key: 0, html: renderMarkdown(text, isDark) }]
    } else {
      const rest = text.slice(committedOffset)
      committedOffset = text.length
      if (rest.trim() !== '') {
        const html = renderMarkdown(rest, isDark)
        if (html.trim() !== '') {
          committed.push({ key: nextKey++, source: rest, html })
        }
      }
      segments.value = committed.map(({ key, html }) => ({ key, html }))
    }

    lastText = text
    lastDark = isDark
    lastMathVer = mathVer
  }

  watch([() => source().text, () => source().streaming, () => source().isDark, mathEngineVersion], update, {
    immediate: true,
  })

  return segments
}
