import { PartView } from './partView.ts'
import type { Segment } from './partView.ts'

export type { Segment } from './partView.ts'

export function isMermaidLanguage(language: string): boolean {
  return language.trim().toLowerCase() === 'mermaid'
}

// Splits complete text into markdown and fenced code segments using the same
// FenceSplitter-backed PartView as streamed assistant messages.
export function splitRichSegments(text: string): Segment[] {
  if (text === '') return []
  const view = new PartView(true)
  view.setText(text)
  view.finish()
  return [...view.segments]
}
