import { describe, expect, it } from 'vitest'
import type { Message, SessionEvent } from '../proto/generated'
import type { Block } from './blocks.ts'
import {
  DEFAULT_MESSAGE_WINDOW_SIZE,
  DEFAULT_PAGE_SIZE,
  MAX_SERVER_PAGE_SIZE,
  Transcript,
} from './transcript.ts'
import {
  assistantMessage,
  info,
  questionRequest,
  reasoningPart,
  snapshot,
  textPart,
  toolPart,
  userMessage,
} from './testMessages.ts'

const LATER = 100_000 // a time by which the pacer has released everything

function setup() {
  const errors: string[] = []
  const transcript = new Transcript({ reportError: (message) => errors.push(message) })
  return { transcript, errors }
}

// Message footers are tested on their own; the other tests look at the content.
const content = (blocks: readonly Block[]) => blocks.filter((block) => block.kind !== 'meta')
const kinds = (blocks: readonly Block[]) => content(blocks).map((block) => block.kind)
const texts = (blocks: readonly Block[]) =>
  content(blocks).map((block) => ('text' in block ? block.text : ''))

// What the assistant message a1 shows so far.
function shownOf(transcript: Transcript): string {
  return texts(transcript.blocks.filter((block) => block.messageId === 'a1')).join('')
}

function textDelta(messageId: string, index: number, text: string): SessionEvent {
  return { type: 'delta', message_id: messageId, index, delta: { type: 'text', text } }
}

describe('Transcript: loading', () => {
  it('shows a snapshot at once, one block per part and per code fence', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([
        userMessage('u1', 'Fix it'),
        assistantMessage(
          'a1',
          [
            reasoningPart('Hmm'),
            textPart('Look:\n\n```rust\nlet x = 1;\n```\nDone.'),
            toolPart('c1', 'done'),
          ],
          { time_end: 1 },
        ),
      ]),
    )
    transcript.flush(0)

    expect(kinds(transcript.blocks)).toEqual(['user', 'reasoning', 'markdown', 'code', 'markdown', 'tool'])
    expect(texts(transcript.blocks)).toEqual(['Fix it', 'Hmm', 'Look:', 'let x = 1;', 'Done.', ''])
    expect(transcript.blocks.map((b) => b.key)).toEqual([
      'u1:user',
      'u1:meta',
      'a1:0',
      'a1:1:0',
      'a1:1:1',
      'a1:1:2',
      'a1:2',
      'a1:meta',
    ])
    expect(transcript.blocks.every((block) => !block.streaming)).toBe(true)
  })

  it('splits top-level math blocks while leaving fenced and quoted math untouched', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([
        userMessage('u1', 'Derive'),
        assistantMessage(
          'a1',
          [textPart('Intro:\n\n$$E = mc^2$$\n\n\\[\n\\frac{1}{2}\n\\]\n\n```tex\n$$x$$\n```\n\n> $$q$$')],
          { time_end: 1 },
        ),
      ]),
    )
    transcript.flush(0)
    expect(kinds(transcript.blocks)).toEqual(['user', 'markdown', 'math', 'math', 'code', 'markdown'])
    expect(texts(transcript.blocks)).toEqual([
      'Derive',
      'Intro:',
      'E = mc^2',
      '\\frac{1}{2}',
      '$$x$$',
      '> $$q$$',
    ])
  })

  it('marks streaming math blocks as closed once the closing delimiter arrives', () => {
    const { transcript } = setup()
    transcript.load(snapshot([userMessage('u1', 'go')], { info: info({ status: { state: 'busy' } }) }))
    transcript.flush(0)
    transcript.apply({ type: 'message', message: assistantMessage('a1', [textPart('')]) }, 0)
    transcript.apply(textDelta('a1', 0, 'Before\n$$\na = 1'), 0)
    transcript.flush(LATER)
    expect(kinds(transcript.blocks)).toEqual(['user', 'markdown', 'math'])
    expect(transcript.blocks.find((b) => b.kind === 'math')).toMatchObject({ streaming: true, text: '' })

    transcript.apply(textDelta('a1', 0, '\n$$\nAfter'), LATER)
    transcript.flush(LATER * 2)
    expect(kinds(transcript.blocks)).toEqual(['user', 'markdown', 'math', 'markdown'])
    expect(transcript.blocks.find((b) => b.kind === 'math')).toMatchObject({
      streaming: false,
      text: 'a = 1',
    })
  })

  it('distinguishes explicit SVG fence closure from message finish', () => {
    const { transcript } = setup()
    transcript.load(snapshot([userMessage('u1', 'draw')], { info: info({ status: { state: 'busy' } }) }))
    transcript.flush(0)
    transcript.apply({ type: 'message', message: assistantMessage('a1', [textPart('')]) }, 0)
    transcript.apply(textDelta('a1', 0, '```SVG\n<svg viewBox="0 0 10 10"><rect width="5" height="5"/>'), 0)
    transcript.flush(LATER)
    expect(transcript.blocks.find((b) => b.kind === 'code')).toMatchObject({
      language: 'SVG',
      streaming: true,
      fenceClosed: false,
    })

    // Closing fence closes the SVG block even while the assistant keeps streaming prose after it.
    transcript.apply(textDelta('a1', 0, '</svg>\n```\nStill writing...'), LATER)
    transcript.flush(LATER * 2)
    expect(transcript.blocks.find((b) => b.kind === 'code')).toMatchObject({
      language: 'SVG',
      streaming: false,
      fenceClosed: true,
    })
    // Unclosed SVG fence in a finished/truncated message has streaming: false and fenceClosed: false.
    const closedFences = [
      '~~~svg\r\n<svg viewBox="0 0 10 10"/>\r\n~~~',
      '',
      '````svg\n```\n<svg viewBox="0 0 10 10"/>\n````',
    ].join('\r\n')
    transcript.load(
      snapshot([
        userMessage('u2', 'replay'),
        assistantMessage('a2', [textPart(closedFences)], { time_end: 1 }),
        assistantMessage('a3', [textPart('```svg\n<svg viewBox="0 0 10 10"></svg>')], { time_end: 2 }),
      ]),
    )
    transcript.flush(0)
    const codeBlocks = transcript.blocks.filter((b) => b.kind === 'code')
    expect(codeBlocks).toHaveLength(3)
    expect(codeBlocks[0]).toMatchObject({ language: 'svg', streaming: false, fenceClosed: true })
    expect(codeBlocks[1]).toMatchObject({ language: 'svg', streaming: false, fenceClosed: true })
    expect(codeBlocks[2]).toMatchObject({ language: 'svg', streaming: false, fenceClosed: false })
  })
  it('puts a divider before every prompt but the first, and before the first when older rows exist', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([
        userMessage('u1', 'a'),
        assistantMessage('a1', [textPart('r')], { time_end: 1 }),
        userMessage('u2', 'b'),
      ]),
    )
    transcript.flush(0)
    const dividers = () =>
      transcript.blocks.flatMap((block) => (block.kind === 'user' ? [block.opensTurn] : []))
    expect(dividers()).toEqual([false, true])

    transcript.load(
      snapshot([userMessage('u1', 'a')], { more_before: true, start_seq: 1, total_messages: 2 }),
    )
    transcript.flush(0)
    expect(dividers()).toEqual([true])
  })

  it('leaves out dividers for shell output and reminders', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([
        userMessage('u1', 'a'),
        userMessage('s1', '$ ls', { kind: 'shell' }),
        userMessage('r1', 'remember', { kind: 'reminder' }),
        userMessage('p1', 'hi', { kind: 'peer', from_id: 'x', from_name: 'other', msg_id: 'm' }),
      ]),
    )
    transcript.flush(0)
    const users = transcript.blocks.flatMap((block) => (block.kind === 'user' ? [block] : []))
    expect(users.map((b) => b.opensTurn)).toEqual([false, false, false, true])
    expect(users[3]?.senderName).toBe('other')
    expect(users[3]?.senderId).toBe('x')
    expect(users[3]?.peerMessageId).toBe('m')
  })

  it('builds a dedicated instructions block without user or meta rows', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([
        userMessage('u1', 'read src/a.rs'),
        userMessage('i1', '<instructions path="/repo/src/AGENTS.md">\nRule\n</instructions>', {
          kind: 'instructions',
          paths: ['/repo/src/AGENTS.md'],
        }),
      ]),
    )
    transcript.flush(0)
    expect(transcript.blocks.map((block) => block.kind)).toEqual(['user', 'meta', 'instructions'])
    expect(transcript.blocks[2]).toMatchObject({
      kind: 'instructions',
      key: 'i1:instructions',
      messageId: 'i1',
      paths: ['/repo/src/AGENTS.md'],
      text: '<instructions path="/repo/src/AGENTS.md">\nRule\n</instructions>',
    })
  })

  it('reset replaces the history', () => {
    const { transcript } = setup()
    transcript.load(snapshot([userMessage('u1', 'old')]))
    transcript.apply(
      {
        type: 'reset',
        messages: [userMessage('u2', 'new')],
        more_before: false,
        total_messages: 1,
        start_seq: 0,
      },
      0,
    )
    transcript.flush(0)
    expect(texts(transcript.blocks)).toEqual(['new'])
  })

  it('removes a message', () => {
    const { transcript } = setup()
    transcript.load(snapshot([userMessage('u1', 'a'), userMessage('u2', 'b')]))
    transcript.apply({ type: 'removed', message_id: 'u2' }, 0)
    transcript.flush(0)
    expect(texts(transcript.blocks)).toEqual(['a'])
  })
})

