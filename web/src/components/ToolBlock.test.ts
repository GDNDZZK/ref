import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { nextTick, ref, shallowReactive } from 'vue'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import editWarningsPart from '../../../crates/proto/fixtures/part/tool_done_edit_warnings.json'
import { chatScrollKey } from '../composables/chatScroll.ts'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { ToolBlock as ToolBlockModel } from '../model/blocks.ts'
import type { ChatSession } from '../model/chatSession.ts'
import type { JsonValue, Part } from '../proto/generated'
import { info } from '../model/testMessages.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import ToolBlock from './ToolBlock.vue'

const highlightDiffRowsSpy = vi.hoisted(() => vi.fn())

vi.mock('../highlight/rowTokens.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../highlight/rowTokens.ts')>()
  return {
    ...actual,
    highlightDiffRows: (...args: Parameters<typeof actual.highlightDiffRows>) => {
      highlightDiffRowsSpy(...args)
      return actual.highlightDiffRows(...args)
    },
  }
})

beforeEach(() => {
  highlightDiffRowsSpy.mockClear()
})

type ToolPart = Extract<Part, { type: 'tool' }>

function blockFromPart(part: ToolPart): ToolBlockModel {
  return {
    kind: 'tool',
    key: part.call_id,
    messageId: 'm1',
    stale: false,
    streaming: false,
    callId: part.call_id,
    name: part.name,
    purpose: part.purpose,
    state: part.state,
    input: part.input as JsonValue,
    rawInput: part.raw_input,
    output: part.output,
    meta: (part.meta ?? null) as JsonValue | null,
    time: part.time,
    timeEnd: part.time_end,
    runAt: part.run_at ?? null,
    permission: undefined,
    question: undefined,
    images: [],
  }
}

function mountToolBlock(block: ToolBlockModel, detailsExpanded = false) {
  const session = shallowReactive({
    detailsExpanded,
    permissions: [],
    isSendingAnswer: () => false,
    answerPermission: vi.fn().mockResolvedValue(undefined),
    answerQuestion: vi.fn().mockResolvedValue(undefined),
    stop: vi.fn().mockResolvedValue(undefined),
    runDelayedTool: vi.fn().mockResolvedValue(true),
    questionForm: vi.fn(),
  })

  const pinia = createPinia()
  const workspace = useWorkspaceStore(pinia)
  const wrapper = mount(ToolBlock, {
    props: { block },
    global: {
      plugins: [pinia, createAppI18n(['en'])],
      provide: {
        [chatSessionKey as symbol]: session as unknown as ChatSession,
        [chatScrollKey as symbol]: {
          scroller: ref(null),
          hoveredMessageId: ref(''),
          holdHeader: vi.fn(),
          releaseHeader: vi.fn(),
        },
      },
    },
  })
  return Object.assign(wrapper, { session, workspace })
}

