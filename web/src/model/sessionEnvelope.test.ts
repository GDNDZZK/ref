import { describe, expect, it } from 'vitest'
import { stripSessionEnvelope } from './sessionEnvelope.ts'

describe('stripSessionEnvelope', () => {
  it('strips peer header and footer and trims surrounding blank lines', () => {
    const raw = [
      '[Message from session "worker-1" (id ses_x)]',
      '',
      'Please check **parser**.',
      '',
      'Line two.',
      '',
      '[Reply with send_message to "ses_x" if a reply is needed. Do not reply only to acknowledge.]',
    ].join('\n')

    expect(stripSessionEnvelope('peer', raw)).toBe('Please check **parser**.\n\nLine two.')
  })

  it('strips spawn header and optional report reminder footer', () => {
    const withFooter = [
      '[Session created by "main" (id ses_p)]',
      'Implement the feature.',
      '[When you finish or get blocked, report the result to "main" with send_message (to: "ses_p").]',
    ].join('\n')
    expect(stripSessionEnvelope('spawn', withFooter)).toBe('Implement the feature.')

    const withoutFooter = '[Session created by "main" (id ses_p)]\n\nImplement the feature.\n'
    expect(stripSessionEnvelope('spawn', withoutFooter)).toBe('Implement the feature.')
  })

  it('handles CRLF line endings and trailing newlines', () => {
    const raw = '[Message from session "a" (id s1)]\r\n\r\nHello\r\n[Reply with send_message to "s1"]\r\n'
    expect(stripSessionEnvelope('peer', raw)).toBe('Hello')
  })

  it('strips when only header or only footer is present', () => {
    expect(stripSessionEnvelope('peer', '[Message from session "a" (id s1)]\nBody')).toBe('Body')
    expect(stripSessionEnvelope('peer', 'Body\n[Reply with send_message to "s1"]')).toBe('Body')
    expect(stripSessionEnvelope('spawn', 'Body\n[When you finish or get blocked, report back.]')).toBe('Body')
  })

  it('falls back to original text when stripping leaves nothing', () => {
    const headerAndFooterOnly = [
      '[Message from session "a" (id s1)]',
      '',
      '[Reply with send_message to "s1"]',
    ].join('\n')
    expect(stripSessionEnvelope('peer', headerAndFooterOnly)).toBe(headerAndFooterOnly)

    const headerOnly = '[Session created by "main" (id ses_p)]'
    expect(stripSessionEnvelope('spawn', headerOnly)).toBe(headerOnly)

    const footerOnly = '[Reply with send_message to "s1"]'
    expect(stripSessionEnvelope('peer', footerOnly)).toBe(footerOnly)
  })

  it('leaves non-matching lines and other user sources unchanged', () => {
    const middle = 'Intro\n[Message from session "a" (id s1)]\nOutro'
    expect(stripSessionEnvelope('peer', middle)).toBe(middle)

    const peerLikeHuman = '[Message from session "a" (id s1)]\nBody\n[Reply with send_message to "s1"]'
    expect(stripSessionEnvelope('human', peerLikeHuman)).toBe(peerLikeHuman)
    expect(stripSessionEnvelope('reminder', peerLikeHuman)).toBe(peerLikeHuman)
    expect(stripSessionEnvelope('shell', peerLikeHuman)).toBe(peerLikeHuman)
    expect(stripSessionEnvelope('peer', '')).toBe('')
  })
})