describe('Transcript: streaming', () => {
  function streaming() {
    const env = setup()
    env.transcript.load(snapshot([userMessage('u1', 'go')], { info: info({ status: { state: 'busy' } }) }))
    env.transcript.flush(0)
    env.transcript.apply({ type: 'message', message: assistantMessage('a1', [textPart('')]) }, 0)
    return env
  }

  it('shows deltas gradually, not when they arrive', () => {
    const { transcript } = streaming()
    transcript.apply(textDelta('a1', 0, 'x'.repeat(100)), 0)

    transcript.flush(0)
    expect(shownOf(transcript)).toBe('')
    transcript.flush(100)
    const halfway = shownOf(transcript).length
    expect(halfway).toBeGreaterThan(30)
    expect(halfway).toBeLessThan(70)
    transcript.flush(LATER)
    expect(shownOf(transcript)).toBe('x'.repeat(100))
  })

  it('settle shows everything at once', () => {
    const { transcript } = streaming()
    transcript.apply(textDelta('a1', 0, 'hello world'), 0)
    transcript.settle()
    transcript.flush(0)
    expect(texts(transcript.blocks).at(-1)).toBe('hello world')
  })

  it('changes only the block that received text', () => {
    const { transcript } = streaming()
    transcript.apply({ type: 'part', message_id: 'a1', index: 1, part: toolPart('c1', 'done') }, 0)
    transcript.apply(textDelta('a1', 0, 'abc'), 0)
    transcript.flush(LATER)
    const before = [...transcript.blocks]

    transcript.apply(textDelta('a1', 0, 'def'), LATER)
    transcript.flush(LATER * 2)
    const after = transcript.blocks

    expect(after).toHaveLength(before.length)
    const changed = after.flatMap((block, i) => (block !== before[i] ? [block.key] : []))
    expect(changed).toEqual(['a1:0:0'])
  })

  it('returns false and keeps the array when nothing changed', () => {
    const { transcript } = streaming()
    transcript.flush(LATER)
    const blocks = transcript.blocks
    expect(transcript.flush(LATER + 16)).toBe(false)
    expect(transcript.blocks).toBe(blocks)
  })

  it('marks the last block of the last part as streaming while the session is busy', () => {
    const { transcript } = streaming()
    transcript.apply(textDelta('a1', 0, 'one\n\n```js\nx\n```\ntail'), 0)
    transcript.flush(LATER)
    const flags = content(transcript.blocks)
      .filter((b) => b.messageId === 'a1')
      .map((b) => b.streaming)
    expect(flags).toEqual([false, false, true])

    transcript.apply({ type: 'info', info: info({ status: { state: 'idle' } }) }, LATER)
    transcript.apply(
      {
        type: 'message',
        message: assistantMessage('a1', [textPart('one\n\n```js\nx\n```\ntail')], { time_end: 5 }),
      },
      LATER,
    )
    transcript.flush(LATER * 2)
    expect(transcript.blocks.every((b) => !b.streaming)).toBe(true)
  })

  it('keeps streaming until paced text is out, then shows the error', () => {
    const { transcript } = streaming()
    transcript.apply(textDelta('a1', 0, 'x'.repeat(100)), 0)
    transcript.apply(
      {
        type: 'message',
        message: assistantMessage('a1', [textPart('x'.repeat(100))], { time_end: 5, error: 'boom' }),
      },
      0,
    )
    transcript.apply({ type: 'info', info: info() }, 0)

    transcript.flush(50)
    expect(kinds(transcript.blocks).at(-1)).toBe('markdown')
    expect(transcript.blocks.at(-1)?.streaming).toBe(true)

    transcript.flush(LATER)
    transcript.flush(LATER + 16)
    expect(kinds(transcript.blocks).slice(-2)).toEqual(['markdown', 'error'])
    expect(transcript.blocks.at(-2)?.streaming).toBe(false)
  })

  it('does not show an interrupted turn as an error', () => {
    const { transcript } = streaming()
    transcript.apply(
      {
        type: 'message',
        message: assistantMessage('a1', [textPart('hi')], { time_end: 5, error: 'Aborted' }),
      },
      0,
    )
    transcript.flush(LATER)
    expect(kinds(transcript.blocks)).not.toContain('error')
  })

  it('shows rewritten text at once instead of pacing it', () => {
    const { transcript } = streaming()
    transcript.apply(textDelta('a1', 0, 'draft'), 0)
    transcript.flush(LATER)
    transcript.apply({ type: 'part', message_id: 'a1', index: 0, part: textPart('something else') }, LATER)
    transcript.flush(LATER)
    expect(texts(transcript.blocks).at(-1)).toBe('something else')
  })

  it('paces text a Part event adds to what was shown', () => {
    const { transcript } = streaming()
    transcript.apply(textDelta('a1', 0, 'abc'), 0)
    transcript.flush(LATER)
    transcript.apply(
      { type: 'part', message_id: 'a1', index: 0, part: textPart('abc' + 'd'.repeat(100)) },
      LATER,
    )
    transcript.flush(LATER)
    expect(texts(transcript.blocks).at(-1)).toBe('abc')
    transcript.flush(LATER * 2)
    expect(texts(transcript.blocks).at(-1)).toBe('abc' + 'd'.repeat(100))
  })

  it('builds a tool call from streamed arguments and reads the purpose early', () => {
    const { transcript } = streaming()
    transcript.apply(
      {
        type: 'part',
        message_id: 'a1',
        index: 1,
        part: { ...toolPart('c1', 'streaming'), purpose: '', raw_input: '', input: null },
      },
      0,
    )
    transcript.apply(
      {
        type: 'delta',
        message_id: 'a1',
        index: 1,
        delta: { type: 'tool_input', text: '{"purpose": "List fi' },
      },
      0,
    )
    transcript.flush(0)

    const tool = content(transcript.blocks).at(-1)
    expect(tool).toMatchObject({ kind: 'tool', state: 'streaming', purpose: 'List fi', streaming: true })
  })

  it('reports deltas that do not fit', () => {
    const { transcript, errors } = streaming()
    transcript.apply(
      { type: 'delta', message_id: 'a1', index: 0, delta: { type: 'reasoning', text: 'x' } },
      0,
    )
    transcript.apply({ type: 'delta', message_id: 'a1', index: 5, delta: { type: 'text', text: 'x' } }, 0)
    expect(errors).toHaveLength(2)
  })

  it('creates the part a delta starts', () => {
    const { transcript } = streaming()
    transcript.apply(
      { type: 'delta', message_id: 'a1', index: 1, delta: { type: 'reasoning', text: 'think' } },
      0,
    )
    transcript.flush(LATER)
    expect(kinds(transcript.blocks)).toEqual(['user', 'reasoning'])
  })

  it('ignores empty text and reasoning deltas on existing parts without scheduling frames', () => {
    const { transcript, errors } = streaming()
    transcript.flush(LATER)
    expect(transcript.needsFlush).toBe(false)

    transcript.apply(textDelta('a1', 0, ''), LATER)
    expect(transcript.needsFlush).toBe(false)
    expect(transcript.flush(LATER + 16)).toBe(false)
    expect(errors).toEqual([])

    // Wrong-type empty delta still reports an error.
    transcript.apply(
      { type: 'delta', message_id: 'a1', index: 0, delta: { type: 'reasoning', text: '' } },
      LATER + 16,
    )
    expect(errors).toHaveLength(1)
    expect(transcript.needsFlush).toBe(false)
  })

  it('allows one structural flush for an empty delta that creates a new part, then stops', () => {
    const { transcript } = streaming()
    transcript.flush(LATER)
    expect(transcript.needsFlush).toBe(false)

    transcript.apply(
      { type: 'delta', message_id: 'a1', index: 1, delta: { type: 'reasoning', text: '' } },
      LATER,
    )
    expect(transcript.needsFlush).toBe(true)
    transcript.flush(LATER)
    expect(transcript.needsFlush).toBe(false)
    expect(transcript.flush(LATER + 16)).toBe(false)

    // A non-empty delta on another part afterwards still paces and drains cleanly.
    transcript.apply(textDelta('a1', 0, 'hello'), LATER + 16)
    expect(transcript.needsFlush).toBe(true)
    transcript.flush(LATER * 2)
    expect(transcript.needsFlush).toBe(false)
    expect(shownOf(transcript)).toBe('hello')
  })
})