describe('ToolBlock', () => {
  it('renders meta.warnings below the diff from tool_done_edit_warnings.json', () => {
    const part = editWarningsPart as unknown as ToolPart
    const wrapper = mountToolBlock(blockFromPart(part), true)

    const diffEl = wrapper.get('.rows').element
    const warningEl = wrapper.get('.warning').element
    expect(warningEl.textContent).toBe('Recovered: file changed since read; line numbers remapped.')
    expect(diffEl.compareDocumentPosition(warningEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  it('renders a compact answered summary on a collapsed question tool card', () => {
    const questionBlock: ToolBlockModel = {
      ...blockFromPart(editWarningsPart as unknown as ToolPart),
      name: 'question',
      purpose: 'Ask user',
      input: { questions: [{ header: 'Loop bound', question: 'How?' }] },
      output: 'Loop bound: Range',
      meta: { answers: [['Range']] },
    }
    const wrapper = mountToolBlock(questionBlock, false)
    expect(wrapper.find('.summary.answered').text()).toBe('Loop boundRange')
  })

  it('shows path, counts, first 8 diff rows and +N more on a collapsed write/edit card', () => {
    const longDiff = [
      '--- a/src/file.ts',
      '+++ b/src/file.ts',
      '@@ -1,6 +1,6 @@',
      ' line 1',
      '-old 2',
      '+new 2',
      ' line 3',
      ' line 4',
      ' line 5',
      ' line 6',
    ].join('\n')
    const editBlock: ToolBlockModel = {
      ...blockFromPart(editWarningsPart as unknown as ToolPart),
      name: 'write',
      input: { path: 'src/file.ts', content: 'hello' },
      output: 'Wrote src/file.ts',
      meta: { path: '/work/src/file.ts', diff: longDiff, added: 3, removed: 1 },
    }
    const wrapper = mountToolBlock(editBlock, false)
    expect(wrapper.get('.diff-preview .diff-file').text()).toBe('/work/src/file.ts')
    expect(wrapper.get('.diff-preview .diff-file').attributes('title')).toBe('/work/src/file.ts')
    expect(wrapper.get('.diff-preview .diff-added').text()).toBe('+3')
    expect(wrapper.get('.diff-preview .diff-removed').text()).toBe('-1')
    expect(wrapper.findAll('.diff-preview .row')).toHaveLength(8)
    expect(wrapper.get('.diff-preview .more-note').text()).toBe('+2 more')
  })

  it('renders full diff and warnings without Input or Output when write/edit is expanded', () => {
    const part = editWarningsPart as unknown as ToolPart
    const wrapper = mountToolBlock(blockFromPart(part), true)
    expect(wrapper.find('.diff-preview').exists()).toBe(false)
    expect(wrapper.find('.rows .row.added').exists()).toBe(true)
    expect(wrapper.get('.warning').text()).toBe('Recovered: file changed since read; line numbers remapped.')
    expect(wrapper.text()).not.toContain('Input')
    expect(wrapper.text()).not.toContain('Output')
    expect(wrapper.text()).not.toContain('Edited src/parser.rs')
    expect(wrapper.find('pre.text').exists()).toBe(false)
  })

  it('renders bottom .delay-bar with Run now and Cancel buttons when delayed', async () => {
    const delayedBlock: ToolBlockModel = {
      ...blockFromPart(editWarningsPart as unknown as ToolPart),
      callId: 'c_delay',
      state: 'delayed',
      runAt: Date.now() + 5000,
    }
    const wrapper = mountToolBlock(delayedBlock, false)

    expect(wrapper.find('.header button').exists()).toBe(false)
    expect(wrapper.find('.delay-bar.open').exists()).toBe(true)
    expect(wrapper.find('.body.open').exists()).toBe(false)

    const runNowBtn = wrapper.get('[data-delay-action="run-now"]')
    const cancelBtn = wrapper.get('[data-delay-action="cancel"]')
    const expectedKey = /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent || '')
      ? '⌘↵'
      : 'Ctrl+↵'
    expect(runNowBtn.text()).toContain('Run now')
    expect(runNowBtn.get('kbd').text()).toBe(expectedKey)
    expect(cancelBtn.text()).toContain('Cancel')
    expect(cancelBtn.get('kbd').text()).toBe('Esc')

    await runNowBtn.trigger('click')
    expect(wrapper.session.runDelayedTool).toHaveBeenCalledWith('c_delay')

    await cancelBtn.trigger('click')
    expect(wrapper.session.stop).toHaveBeenCalledTimes(1)
  })

  it('keeps collapsed diff previews unhighlighted and highlights expanded edit cards', async () => {
    const part = editWarningsPart as unknown as ToolPart
    const block = blockFromPart(part)
    const collapsed = mountToolBlock(block, false)
    await flushPromises()
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(collapsed.find('.diff-preview .row.added').exists()).toBe(true)
    expect(collapsed.get('.diff-preview .row.added .text').text().length).toBeGreaterThan(0)
    expect(collapsed.find('.diff-preview .row.added .token').exists()).toBe(false)
    expect(highlightDiffRowsSpy).not.toHaveBeenCalled()
    collapsed.unmount()

    const expanded = mountToolBlock(block, true)
    await flushPromises()
    await vi.waitFor(() => expect(expanded.find('.rows .row.added .token').exists()).toBe(true))
    expect(highlightDiffRowsSpy).toHaveBeenCalledTimes(1)
    expect(expanded.find('pre.text').exists()).toBe(false)

    expanded.session.detailsExpanded = false
    await nextTick()
    await flushPromises()
    expect(expanded.find('.body .rows .row.added .token').exists()).toBe(false)
    expect(highlightDiffRowsSpy).toHaveBeenCalledTimes(1)
    expanded.unmount()
  })

  it('hides the delayed Run now / Cancel bar in readonly mode', async () => {
    const pinia = createPinia()
    useConnectionStore(pinia).hello = { server_version: '0.2.8', cwd: '', readonly: true }
    const block: ToolBlockModel = {
      kind: 'tool',
      key: 'c_delay_ro',
      messageId: 'm1',
      stale: false,
      streaming: false,
      callId: 'c_delay_ro',
      name: 'bash',
      purpose: 'Delayed command',
      state: 'delayed',
      input: { command: 'rm -rf tmp' },
      rawInput: '{"command":"rm -rf tmp"}',
      output: null,
      meta: null,
      time: 1000,
      timeEnd: null,
      runAt: Date.now() + 5000,
      permission: undefined,
      question: undefined,
      images: [],
    }
    const session = shallowReactive({
      detailsExpanded: false,
      permissions: [],
      isSendingAnswer: () => false,
      questionForm: () => undefined,
      runDelayedTool: vi.fn().mockResolvedValue(true),
      stop: vi.fn().mockResolvedValue(undefined),
    })
    const wrapper = mount(ToolBlock, {
      props: { block },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: {
          [chatSessionKey as symbol]: session as unknown as ChatSession,
          [chatScrollKey as symbol]: {
            scroller: ref(null),
            hoveredMessageId: ref(''),
            holdHeader: vi.fn(),
            releaseHeader: vi.fn(),
          },
        },
      },
    })
    expect(wrapper.find('.delay-bar').exists()).toBe(false)
    expect(wrapper.get('.status.delayed').text()).toContain('Runs in')
    wrapper.unmount()
  })

  it('constrains folding grid columns and diff preview header so wide previews scroll horizontally', () => {
    const source = readFileSync(resolve(process.cwd(), 'src/components/ToolBlock.vue'), 'utf8')
    expect(source).toMatch(/\.body\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\);/s)
    expect(source).toMatch(/\.diff-slot\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\);/s)
    expect(source).toMatch(/\.delay-bar\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\);/s)
    expect(source).toMatch(/\.fold\s*\{[^}]*min-width:\s*0;/s)
    expect(source).toMatch(/\.diff-file\s*\{[^}]*min-width:\s*0;[^}]*text-overflow:\s*ellipsis;/s)
    expect(source).toMatch(/\.diff-added\s*\{[^}]*flex:\s*none;/s)
    expect(source).toMatch(/\.diff-removed\s*\{[^}]*flex:\s*none;/s)
  })

  it('syncs collapsed detail with live/history sessionLabel for cross-session tools only', async () => {
    const base = blockFromPart(editWarningsPart as unknown as ToolPart)
    const sendMount = mountToolBlock({
      ...base,
      name: 'send_message',
      input: { to: 'worker-1', message: 'hi' },
      output: 'Delivered to "worker-1" (ses_worker). Message id msg_1.',
      meta: { session_id: 'ses_worker', message_id: 'msg_1' },
    })
    expect(sendMount.get('.detail').text()).toBe('→ worker-1')

    sendMount.workspace.history = [
      info({ id: 'ses_worker', name: 'worker-1', title: 'Hist Title', live: false }),
    ]
    await sendMount.vm.$nextTick()
    expect(sendMount.get('.detail').text()).toBe('→ Hist Title')

    const liveWorker = info({ id: 'ses_worker', name: 'worker-1', title: 'Live Title' })
    sendMount.workspace.onFrame({ kind: 'sessions', sessions: [liveWorker] })
    await sendMount.vm.$nextTick()
    expect(sendMount.get('.detail').text()).toBe('→ Live Title')

    sendMount.workspace.onFrame({
      kind: 'event',
      session_id: 'ses_worker',
      event: { type: 'info', info: { ...liveWorker, title: 'Updated Title' } },
    })
    await sendMount.vm.$nextTick()
    expect(sendMount.get('.detail').text()).toBe('→ Updated Title')
    sendMount.unmount()

    const createMount = mountToolBlock({
      ...base,
      name: 'create_session',
      input: { name: 'helper', agent: 'build' },
      output: 'Created session "helper" (id ses_child).',
      meta: { session_id: 'ses_child' },
    })
    createMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_child', name: 'helper', title: 'Child Task' })],
    })
    await createMount.vm.$nextTick()
    expect(createMount.get('.detail').text()).toBe('Child Task (build)')
    createMount.unmount()

    const resumeMount = mountToolBlock({
      ...base,
      name: 'resume_session',
      input: { session: 'helper', prompt: 'continue' },
      output: 'Resumed session "helper" (id ses_child).',
      meta: { session_id: 'ses_child' },
    })
    resumeMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_child', name: 'helper', title: 'Resumed Task' })],
    })
    await resumeMount.vm.$nextTick()
    expect(resumeMount.get('.detail').text()).toBe('Resumed Task')
    resumeMount.unmount()

    const closeMount = mountToolBlock({
      ...base,
      name: 'close_session',
      input: { session: 'ses_deleted' },
      output: 'Closed session "gone" (ses_deleted).',
      meta: { session_id: 'ses_deleted' },
    })
    expect(closeMount.get('.detail').text()).toBe('ses_deleted')
    closeMount.unmount()

    const readMount = mountToolBlock({
      ...base,
      name: 'read_session',
      input: { session: 'worker-1' },
      output: 'raw',
      meta: null,
    })
    readMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_worker', name: 'worker-1', title: 'Reader Target' })],
    })
    await readMount.vm.$nextTick()
    expect(readMount.get('.detail').text()).toBe('Reader Target')
    readMount.unmount()

    const contextMount = mountToolBlock({
      ...base,
      name: 'context_window',
      input: { session: 'worker-1' },
      output: 'raw',
      meta: null,
    })
    contextMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_worker', name: 'worker-1', title: 'Context Target' })],
    })
    await contextMount.vm.$nextTick()
    expect(contextMount.get('.detail').text()).toBe('Context Target')
    contextMount.unmount()

    const bashMount = mountToolBlock({
      ...base,
      name: 'bash',
      input: { command: 'echo worker-1' },
      output: 'worker-1',
      meta: null,
    })
    bashMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_worker', name: 'worker-1', title: 'Ignored' })],
    })
    await bashMount.vm.$nextTick()
    expect(bashMount.get('.detail').text()).toBe('$ echo worker-1')
    bashMount.unmount()
  })
})
