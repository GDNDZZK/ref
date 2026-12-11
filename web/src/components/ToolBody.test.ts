import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { beforeAll, describe, expect, it, vi } from 'vitest'
import { createAppI18n } from '../i18n/index.ts'
import { preloadMathEngine } from '../markdown/math.ts'
import type { ToolBlock } from '../model/blocks.ts'
import { info } from '../model/testMessages.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import ToolBody from './ToolBody.vue'

function makeToolBlock(overrides: Partial<ToolBlock> = {}): ToolBlock {
  return {
    kind: 'tool',
    key: 'a1:0',
    messageId: 'a1',
    streaming: false,
    stale: false,
    callId: 'c1',
    name: 'send_message',
    purpose: 'Send message',
    state: 'done',
    input: { to: 'worker-1', message: 'Hello **world**' },
    rawInput: '',
    output: 'Delivered to "worker-1" (ses_worker). Message id msg_99.',
    meta: { session_id: 'ses_worker', message_id: 'msg_99' },
    time: 0,
    timeEnd: 1,
    runAt: null,
    permission: undefined,
    question: undefined,
    images: [],
    ...overrides,
  }
}

function mountToolBody(block: ToolBlock) {
  const pinia = createPinia()
  setActivePinia(pinia)
  const workspace = useWorkspaceStore(pinia)
  const wrapper = mount(ToolBody, {
    props: { block },
    global: { plugins: [pinia, createAppI18n(['en'])] },
  })
  return { wrapper, workspace }
}

