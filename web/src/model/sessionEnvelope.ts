import type { UserSource } from './blocks.ts'

interface EnvelopePrefixes {
  header: string
  footer: string
}

const ENVELOPE_PREFIXES: Partial<Record<UserSource, EnvelopePrefixes>> = {
  peer: {
    header: '[Message from session',
    footer: '[Reply with send_message',
  },
  spawn: {
    header: '[Session created by',
    footer: '[When you finish or get blocked',
  },
}

function isBlankLine(line: string): boolean {
  return line.trim() === ''
}

// Strips the transport header/footer added around peer and spawn messages so the UI
// displays only the body while keeping the raw text intact for copying.
export function stripSessionEnvelope(source: UserSource, text: string): string {
  const prefixes = ENVELOPE_PREFIXES[source]
  if (!prefixes || text === '') return text

  const lines = text.split(/\r?\n/)
  let start = 0
  let end = lines.length - 1

  while (start <= end && isBlankLine(lines[start]!)) start++
  while (end >= start && isBlankLine(lines[end]!)) end--
  if (start > end) return text

  let stripped = false
  if (lines[start]!.startsWith(prefixes.header)) {
    start++
    stripped = true
  }
  if (start <= end && lines[end]!.startsWith(prefixes.footer)) {
    end--
    stripped = true
  }
  if (!stripped) return text

  while (start <= end && isBlankLine(lines[start]!)) start++
  while (end >= start && isBlankLine(lines[end]!)) end--
  if (start > end) return text

  return lines.slice(start, end + 1).join('\n')
}