describe('Transcript: permissions', () => {
  it('attaches a pending request to its tool call until it is resolved', () => {
    const { transcript } = setup()
    transcript.load(snapshot([assistantMessage('a1', [toolPart('c1', 'awaiting_permission')])]))
    transcript.apply(
      {
        type: 'permission',
        request: {
          session_id: 's',
          message_id: 'a1',
          call_id: 'c1',
          tool: 'bash',
          purpose: 'p',
          input: {},
          time: 0,
        },
      },
      0,
    )
    transcript.flush(0)
    expect(transcript.blocks[0]).toMatchObject({ kind: 'tool', permission: { call_id: 'c1' } })

    transcript.apply({ type: 'permission_resolved', call_id: 'c1' }, 0)
    transcript.flush(0)
    expect(transcript.blocks[0]).toMatchObject({ kind: 'tool', permission: undefined })
  })
})

describe('Transcript: stopped before the backend loads the session again', () => {
  it('shows a stopped session as a load does: unfinished tools cancelled, nothing pending, the queue in the history', () => {
    const { transcript } = setup()
    const reply = assistantMessage('a1', [
      toolPart('c1'),
      toolPart('c2', 'awaiting_permission'),
      toolPart('c3', 'done'),
    ])
    transcript.load(
      snapshot([userMessage('u1', 'run it'), reply], {
        info: info({ status: { state: 'waiting_permission' } }),
        pending_permissions: [
          {
            session_id: 'ses_1',
            message_id: 'a1',
            call_id: 'c2',
            tool: 'bash',
            purpose: 'p',
            input: {},
            time: 0,
          },
        ],
        pending_questions: [questionRequest()],
        queued: [userMessage('u2', 'next')],
      }),
    )
    transcript.apply({ type: 'error', text: 'rate limited' }, 0)
    transcript.flush(0)
    expect(transcript.busy).toBe(true)
    expect(kinds(transcript.blocks).at(-1)).toBe('error')
    expect(content(transcript.blocks)[2]).toMatchObject({ kind: 'tool', permission: { call_id: 'c2' } })
    expect(content(transcript.blocks)[1]).toMatchObject({ kind: 'tool', question: { call_id: 'c1' } })

    transcript.markStopped(0)
    transcript.flush(LATER)

    expect(transcript.permissions.size).toBe(0)
    expect(transcript.questions.size).toBe(0)
    expect(transcript.queued).toEqual([])
    expect(transcript.totalMessages).toBe(3)
    expect(kinds(transcript.blocks)).toEqual(['user', 'tool', 'tool', 'tool', 'user'])
    const states = content(transcript.blocks).flatMap((block) => (block.kind === 'tool' ? [block.state] : []))
    expect(states).toEqual(['cancelled', 'cancelled', 'done'])
    const shown = content(transcript.blocks)
    expect(shown[2]).toMatchObject({ timeEnd: expect.any(Number), permission: undefined })
    expect(shown[1]).toMatchObject({ question: undefined })
    expect(texts(transcript.blocks)).toContain('next')
  })
})

