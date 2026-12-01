import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

describe('SettingsDialog responsive layout styles', () => {
  it('prevents row flex-shrinking, fixed-height overlap, and button character wrapping on narrow screens', () => {
    const source = readFileSync(resolve(process.cwd(), 'src/components/dialogs/SettingsDialog.vue'), 'utf8')
    const rowMatch = source.match(/\.row\s*\{([^}]*)\}/s)
    expect(rowMatch).not.toBeNull()
    const rowRule = rowMatch![1]!
    expect(rowRule).toMatch(/\bflex:\s*none;/)
    expect(rowRule).toMatch(/\bflex-wrap:\s*wrap;/)
    expect(rowRule).toMatch(/\bmin-height:\s*48px;/)
    expect(rowRule).not.toMatch(/(?:^|[\s;])height:\s*\d/)

    expect(source).toMatch(/\.notifications\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.about\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.row\s+:deep\(\.dialog-button\)\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.row\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s)
    expect(source).toMatch(/\.window-controls\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(source).toMatch(/\.config-actions\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(source).toMatch(/\.window-info\s*\{[^}]*min-width:\s*0;/s)
    expect(source).toMatch(/\.backend-info\s*\{[^}]*min-width:\s*0;/s)
  })
})