describe('ToolBody peer layout', () => {
  beforeAll(async () => {
    await preloadMathEngine()
  })

  it('renders rich markdown, code, math, and mermaid inside peer blockquotes', () => {
    const richMessage = [
      'Check **status** with [docs](https://example.invalid/doc) and $x^2$:',
      '',
      '$$y = a + b$$',
      '',
      '```ts',
      'const ok = true',
      '```',
      '',
      '```mermaid',
      'flowchart TD',
      '  A --> B',
      '```',
    ].join('\n')

    const { wrapper } = mountToolBody(
      makeToolBlock({
        name: 'send_message',
        input: { to: 'worker-1', message: richMessage },
      }),
    )

    const quote = wrapper.get('blockquote.quote')
    expect(quote.find('.rich-content').exists()).toBe(true)
    expect(quote.find('strong').text()).toBe('status')
    expect(quote.find('a[href="https://example.invalid/doc"]').exists()).toBe(true)
    expect(quote.find('img.math-inline-svg').exists()).toBe(true)
    expect(quote.find('img.math-block-svg').exists()).toBe(true)
    expect(quote.find('.code .language').text()).toBe('ts')
    expect(quote.find('.code .source').text()).toContain('const ok = true')
    expect(quote.find('.mermaid-block img.diagram').exists()).toBe(true)
    wrapper.unmount()
  })

  it('links peer header to target session and passes messageId, seq: 0, or plain id per tool', async () => {
    const { wrapper, workspace } = mountToolBody(makeToolBlock())
    workspace.onFrame({ kind: 'sessions', sessions: [info({ id: 'ses_worker', name: 'worker-1' })] })
    workspace.history = [info({ id: 'ses_hist', name: 'helper', live: false })]
    await wrapper.vm.$nextTick()

    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
    await wrapper.get('button.peer-link').trigger('click')
    expect(openSpy).toHaveBeenLastCalledWith('ses_worker', { messageId: 'msg_99' })
    wrapper.unmount()

    const createMount = mountToolBody(
      makeToolBlock({
        name: 'create_session',
        input: { name: 'helper', prompt: 'Investigate *bug*' },
        output: 'Created session "helper" (id ses_hist).',
        meta: { session_id: 'ses_hist' },
      }),
    )
    createMount.workspace.history = [info({ id: 'ses_hist', name: 'helper', live: false })]
    await createMount.wrapper.vm.$nextTick()
    const createOpenSpy = vi.spyOn(createMount.workspace, 'openSession').mockResolvedValue(undefined)
    expect(createMount.wrapper.find('blockquote.quote em').text()).toBe('bug')
    await createMount.wrapper.get('button.peer-link').trigger('click')
    expect(createOpenSpy).toHaveBeenLastCalledWith('ses_hist', { seq: 0 })
    createMount.wrapper.unmount()

    const resumeMount = mountToolBody(
      makeToolBlock({
        name: 'resume_session',
        input: { session: 'helper', prompt: 'Continue' },
        output: 'Resumed session "helper" (id ses_hist). Message id msg_res.',
        meta: { session_id: 'ses_hist', message_id: 'msg_res' },
      }),
    )
    resumeMount.workspace.history = [info({ id: 'ses_hist', name: 'helper', live: false })]
    await resumeMount.wrapper.vm.$nextTick()
    const resumeOpenSpy = vi.spyOn(resumeMount.workspace, 'openSession').mockResolvedValue(undefined)
    await resumeMount.wrapper.get('button.peer-link').trigger('click')
    expect(resumeOpenSpy).toHaveBeenLastCalledWith('ses_hist', { messageId: 'msg_res' })
    resumeMount.wrapper.unmount()

    const readMount = mountToolBody(
      makeToolBlock({
        name: 'read_session',
        input: { session: 'worker-1' },
        output: 'Session "worker-1" (id ses_worker)\n...',
        meta: null,
      }),
    )
    readMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_worker', name: 'worker-1' })],
    })
    await readMount.wrapper.vm.$nextTick()
    const readOpenSpy = vi.spyOn(readMount.workspace, 'openSession').mockResolvedValue(undefined)
    await readMount.wrapper.get('button.peer-link').trigger('click')
    expect(readOpenSpy).toHaveBeenLastCalledWith('ses_worker')
    readMount.wrapper.unmount()
  })

  it('resolves by name while running, prioritizes live over history, and disables missing or ambiguous targets', async () => {
    const runningMount = mountToolBody(
      makeToolBlock({
        name: 'send_message',
        state: 'running',
        input: { to: 'worker-1', message: 'ping' },
        output: null,
        meta: null,
      }),
    )
    runningMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_live', name: 'worker-1' })],
    })
    runningMount.workspace.history = [info({ id: 'ses_old', name: 'worker-1', live: false })]
    await runningMount.wrapper.vm.$nextTick()
    const runningSpy = vi.spyOn(runningMount.workspace, 'openSession').mockResolvedValue(undefined)
    await runningMount.wrapper.get('button.peer-link').trigger('click')
    expect(runningSpy).toHaveBeenCalledWith('ses_live')
    runningMount.wrapper.unmount()

    const ambiguousMount = mountToolBody(
      makeToolBlock({
        name: 'read_session',
        input: { session: 'dup' },
        output: 'unknown format',
        meta: null,
      }),
    )
    ambiguousMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_1', name: 'dup' }), info({ id: 'ses_2', name: 'dup' })],
    })
    await ambiguousMount.wrapper.vm.$nextTick()
    expect(ambiguousMount.wrapper.find('button.peer-link').exists()).toBe(false)
    expect(ambiguousMount.wrapper.find('.peer span.info.strong').text()).toBe('dup')
    ambiguousMount.wrapper.unmount()

    const deletedMount = mountToolBody(
      makeToolBlock({
        name: 'close_session',
        input: { session: 'ses_deleted' },
        output: 'Closed session "gone" (ses_deleted).',
        meta: { session_id: 'ses_deleted' },
      }),
    )
    expect(deletedMount.wrapper.find('button.peer-link').exists()).toBe(false)
    expect(deletedMount.wrapper.find('.peer span.info.strong').text()).toBe('ses_deleted')
    deletedMount.wrapper.unmount()
  })

  it('falls back to generic layout for list_sessions and resolves message_status recipients from output', async () => {
    const listMount = mountToolBody(
      makeToolBlock({
        name: 'list_sessions',
        input: {},
        output: 'ses_1',
        meta: null,
      }),
    )
    expect(listMount.wrapper.find('.peer').exists()).toBe(false)
    listMount.wrapper.unmount()

    const statusMount = mountToolBody(
      makeToolBlock({
        name: 'message_status',
        input: { message_id: 'msg_42' },
        output: 'Message msg_42 to "worker-1" (ses_worker): read',
        meta: null,
      }),
    )
    statusMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_worker', name: 'worker-1' })],
    })
    await statusMount.wrapper.vm.$nextTick()
    const statusSpy = vi.spyOn(statusMount.workspace, 'openSession').mockResolvedValue(undefined)
    expect(statusMount.wrapper.get('button.peer-link').text()).toBe('worker-1')
    await statusMount.wrapper.get('button.peer-link').trigger('click')
    expect(statusSpy).toHaveBeenCalledWith('ses_worker', { messageId: 'msg_42' })
    statusMount.wrapper.unmount()
  })
})