describe('Transcript: message footers', () => {
  it('ends every message with a meta block carrying time, model and tokens', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([
        userMessage('u1', 'hi'),
        assistantMessage('a1', [textPart('ok')], {
          time: 10,
          time_end: 1210,
          agent: 'build',
          model: { provider: 'p', model: 'm', variant: 'high' },
          usage: { input: 100, output: 20, cache_read: 30, cache_write: 4, reasoning: 0 },
        }),
      ]),
    )
    transcript.flush(0)
    const metas = transcript.blocks.filter((block) => block.kind === 'meta')
    expect(metas[0]).toMatchObject({ messageId: 'u1', role: 'user', canUndo: true })
    expect(metas[1]).toMatchObject({
      messageId: 'a1',
      timeEnd: 1210,
      agent: 'build',
      model: 'p/m',
      variant: 'high',
      tokensIn: 134,
      tokensOut: 20,
      interrupted: false,
    })
  })

  it('formats meta model refs with optional provider and slashes in model id', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([
        assistantMessage('a1', [textPart('no provider')], {
          model: { provider: '', model: 'local-m' },
        }),
        assistantMessage('a2', [textPart('nested slash')], {
          model: { provider: 'openrouter', model: 'anthropic/claude-sonnet-4' },
        }),
        assistantMessage('a3', [textPart('empty model')], {
          model: { provider: 'p', model: '' },
        }),
      ]),
    )
    transcript.flush(0)
    const metas = transcript.blocks.filter((block) => block.kind === 'meta')
    expect(metas.map((meta) => meta.model)).toEqual(['local-m', 'openrouter/anthropic/claude-sonnet-4', null])
  })

  it('marks an interrupted reply instead of showing an error', () => {
    const { transcript } = setup()
    transcript.load(snapshot([assistantMessage('a1', [], { time_end: 1, error: 'Aborted' })]))
    transcript.flush(0)
    expect(transcript.blocks).toHaveLength(1)
    expect(transcript.blocks[0]).toMatchObject({ kind: 'meta', interrupted: true, failed: false })
  })

  it('lets only human prompts be undone', () => {
    const { transcript } = setup()
    transcript.load(snapshot([userMessage('u1', 'out', { kind: 'shell' })]))
    transcript.flush(0)
    expect(transcript.blocks[1]).toMatchObject({ kind: 'meta', canUndo: false })
  })
})

describe('Transcript: compaction', () => {
  const compacted = [
    userMessage('u1', 'old'),
    userMessage('c1', 'summary one', { kind: 'compaction' }),
    userMessage('u2', 'mid'),
    userMessage('c2', 'summary two', { kind: 'compaction' }),
    userMessage('u3', 'new'),
  ]

  const header = '[Context compacted. Summary of the conversation so far:]'
  const footer = '[Continue from here.]'
  const todo = '[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]'
  const gap = '\n\n'
  const wrap = (body: string): string => header + gap + body + gap + footer
  const summary = '## 进度\n正文中提到 [Continue from here.]，这句要保留。'
  const items = '- [ ] 等待\n- [~] 处理 **中文**\n- [x] 已完成\n- [-] 取消，说明含 [Continue from here.]'
  const todos = gap + todo + gap + items
  const raw = wrap(summary + todos)
  const display = summary + gap + items

  it('prepares only wrapped compaction display text', (): void => {
    const { transcript } = setup()
    transcript.load(snapshot([]))
    const check = (input: string, expected: string): void => {
      const message = userMessage('c1', input, { kind: 'compaction' })
      transcript.apply({ type: 'message', message }, 0)
      transcript.flush(0)
      expect(transcript.blocks).toHaveLength(1)
      const block = transcript.blocks[0]
      if (block?.kind !== 'compaction') throw new Error('Expected a compaction block')
      expect([block.displayText, block.displayText], input).toEqual([expected, expected])
      const descriptor = Object.getOwnPropertyDescriptor(block, 'displayText')
      expect(descriptor?.get).toBeTypeOf('function')
      expect(descriptor?.set).toBeUndefined()
      expect(descriptor).not.toHaveProperty('value')
      expect(block.text).toBe(input)
      expect(transcript.textOf(message.id)).toBe(input)
      expect(message.parts).toEqual([textPart(input)])
    }

    const crlf = (text: string): string => text.replaceAll('\n', '\r\n')
    check(raw, display)
    check(wrap(summary), summary)
    check(wrap('  ' + summary + '\t '), '  ' + summary + '\t ')
    check(crlf(raw), crlf(display))
    check(crlf(wrap(summary)), crlf(summary))
    check(wrap(summary + crlf(gap) + todo + gap + items), summary + crlf(gap) + items)
    check(wrap(raw), raw)
    check(wrap(summary + todos + todos), summary + todos + gap + items)
    const item = `- [~]   [link](https://example.com) ${todo}`
    const repeated = `${item}\n${item}`
    check(wrap(items + gap + todo + gap + repeated), items + gap + repeated)
    const fenced = '```text\n' + raw + '\n```'
    check(wrap(fenced + todos), fenced + gap + items)

    // Without a complete envelope and a summary before the snapshot, keep even the outer lines.
    for (const input of [
      summary,
      raw.slice(1),
      raw.slice(0, -1),
      'prefix ' + raw,
      raw + '\n',
      raw + ' extra',
      header.toLowerCase() + gap + summary + gap + footer,
      header + gap + summary + gap + footer.toUpperCase(),
      header + '\n' + summary + gap + footer,
      header + gap + summary + '\n' + footer,
      header + gap + summary + '\r\n\n' + footer,
      header + gap + footer,
      wrap(''),
      wrap(' \t '),
      wrap(todos),
      wrap(todo + gap + items),
      wrap(' \t' + todos),
    ]) {
      check(input, input)
    }

    // A questionable snapshot keeps the entire heading and list inside the known envelope.
    for (const list of [
      '',
      '- [ ]',
      '- [~] \t ',
      '- [X] done',
      '- [?] unknown',
      ' - [x] indented',
      '- [x]\tmissing space',
      items + '\n- continuation',
      items + '\n\n- [ ] gap',
      items + '\nextra',
      items + '\n',
      items + '\r- continuation',
    ]) {
      const body = summary + gap + todo + gap + list
      check(wrap(body), body)
    }
    for (const body of [
      summary + '\n> ' + todo + gap + items,
      summary + '\n' + todo + gap + items,
      summary + gap + todo + '\n' + items,
      summary + gap + todo.toUpperCase() + gap + items,
      summary + todos + gap + todo + gap + '- note',
      summary + gap + '~~~md' + todos,
      summary + gap + '````md\n```' + todos,
    ]) {
      check(wrap(body), body)
    }

    transcript.load(snapshot([userMessage('u1', raw), assistantMessage('a1', [textPart(raw)])]))
    transcript.flush(0)
    expect(kinds(transcript.blocks)).toEqual(['user', 'markdown'])
    expect(texts(transcript.blocks)).toEqual([raw, raw])
    for (const block of transcript.blocks) expect(block).not.toHaveProperty('displayText')
  })

  it('derives each compaction display from its own message across resets and paging', (): void => {
    const { transcript } = setup()
    const first = userMessage('c1', wrap(summary), { kind: 'compaction' })
    const second = userMessage('c2', raw, { kind: 'compaction' })
    const latest = { messageId: 'c2', text: raw, displayText: display, stale: false, last: true }
    const older = { messageId: 'c1', text: wrap(summary), displayText: summary, stale: true, last: false }
    transcript.load(snapshot([first]))
    transcript.flush(0)
    expect(transcript.blocks).toMatchObject([{ ...older, stale: false, last: true }])
    transcript.apply({ type: 'message', message: second }, 0)
    transcript.flush(0)
    expect(transcript.blocks).toMatchObject([older, latest])

    transcript.apply(
      {
        type: 'reset',
        messages: [second, userMessage('u3', 'next')],
        more_before: true,
        start_seq: 1,
        total_messages: 3,
      },
      0,
    )
    transcript.flush(0)
    expect(transcript.blocks[0]).toMatchObject(latest)
    transcript.prependPage([first], 0)
    transcript.flush(0)
    expect(transcript.blocks.slice(0, 2)).toMatchObject([older, latest])
    expect(transcript.textOf('c1')).toBe(wrap(summary))
    expect(transcript.textOf('c2')).toBe(raw)
  })

  it('draws compaction messages as one block and marks what came before the last as stale', () => {
    const { transcript } = setup()
    transcript.load(snapshot(compacted))
    transcript.flush(0)
    const stale = transcript.blocks.filter((block) => block.stale).map((block) => block.key)
    expect(stale).toEqual(['u1:user', 'u1:meta', 'c1:compaction', 'u2:user', 'u2:meta'])
    const dividers = transcript.blocks.filter((block) => block.kind === 'compaction')
    expect(dividers.map((block) => block.last)).toEqual([false, true])
  })

  it('refreshes the marks when a reset drops the last compaction', () => {
    const { transcript } = setup()
    transcript.load(snapshot(compacted))
    transcript.flush(0)
    transcript.apply(
      { type: 'reset', messages: compacted.slice(0, 3), more_before: false, total_messages: 3, start_seq: 0 },
      0,
    )
    transcript.flush(0)
    expect(transcript.blocks.filter((block) => block.kind === 'compaction')).toMatchObject([{ last: true }])
    expect(transcript.blocks.filter((block) => block.stale).map((block) => block.key)).toEqual([
      'u1:user',
      'u1:meta',
    ])
  })

  it('uses server last_compaction_seq on load and reset even when compaction is outside the window', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([userMessage('u3', 'new')], {
        more_before: true,
        start_seq: 4,
        total_messages: 5,
        last_compaction_seq: 3,
      }),
    )
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(3)
    expect(transcript.blocks.every((block) => !block.stale)).toBe(true)

    // Jump to an earlier range entirely before compaction seq 3: all loaded messages stay stale.
    transcript.replaceRange([compacted[0]!, compacted[1]!, compacted[2]!], 0, 5)
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(3)
    expect(transcript.blocks.every((block) => block.stale)).toBe(true)
    expect(transcript.blocks.filter((block) => block.kind === 'compaction')).toMatchObject([{ last: false }])

    // Reset with an out-of-window last_compaction_seq updates the tracked coordinate and marks pre-compaction pages stale.
    transcript.apply(
      {
        type: 'reset',
        messages: [userMessage('u4', 'after reset')],
        more_before: true,
        total_messages: 6,
        start_seq: 5,
        last_compaction_seq: 4,
      },
      0,
    )
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(4)
    expect(transcript.blocks.every((block) => !block.stale)).toBe(true)

    transcript.prependPage([compacted[0]!, compacted[1]!, compacted[2]!, compacted[3]!], 0)
    transcript.flush(0)
    expect(transcript.blocks.filter((block) => block.stale).map((block) => block.key)).toEqual([
      'u1:user',
      'u1:meta',
      'c1:compaction',
      'u2:user',
      'u2:meta',
      'c2:compaction',
    ])
  })

  it('retains learned compaction seq across tail eviction, range jumps, and live out-of-window compaction', () => {
    const { transcript } = setup()
    transcript.setWindowSize(1) // effectiveWindow = 2
    // Legacy backend omits last_compaction_seq; learned from the loaded window at seq 2.
    transcript.load(
      snapshot([userMessage('c1', 'summary', { kind: 'compaction' }), userMessage('u3', 'new')], {
        more_before: true,
        start_seq: 2,
        total_messages: 4,
      }),
    )
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(2)

    // Scrolling up evicts c1 and u3 from the tail, yet u1/u2 remain stale.
    const evicted = transcript.prependPage([userMessage('u1', 'old 1'), userMessage('u2', 'old 2')], 0)
    expect(evicted).toEqual(['u3', 'c1'])
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(2)
    expect(transcript.blocks.every((block) => block.stale)).toBe(true)

    // Live compaction message arriving out of window advances lastCompactionSeq and marks current window stale.
    transcript.load(snapshot([userMessage('u1', 'old 1'), userMessage('u2', 'old 2')], { total_messages: 2 }))
    transcript.replaceRange([userMessage('u1', 'old 1')], 0, 3)
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBeUndefined()
    expect(transcript.blocks.every((block) => !block.stale)).toBe(true)

    transcript.apply(
      { type: 'message', message: userMessage('c2', 'live summary', { kind: 'compaction' }) },
      0,
    )
    transcript.flush(0)
    expect(transcript.totalMessages).toBe(4)
    expect(transcript.lastCompactionSeq).toBe(3)
    expect(transcript.blocks.every((block) => block.stale)).toBe(true)

    // Jumping to a range that contains a newer compaction and then jumping earlier preserves the max seq.
    transcript.replaceRange(
      [userMessage('u4', 'mid'), userMessage('c3', 'newer summary', { kind: 'compaction' })],
      4,
      6,
    )
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(5)
    transcript.replaceRange([userMessage('u1', 'old 1')], 0, 6)
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(5)
    expect(transcript.blocks.every((block) => block.stale)).toBe(true)
  })

  it('updates lastCompactionSeq when messages are removed', () => {
    const { transcript } = setup()
    transcript.load(snapshot(compacted))
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(3)

    // Removing an earlier message decrements lastCompactionSeq.
    transcript.apply({ type: 'removed', message_id: 'u1' }, 0)
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(2)
    expect(transcript.blocks.filter((block) => block.kind === 'compaction')).toMatchObject([
      { last: false },
      { last: true },
    ])

    // Removing the last compaction message rescans the window and falls back to c1.
    transcript.apply({ type: 'removed', message_id: 'c2' }, 0)
    transcript.flush(0)
    expect(transcript.lastCompactionSeq).toBe(0)
    expect(transcript.blocks.filter((block) => block.kind === 'compaction')).toMatchObject([{ last: true }])
    expect(transcript.blocks.every((block) => !block.stale)).toBe(true)
  })
})

describe('Transcript: reset and older pages', () => {
  it('keeps the blocks of the messages a reset leaves alone', () => {
    const { transcript } = setup()
    transcript.load(snapshot([userMessage('u1', 'a'), userMessage('u2', 'b')]))
    transcript.flush(0)
    const before = transcript.blocks
    transcript.apply(
      {
        type: 'reset',
        messages: [userMessage('u1', 'a')],
        more_before: false,
        total_messages: 1,
        start_seq: 0,
      },
      0,
    )
    transcript.flush(0)
    expect(transcript.blocks).toHaveLength(2)
    expect(transcript.blocks[0]).toBe(before[0])
    expect(transcript.blocks[1]).toBe(before[1])
  })

  it('puts an older page above and moves the first turn divider', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot([userMessage('u2', 'b')], { more_before: true, start_seq: 1, total_messages: 2 }),
    )
    transcript.flush(0)
    expect(transcript.oldestMessageId).toBe('u2')
    transcript.prependPage([userMessage('u1', 'a')], 0)
    transcript.flush(0)
    expect(transcript.oldestMessageId).toBe('u1')
    const opens = transcript.blocks.filter((block) => block.kind === 'user').map((block) => block.opensTurn)
    expect(opens).toEqual([false, true])
  })
})

describe('Transcript: session error', () => {
  it('shows the last error after the messages unless the last message has it', () => {
    const { transcript } = setup()
    transcript.load(snapshot([assistantMessage('a1', [], { time_end: 1, error: 'boom' })]))
    transcript.apply({ type: 'error', text: 'boom' }, 0)
    transcript.flush(0)
    expect(transcript.blocks.filter((block) => block.kind === 'error')).toHaveLength(1)
    transcript.apply({ type: 'error', text: 'later' }, 0)
    transcript.flush(0)
    expect(transcript.blocks.at(-1)).toMatchObject({ kind: 'error', messageId: '', text: 'later' })
    transcript.clearError()
    transcript.flush(0)
    expect(transcript.blocks.at(-1)?.kind).toBe('meta')
  })

  it('keeps the error through message and reset events', () => {
    const { transcript } = setup()
    transcript.load(snapshot([userMessage('u1', 'a')]))
    transcript.apply({ type: 'error', text: 'boom' }, 0)
    transcript.apply({ type: 'reset', messages: [], more_before: false, total_messages: 0, start_seq: 0 }, 0)
    transcript.flush(0)
    expect(transcript.blocks).toMatchObject([{ kind: 'error', text: 'boom' }])
  })

  it('knows whether the newest tool call waits for its delay', () => {
    const { transcript } = setup()
    transcript.load(snapshot([assistantMessage('a1', [toolPart('c1', 'delayed')])]))
    expect(transcript.lastToolDelayed).toBe(true)
    expect(transcript.lastDelayedCallId).toBe('c1')
  })
})

describe('Transcript: continuous sliding window and pagination', () => {
  it('exports expected page and window constants', () => {
    expect([DEFAULT_PAGE_SIZE, MAX_SERVER_PAGE_SIZE, DEFAULT_MESSAGE_WINDOW_SIZE]).toEqual([100, 1000, 50])
  })

  it('derives pageSize and effectiveWindow from windowSize', () => {
    const { transcript } = setup()
    expect(transcript.pageSize).toBe(50)
    expect(transcript.effectiveWindow).toBe(100)
    expect(transcript.isUnlimited).toBe(false)

    transcript.setWindowSize(100)
    expect(transcript.pageSize).toBe(100)
    expect(transcript.effectiveWindow).toBe(200)

    transcript.setWindowSize(200)
    expect(transcript.pageSize).toBe(200)
    expect(transcript.effectiveWindow).toBe(400)

    transcript.setWindowSize(1500)
    expect(transcript.pageSize).toBe(1000)
    expect(transcript.effectiveWindow).toBe(3000)

    transcript.setWindowSize(0)
    expect(transcript.isUnlimited).toBe(true)
    expect(transcript.pageSize).toBe(100)
    expect(transcript.effectiveWindow).toBe(0)
  })

  it('tracks loadedStart, loadedEnd, totalMessages, seqOf, hasOlder, and hasNewer', () => {
    const { transcript } = setup()
    const msgs: Message[] = [userMessage('m3', 'three'), userMessage('m4', 'four')]
    transcript.load(snapshot(msgs, { more_before: true, total_messages: 5, start_seq: 3 }))
    transcript.flush(0)

    expect(transcript.loadedStart).toBe(3)
    expect(transcript.loadedEnd).toBe(5)
    expect(transcript.totalMessages).toBe(5)
    expect(transcript.totalCount).toBe(5)
    expect(transcript.residentCount).toBe(2)
    expect(transcript.hasOlder).toBe(true)
    expect(transcript.moreBefore).toBe(true)
    expect(transcript.hasNewer).toBe(false)
    expect(transcript.seqOf('m3')).toBe(3)
    expect(transcript.seqOf('m4')).toBe(4)
    expect(transcript.seqOf('missing')).toBeUndefined()
  })

  it('prependPage updates loadedStart and trims excess ended messages from tail', () => {
    const { transcript } = setup()
    transcript.setWindowSize(2) // pageSize=2, effectiveWindow=4
    const tail = [userMessage('m4', 'four'), userMessage('m5', 'five')]
    transcript.load(snapshot(tail, { more_before: true, start_seq: 4, total_messages: 6 }))
    transcript.flush(0)

    expect(transcript.prependPage([userMessage('m2', 'two'), userMessage('m3', 'three')], 2)).toEqual([])
    expect(transcript.loadedStart).toBe(2)
    expect(transcript.loadedEnd).toBe(6)
    expect(transcript.hasNewer).toBe(false)

    const evicted = transcript.prependPage([userMessage('m0', 'zero'), userMessage('m1', 'one')], 0)
    expect(evicted).toEqual(['m5', 'm4'])
    expect(transcript.loadedStart).toBe(0)
    expect(transcript.loadedEnd).toBe(4)
    expect(transcript.hasOlder).toBe(false)
    expect(transcript.hasNewer).toBe(true)
    expect(transcript.seqOf('m0')).toBe(0)
    expect(transcript.seqOf('m3')).toBe(3)
    expect(transcript.seqOf('m4')).toBeUndefined()
  })

  it('appendPage appends newer messages and trims excess ended messages from head', () => {
    const { transcript } = setup()
    transcript.setWindowSize(2) // effectiveWindow=4
    transcript.replaceRange([userMessage('m0', 'zero'), userMessage('m1', 'one')], 0, 6)
    transcript.flush(0)

    expect(transcript.appendPage([userMessage('m2', 'two'), userMessage('m3', 'three')], 2)).toEqual({
      evictedIds: [],
      trimmedCount: 0,
    })
    expect(transcript.loadedStart).toBe(0)
    expect(transcript.loadedEnd).toBe(4)

    const res = transcript.appendPage([userMessage('m4', 'four'), userMessage('m5', 'five')], 4)
    expect(res).toEqual({ evictedIds: ['m0', 'm1'], trimmedCount: 2 })
    expect(transcript.loadedStart).toBe(2)
    expect(transcript.loadedEnd).toBe(6)
    expect(transcript.hasOlder).toBe(true)
    expect(transcript.hasNewer).toBe(false)
    expect(transcript.seqOf('m2')).toBe(2)
    expect(transcript.seqOf('m5')).toBe(5)
  })

  it('exempts unended assistant messages from tail/head trimming and trimToTail', () => {
    const { transcript } = setup()
    transcript.setWindowSize(2) // effectiveWindow=4
    transcript.load(
      snapshot(
        [
          userMessage('m2', 'two'),
          userMessage('m3', 'three'),
          assistantMessage('a4', [textPart('streaming')]),
        ],
        { more_before: true, start_seq: 2, total_messages: 5 },
      ),
    )
    transcript.flush(0)

    const evictedTail = transcript.prependPage([userMessage('m0', 'zero'), userMessage('m1', 'one')], 0)
    expect(evictedTail).toEqual([]) // a4 at tail is unended, stops tail eviction to preserve continuity
    expect(transcript.residentCount).toBe(5)

    transcript.replaceRange(
      [assistantMessage('a0', [textPart('streaming')]), userMessage('m1', 'one'), userMessage('m2', 'two')],
      0,
      5,
    )
    expect(transcript.trimToTail(2)).toEqual([]) // a0 at head is unended
    expect(transcript.residentCount).toBe(3)
  })

  it('trimToTail keeps newest page on detach and unlimited (0) never evicts', () => {
    const { transcript } = setup()
    transcript.setWindowSize(3)
    const msgs = Array.from({ length: 6 }, (_, i) => userMessage(`m${i}`, `msg ${i}`))
    transcript.load(snapshot(msgs))
    expect(transcript.trimToTail(2)).toEqual(['m0', 'm1', 'm2', 'm3'])
    expect(transcript.loadedStart).toBe(4)
    expect(transcript.loadedEnd).toBe(6)
    expect(transcript.seqOf('m4')).toBe(4)

    transcript.setWindowSize(0)
    const big = Array.from({ length: 250 }, (_, i) => userMessage(`x${i}`, `msg ${i}`))
    transcript.load(snapshot(big))
    expect(transcript.prependPage([userMessage('p0', 'prev')], 0)).toEqual([])
    expect(transcript.trimToTail(50)).toEqual([])
    expect(transcript.residentCount).toBe(251)
  })

  it('handles live message and removed events when at tail vs viewing older history', () => {
    const { transcript } = setup()
    transcript.replaceRange([userMessage('m1', 'one'), userMessage('m2', 'two')], 1, 5)
    transcript.flush(0)

    // Viewing older history (loadedEnd 3 < totalMessages 5): live message only bumps totalMessages.
    transcript.apply({ type: 'message', message: userMessage('m5', 'five') }, 0)
    transcript.flush(0)
    expect(transcript.totalMessages).toBe(6)
    expect(transcript.loadedEnd).toBe(3)
    expect(transcript.seqOf('m5')).toBeUndefined()

    // Removing a message outside window decrements totalMessages.
    transcript.apply({ type: 'removed', message_id: 'm5' }, 0)
    expect(transcript.totalMessages).toBe(5)

    // Removing an in-window message removes it and reindexes subsequent seqs.
    transcript.apply({ type: 'removed', message_id: 'm1' }, 0)
    transcript.flush(0)
    expect(transcript.totalMessages).toBe(4)
    expect(transcript.loadedStart).toBe(1)
    expect(transcript.loadedEnd).toBe(2)
    expect(transcript.seqOf('m2')).toBe(1)

    // Jump to tail, then live message appends into entries.
    transcript.replaceRange([userMessage('m3', 'three')], 3, 4)
    transcript.apply({ type: 'message', message: userMessage('m4', 'four') }, 0)
    transcript.flush(0)
    expect(transcript.totalMessages).toBe(5)
    expect(transcript.loadedEnd).toBe(5)
    expect(transcript.seqOf('m4')).toBe(4)
  })

  it('deduplicates repeated out-of-window message events and converges on appendPage end', () => {
    const { transcript } = setup()
    transcript.replaceRange([userMessage('m1', 'one'), userMessage('m2', 'two')], 1, 5)
    transcript.flush(0)

    // Out-of-window streaming assistant message emits twice: totalMessages should only +1.
    transcript.apply({ type: 'message', message: assistantMessage('a5', [textPart('hi')]) }, 0)
    transcript.apply(
      { type: 'message', message: assistantMessage('a5', [textPart('hi there')], { time_end: 1 }) },
      0,
    )
    transcript.flush(0)
    expect(transcript.totalMessages).toBe(6)
    expect(transcript.loadedEnd).toBe(3)
    expect(transcript.hasNewer).toBe(true)

    // Removing that out-of-window message decrements totalMessages accurately by 1.
    transcript.apply({ type: 'removed', message_id: 'a5' }, 0)
    expect(transcript.totalMessages).toBe(5)

    // Empty appendPage or reachedEnd=true converges totalMessages to loadedEnd.
    transcript.appendPage([userMessage('m3', 'three')], 3, true)
    expect(transcript.loadedEnd).toBe(4)
    expect(transcript.totalMessages).toBe(4)
    expect(transcript.hasNewer).toBe(false)
  })

  it('preserves unloaded tail totalMessages when prependPage receives an empty page with moreBefore=false', () => {
    const { transcript } = setup()
    transcript.replaceRange([userMessage('m2', 'two'), userMessage('m3', 'three')], 2, 10)
    expect(transcript.hasOlder).toBe(true)
    expect(transcript.hasNewer).toBe(true)

    transcript.prependPage([], 0, false)
    expect(transcript.loadedStart).toBe(0)
    expect(transcript.loadedEnd).toBe(2)
    expect(transcript.totalMessages).toBe(8)
    expect(transcript.hasOlder).toBe(false)
    expect(transcript.hasNewer).toBe(true)
    expect(transcript.seqOf('m2')).toBe(0)
    expect(transcript.seqOf('m3')).toBe(1)
  })

  it('preserves totalMessages on partial appendPage and clears external ids once loadedEnd reaches totalMessages', () => {
    const { transcript } = setup()
    transcript.replaceRange([userMessage('m1', 'one'), userMessage('m2', 'two')], 1, 5)
    transcript.apply({ type: 'message', message: assistantMessage('a5', [textPart('hi')]) }, 0)
    expect(transcript.totalMessages).toBe(6)

    // Partial page (e.g. byte-capped) keeps totalMessages=6 and hasNewer=true.
    transcript.appendPage([userMessage('m3', 'three')], 3, false)
    expect(transcript.loadedEnd).toBe(4)
    expect(transcript.totalMessages).toBe(6)
    expect(transcript.hasNewer).toBe(true)

    // Reaching known totalMessages clears seenExternalIds even with reachedEnd=false.
    transcript.appendPage([userMessage('m4', 'four'), userMessage('m5', 'five')], 4, false)
    expect(transcript.loadedEnd).toBe(6)
    expect(transcript.totalMessages).toBe(6)
    expect(transcript.hasNewer).toBe(false)
  })

  it('findMessageSeq scans in reverse and returns global seq including loadedStart offset', () => {
    const { transcript } = setup()
    transcript.load(
      snapshot(
        [
          userMessage('u1', 'first'),
          assistantMessage('a1', [toolPart('c1', 'done')]),
          assistantMessage('a2', [toolPart('c2', 'done')]),
        ],
        { more_before: true, start_seq: 10, total_messages: 13 },
      ),
    )
    expect(transcript.findMessageSeq((m) => m.role === 'assistant')).toBe(12)
    expect(transcript.findMessageSeq((m) => m.id === 'a1')).toBe(11)
    expect(transcript.findMessageSeq((m) => m.id === 'missing')).toBeUndefined()
  })
})
