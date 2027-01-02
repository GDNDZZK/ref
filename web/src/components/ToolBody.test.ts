import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { beforeAll, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import { preloadMathEngine } from '../markdown/math.ts'
import type { ToolBlock } from '../model/blocks.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { info } from '../model/testMessages.ts'
import type { RefApi } from '../net/api.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useDialogsStore } from '../stores/dialogs.ts'
import { useNoticesStore } from '../stores/notices.ts'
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

function mountToolBody(block: ToolBlock, locale: 'en' | 'zh-CN' = 'en') {
  const pinia = createPinia()
  setActivePinia(pinia)
  const workspace = useWorkspaceStore(pinia)
  const dialogs = useDialogsStore(pinia)
  const wrapper = mount(ToolBody, {
    props: { block },
    global: {
      plugins: [pinia, createAppI18n([locale])],
      provide: { [chatSessionKey as symbol]: { id: 'ses_1' } as ChatSession },
    },
  })
  return { wrapper, workspace, dialogs }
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
      sessions: [info({ id: 'ses_worker', name: 'worker-1', title: '' })],
    })
    await statusMount.wrapper.vm.$nextTick()
    const statusSpy = vi.spyOn(statusMount.workspace, 'openSession').mockResolvedValue(undefined)
    expect(statusMount.wrapper.get('button.peer-link').text()).toBe('worker-1')
    await statusMount.wrapper.get('button.peer-link').trigger('click')
    expect(statusSpy).toHaveBeenCalledWith('ses_worker', { messageId: 'msg_42' })
    statusMount.wrapper.unmount()
  })

  it('batches remote peer targets beyond 200-entry history in one RPC, caches null misses, and re-resolves on history_changed', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore(pinia)
    const workspace = useWorkspaceStore(pinia)
    connection.state = 'open'
    const resolveSessions = vi.fn().mockResolvedValueOnce({
      ses_old_id: 'ses_old_id',
      'old-named': 'ses_old_named',
    })
    vi.spyOn(connection, 'getApi').mockReturnValue({
      resolveSessions,
      listHistory: vi.fn().mockResolvedValue([]),
      listHistoryPage: vi.fn().mockResolvedValue({ sessions: [], total: 0 }),
    } as unknown as RefApi)
    await workspace.refreshHistory()

    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
    const idWrapper = mount(ToolBody, {
      props: {
        block: makeToolBlock({
          key: 'a1:0',
          name: 'send_message',
          input: { to: 'old-peer', message: 'ping' },
          output: 'Delivered to "old-peer" (ses_old_id). Message id msg_10.',
          meta: { session_id: 'ses_old_id', message_id: 'msg_10' },
        }),
      },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: { id: 'ses_1' } as ChatSession },
      },
    })
    const nameWrapper = mount(ToolBody, {
      props: {
        block: makeToolBlock({
          key: 'a1:1',
          name: 'read_session',
          input: { session: 'old-named' },
          output: 'raw',
          meta: null,
        }),
      },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: { id: 'ses_1' } as ChatSession },
      },
    })

    await vi.waitFor(() => expect(resolveSessions).toHaveBeenCalledTimes(1))
    expect(resolveSessions).toHaveBeenCalledWith(['ses_old_id', 'old-named'])
    await nextTick()

    await idWrapper.get('button.peer-link').trigger('click')
    expect(openSpy).toHaveBeenLastCalledWith('ses_old_id', { messageId: 'msg_10' })
    await nameWrapper.get('button.peer-link').trigger('click')
    expect(openSpy).toHaveBeenLastCalledWith('ses_old_named')

    // history_changed clears cache; null response disables link without repeat RPCs.
    resolveSessions.mockResolvedValueOnce({ ses_old_id: null, 'old-named': null })
    workspace.onFrame({ kind: 'history_changed' })
    await vi.waitFor(() => expect(resolveSessions).toHaveBeenCalledTimes(2))
    await nextTick()
    expect(idWrapper.find('button.peer-link').exists()).toBe(false)
    expect(nameWrapper.find('button.peer-link').exists()).toBe(false)
    await Promise.resolve()
    await nextTick()
    expect(resolveSessions).toHaveBeenCalledTimes(2)
    idWrapper.unmount()
    nameWrapper.unmount()
  })

  it('degrades silently without error toast when backend does not support resolve_sessions', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore(pinia)
    const workspace = useWorkspaceStore(pinia)
    const notices = useNoticesStore(pinia)
    connection.state = 'open'
    const resolveSessions = vi
      .fn()
      .mockRejectedValueOnce(new Error('Invalid request: unknown variant `resolve_sessions`'))
    vi.spyOn(connection, 'getApi').mockReturnValue({
      resolveSessions,
      listHistory: vi.fn().mockResolvedValue([]),
      listHistoryPage: vi.fn().mockResolvedValue({ sessions: [], total: 0 }),
    } as unknown as RefApi)
    await workspace.refreshHistory()

    const wrapper = mount(ToolBody, {
      props: {
        block: makeToolBlock({
          name: 'close_session',
          input: { session: 'ses_legacy' },
          output: 'Closed session "legacy" (ses_legacy).',
          meta: { session_id: 'ses_legacy' },
        }),
      },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: { id: 'ses_1' } as ChatSession },
      },
    })

    await vi.waitFor(() => expect(resolveSessions).toHaveBeenCalledTimes(1))
    await Promise.resolve()
    await nextTick()
    expect(notices.notices).toEqual([])
    expect(wrapper.find('button.peer-link').exists()).toBe(false)
    wrapper.unmount()
  })

  it('syncs peerLabel with sessionLabel across tools and updates reactively', async () => {
    const { wrapper, workspace } = mountToolBody(makeToolBlock())
    expect(wrapper.find('.peer').text()).toBe('worker-1')

    workspace.history = [info({ id: 'ses_worker', name: 'worker-1', title: 'History Worker', live: false })]
    await nextTick()
    expect(wrapper.get('button.peer-link').text()).toBe('History Worker')

    const liveWorker = info({ id: 'ses_worker', name: 'worker-1', title: 'Live Worker' })
    workspace.onFrame({ kind: 'sessions', sessions: [liveWorker] })
    await nextTick()
    expect(wrapper.get('button.peer-link').text()).toBe('Live Worker')

    workspace.onFrame({
      kind: 'event',
      session_id: 'ses_worker',
      event: { type: 'info', info: { ...liveWorker, title: 'Renamed Worker' } },
    })
    await nextTick()
    expect(wrapper.get('button.peer-link').text()).toBe('Renamed Worker')
    wrapper.unmount()

    const createMount = mountToolBody(
      makeToolBlock({
        name: 'create_session',
        input: { name: 'helper', prompt: 'go' },
        output: 'Created session "helper" (id ses_child).',
        meta: { session_id: 'ses_child' },
      }),
    )
    createMount.workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_child', name: 'helper', title: 'Spawned Helper' })],
    })
    await nextTick()
    expect(createMount.wrapper.get('button.peer-link').text()).toBe('Spawned Helper')
    createMount.wrapper.unmount()
  })
})

describe('ToolBody grep and bash layouts', () => {
  it('renders full grep filter chips at the top for running, 0-match, and matched calls', () => {
    const fullInput = {
      pattern: 'renderMath',
      path: 'web/src',
      glob: '*.ts',
      literal: true,
      ignore_case: true,
      context: 2,
      limit: 50,
    }

    // Running grep without output still uses grep layout and shows single-row QueryBox (not raw JSON).
    const running = mountToolBody(
      makeToolBlock({
        name: 'grep',
        state: 'running',
        input: fullInput,
        output: null,
        meta: null,
      }),
    )
    expect(running.wrapper.find('.grep-filters .query-scroll.has-copy').exists()).toBe(true)
    expect(running.wrapper.get('.grep-filters .query-pattern').text()).toBe('renderMath')
    expect(running.wrapper.find('.grep-filters button.copy').exists()).toBe(true)
    expect(running.wrapper.findAll('.grep-filters .meta-sep')).toHaveLength(6)
    expect(running.wrapper.findAll('.grep-filters .meta-flag').map((el) => el.text())).toEqual([
      'literal',
      'ignore case',
    ])
    const runningFilters = running.wrapper.get('.grep-filters').text()
    expect(runningFilters).toContain('renderMath')
    expect(runningFilters).toContain('path')
    expect(runningFilters).toContain('web/src')
    expect(runningFilters).toContain('files')
    expect(runningFilters).toContain('*.ts')
    expect(runningFilters).toContain('literal')
    expect(runningFilters).toContain('ignore case')
    expect(runningFilters).toContain('context')
    expect(runningFilters).toContain('2')
    expect(runningFilters).toContain('limit')
    expect(runningFilters).toContain('50')
    expect(running.wrapper.find('.section .label').exists()).toBe(false)
    running.wrapper.unmount()

    // 0-match grep shows filters + No matches found + 0 matches chip.
    const empty = mountToolBody(
      makeToolBlock({
        name: 'grep',
        state: 'done',
        input: fullInput,
        output: 'No matches found.',
        meta: { matches: 0, files: 0 },
      }),
      'zh-CN',
    )
    const zhFilters = empty.wrapper.get('.grep-filters').text()
    expect(zhFilters).toContain('renderMath')
    expect(zhFilters).toContain('路径')
    expect(zhFilters).toContain('文件')
    expect(zhFilters).toContain('纯文本')
    expect(zhFilters).toContain('忽略大小写')
    expect(zhFilters).toContain('上下文')
    expect(zhFilters).toContain('2')
    expect(zhFilters).toContain('上限')
    expect(zhFilters).toContain('50')
    expect(empty.wrapper.text()).toContain('No matches found.')
    expect(empty.wrapper.text()).toContain('0 个文件中有 0 处匹配')
    empty.wrapper.unmount()

    // Matched grep shows filters above SourceLines, with no separator when pattern is alone.
    const matched = mountToolBody(
      makeToolBlock({
        name: 'grep',
        state: 'done',
        input: { pattern: 'foo' },
        output: '[a.ts#AB12]\n*1:foo()',
        meta: { matches: 1, files: 1 },
      }),
    )
    const filterEl = matched.wrapper.get('.grep-filters').element
    const listingEl = matched.wrapper.get('.rows').element
    expect(filterEl.compareDocumentPosition(listingEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(matched.wrapper.get('.grep-filters .query-pattern').text()).toBe('foo')
    expect(matched.wrapper.findAll('.grep-filters .meta-sep')).toHaveLength(0)
    matched.wrapper.unmount()

    // Grep output without filters (e.g. missing pattern) renders SourceLines safely without crashing.
    const noFilters = mountToolBody(
      makeToolBlock({
        name: 'grep',
        state: 'done',
        input: {},
        output: '[a.ts#AB12]\n*1:foo()',
        meta: { matches: 1, files: 1 },
      }),
    )
    expect(noFilters.wrapper.find('.grep-filters').exists()).toBe(false)
    expect(noFilters.wrapper.find('.rows').exists()).toBe(true)
    noFilters.wrapper.unmount()

    // Non-positive grep limit is omitted.
    const zeroLimit = mountToolBody(
      makeToolBlock({
        name: 'grep',
        state: 'done',
        input: { pattern: 'foo', limit: 0 },
        output: 'No matches found.',
        meta: { matches: 0, files: 0 },
      }),
    )
    expect(zeroLimit.wrapper.get('.grep-filters').text()).not.toContain('limit')
    zeroLimit.wrapper.unmount()
  })

  it('renders single-row find query box for running, 0-match, and matched calls', () => {
    const fullInput = {
      pattern: '*.ts',
      path: 'web/src',
      type: 'file',
      limit: 100,
    }

    // Running find without output still uses find layout and shows single-row QueryBox (not raw JSON).
    const running = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'running',
        input: fullInput,
        output: null,
        meta: null,
      }),
    )
    expect(running.wrapper.find('.find-filters .query-scroll.has-copy').exists()).toBe(true)
    expect(running.wrapper.get('.find-filters .query-pattern').text()).toBe('*.ts')
    expect(running.wrapper.find('.find-filters button.copy').exists()).toBe(true)
    expect(running.wrapper.findAll('.find-filters .meta-sep')).toHaveLength(3)
    const runningText = running.wrapper.get('.find-filters').text()
    expect(runningText).toContain('path')
    expect(runningText).toContain('web/src')
    expect(runningText).toContain('type')
    expect(runningText).toContain('files only')
    expect(runningText).toContain('limit')
    expect(runningText).toContain('100')
    expect(running.wrapper.find('.section .label').exists()).toBe(false)
    running.wrapper.unmount()

    // 0-match find renders localized filters + output message + 0 results chip.
    const empty = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'done',
        input: fullInput,
        output: 'No files found matching `*.ts` in web/src',
        meta: { count: 0 },
      }),
      'zh-CN',
    )
    const zhFilters = empty.wrapper.get('.find-filters').text()
    expect(zhFilters).toContain('*.ts')
    expect(zhFilters).toContain('路径')
    expect(zhFilters).toContain('web/src')
    expect(zhFilters).toContain('类型')
    expect(zhFilters).toContain('仅文件')
    expect(zhFilters).toContain('上限')
    expect(zhFilters).toContain('100')
    expect(empty.wrapper.text()).toContain('No files found matching `*.ts` in web/src')
    expect(empty.wrapper.text()).toContain('0 个结果')
    empty.wrapper.unmount()

    // Matched find renders QueryBox above FoundList.
    const matched = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'done',
        input: { pattern: '*.ts', path: 'web/src' },
        output: 'web/src/a.ts\nweb/src/dir/\n\n[Showing 2 of 2 results.]',
        meta: { count: 2 },
      }),
    )
    const filterEl = matched.wrapper.get('.find-filters').element
    const listEl = matched.wrapper.get('.paths').element
    expect(filterEl.compareDocumentPosition(listEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(matched.wrapper.text()).toContain('2 results')
    matched.wrapper.unmount()

    // Find with dir/any types and no pattern omits copy button and leading separator.
    const dirOnlyEn = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'done',
        input: { path: 'src', type: 'dir' },
        output: 'src/lib/',
        meta: { count: 1 },
      }),
    )
    expect(dirOnlyEn.wrapper.find('.find-filters .query-scroll').exists()).toBe(true)
    expect(dirOnlyEn.wrapper.find('.find-filters .query-scroll.has-copy').exists()).toBe(false)
    expect(dirOnlyEn.wrapper.find('.find-filters .query-pattern').exists()).toBe(false)
    expect(dirOnlyEn.wrapper.find('.find-filters button.copy').exists()).toBe(false)
    expect(dirOnlyEn.wrapper.findAll('.find-filters .meta-sep')).toHaveLength(1)
    expect(dirOnlyEn.wrapper.get('.find-filters').text()).toContain('dirs only')
    dirOnlyEn.wrapper.unmount()

    const anyZh = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'done',
        input: { path: 'src', type: 'any', limit: 0 },
        output: 'src/a.ts',
        meta: { count: 1 },
      }),
      'zh-CN',
    )
    expect(anyZh.wrapper.get('.find-filters').text()).toContain('全部')
    expect(anyZh.wrapper.get('.find-filters').text()).not.toContain('上限')
    anyZh.wrapper.unmount()

    // Find without filters renders FoundList safely without crashing.
    const noFilters = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'done',
        input: {},
        output: 'a.ts',
        meta: { count: 1 },
      }),
    )
    expect(noFilters.wrapper.find('.find-filters').exists()).toBe(false)
    expect(noFilters.wrapper.find('.paths').exists()).toBe(true)
    noFilters.wrapper.unmount()
  })

  it('renders ToolOutput with danger tone when grep or find errors, and falls back on unknown find type', () => {
    const grepError = mountToolBody(
      makeToolBlock({
        name: 'grep',
        state: 'error',
        input: { pattern: '[unclosed', path: 'web/src' },
        output: 'regex parse error:\n    [unclosed\n    ^\nerror: unclosed character class',
        meta: null,
      }),
    )
    expect(grepError.wrapper.find('.grep-filters').exists()).toBe(true)
    expect(grepError.wrapper.find('.rows').exists()).toBe(false)
    expect(grepError.wrapper.get('pre.text.danger').text()).toContain('unclosed character class')
    grepError.wrapper.unmount()

    const findError = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'error',
        input: { pattern: '*.ts', path: 'missing' },
        output: 'Not a directory: missing',
        meta: null,
      }),
    )
    expect(findError.wrapper.find('.find-filters').exists()).toBe(true)
    expect(findError.wrapper.find('.paths').exists()).toBe(false)
    expect(findError.wrapper.get('pre.text.danger').text()).toBe('Not a directory: missing')
    expect(findError.wrapper.text()).not.toContain('results')
    findError.wrapper.unmount()

    const findInvalidType = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'error',
        input: { path: 'src', type: 'SYMLINK' },
        output: 'invalid `type` "symlink" (expected file, dir or any)',
        meta: null,
      }),
    )
    expect(findInvalidType.wrapper.find('.find-filters').exists()).toBe(true)
    expect(findInvalidType.wrapper.get('.find-filters').text()).toContain('symlink')
    expect(findInvalidType.wrapper.find('.paths').exists()).toBe(false)
    expect(findInvalidType.wrapper.get('pre.text.danger').text()).toBe(
      'invalid `type` "symlink" (expected file, dir or any)',
    )
    findInvalidType.wrapper.unmount()

    const unknownTypeDone = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'done',
        input: { path: 'src', type: 'Socket' },
        output: 'src/a.sock',
        meta: { count: 1 },
      }),
    )
    expect(unknownTypeDone.wrapper.get('.find-filters').text()).toContain('socket')
    unknownTypeDone.wrapper.unmount()
  })

  it('renders bash timeout and cwd chips before completion and explicit timeout after completion', () => {
    for (const state of ['streaming', 'awaiting_permission', 'delayed', 'running'] as const) {
      const active = mountToolBody(
        makeToolBlock({
          name: 'bash',
          state,
          input: { command: 'pnpm test', cwd: 'web' },
          output: null,
          meta: null,
        }),
      )
      expect(active.wrapper.get('.bash-timeout').text()).toBe('timeout 120s')
      expect(active.wrapper.get('.bash-cwd').text()).toContain('web')
      active.wrapper.unmount()
    }

    // Completed without explicit timeout hides the default 120s chip, but keeps cwd.
    const doneDefault = mountToolBody(
      makeToolBlock({
        name: 'bash',
        state: 'done',
        input: { command: 'echo ok', cwd: 'crates/server' },
        output: 'ok',
        meta: { exit_code: 0 },
      }),
    )
    expect(doneDefault.wrapper.find('.bash-timeout').exists()).toBe(false)
    expect(doneDefault.wrapper.get('.bash-cwd').text()).toContain('crates/server')
    doneDefault.wrapper.unmount()

    // Explicit timeout=0 and timeout>0 stay visible in both active and final states.
    const noTimeout = mountToolBody(
      makeToolBlock({
        name: 'bash',
        state: 'done',
        input: { command: 'tail -f log', timeout: 0 },
        output: '',
        meta: { exit_code: 0 },
      }),
      'zh-CN',
    )
    expect(noTimeout.wrapper.get('.bash-timeout').text()).toBe('无超时')
    noTimeout.wrapper.unmount()

    const explicitTimeout = mountToolBody(
      makeToolBlock({
        name: 'bash',
        state: 'done',
        input: { command: 'sleep 1', timeout: 30 },
        output: '',
        meta: { exit_code: 0 },
      }),
      'zh-CN',
    )
    expect(explicitTimeout.wrapper.get('.bash-timeout').text()).toBe('超时 30s')
    explicitTimeout.wrapper.unmount()

    const clampedTimeout = mountToolBody(
      makeToolBlock({
        name: 'bash',
        state: 'done',
        input: { command: 'sleep 1', timeout: '7200' },
        output: '',
        meta: { exit_code: 0 },
      }),
    )
    expect(clampedTimeout.wrapper.get('.bash-timeout').text()).toBe('timeout 3600s')
    clampedTimeout.wrapper.unmount()
  })
})

describe('ToolBody syntax highlighting', () => {
  it('highlights bash commands without adding whitespace inside pre', async () => {
    const command = 'echo "hi"'
    const { wrapper } = mountToolBody(
      makeToolBlock({
        name: 'bash',
        input: { command },
        output: 'hi',
        meta: { exit_code: 0 },
      }),
    )
    await flushPromises()
    await vi.waitFor(() => expect(wrapper.find('pre.command span.token[style]').exists()).toBe(true))
    expect(wrapper.get('pre.command').element.textContent).toBe('$ ' + command)
    expect(wrapper.get('pre.text').element.textContent).toBe('hi')
    wrapper.unmount()
  })

  it('highlights edit and write diff rows without raw JSON input or success output, and keeps error output', async () => {
    const input = { path: 'src/a.rs', tag: 'a1b2' }
    const { wrapper } = mountToolBody(
      makeToolBlock({
        name: 'edit',
        input,
        output: 'Edited src/a.rs',
        meta: {
          path: 'src/a.rs',
          diff: '@@ -1,2 +1,2 @@\n-let a = 1;\n+let a = "hi";\n',
          added: 1,
          removed: 1,
          warnings: ['Recovered: file changed since read'],
        },
      }),
    )
    await flushPromises()
    await vi.waitFor(() => expect(wrapper.find('.row.added .token').exists()).toBe(true))
    expect(wrapper.find('.row.added span.token[style]').exists()).toBe(true)
    expect(wrapper.get('.path .file').attributes('title')).toBe('src/a.rs')
    expect(wrapper.find('pre.text').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('Edited src/a.rs')
    expect(wrapper.text()).not.toContain('"tag"')
    expect(wrapper.text()).toContain('Recovered: file changed since read')
    wrapper.unmount()

    const writeDone = mountToolBody(
      makeToolBlock({
        name: 'write',
        input: { path: 'src/b.rs', content: 'pub fn hi() {}\n' },
        output: 'Wrote src/b.rs',
        meta: {
          path: 'src/b.rs',
          diff: '@@ -0,0 +1,1 @@\n+pub fn hi() {}\n',
          added: 1,
          removed: 0,
        },
      }),
    )
    await flushPromises()
    expect(writeDone.wrapper.find('.rows').exists()).toBe(true)
    expect(writeDone.wrapper.find('.row.added').exists()).toBe(true)
    expect(writeDone.wrapper.find('pre.text').exists()).toBe(false)
    expect(writeDone.wrapper.text()).not.toContain('Wrote src/b.rs')
    writeDone.wrapper.unmount()

    const editErrWithDiff = mountToolBody(
      makeToolBlock({
        name: 'edit',
        state: 'error',
        input,
        output: 'Check failed after edit',
        meta: {
          path: 'src/a.rs',
          diff: '@@ -1,2 +1,2 @@\n-let a = 1;\n+let a = "hi";\n',
          added: 1,
          removed: 1,
        },
      }),
    )
    await flushPromises()
    expect(editErrWithDiff.wrapper.find('.rows').exists()).toBe(true)
    expect(editErrWithDiff.wrapper.find('.row.added').exists()).toBe(true)
    expect(editErrWithDiff.wrapper.findAll('pre.text')).toHaveLength(1)
    expect(editErrWithDiff.wrapper.get('pre.text.danger').text()).toBe('Check failed after edit')
    expect(editErrWithDiff.wrapper.text()).not.toContain('"tag"')
    editErrWithDiff.wrapper.unmount()

    const editErrNoDiff = mountToolBody(
      makeToolBlock({
        name: 'edit',
        state: 'error',
        input,
        output: 'tag mismatch',
        meta: null,
      }),
    )
    await flushPromises()
    expect(editErrNoDiff.wrapper.find('.rows').exists()).toBe(false)
    expect(editErrNoDiff.wrapper.find('.row.added').exists()).toBe(false)
    expect(editErrNoDiff.wrapper.findAll('pre.text')).toHaveLength(2)
    expect(editErrNoDiff.wrapper.get('pre.text.danger').text()).toBe('tag mismatch')
    expect(editErrNoDiff.wrapper.text()).toContain('"tag"')
    editErrNoDiff.wrapper.unmount()
  })

  it('forwards active to DiffView so inactive edit bodies stay unhighlighted until active', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const block = makeToolBlock({
      name: 'edit',
      input: { path: 'src/a.rs' },
      output: 'Edited src/a.rs',
      meta: {
        path: 'src/a.rs',
        diff: '@@ -1,2 +1,2 @@\n-let a = 1;\n+let a = "hi";\n',
        added: 1,
        removed: 1,
      },
    })
    const wrapper = mount(ToolBody, {
      props: { block, active: false },
      global: {
        plugins: [pinia, createAppI18n(['en'])],
        provide: { [chatSessionKey as symbol]: { id: 'ses_1' } as ChatSession },
      },
    })
    await flushPromises()
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(wrapper.find('.row.added').exists()).toBe(true)
    expect(wrapper.find('.row.added .token').exists()).toBe(false)

    await wrapper.setProps({ active: true })
    await flushPromises()
    await vi.waitFor(() => expect(wrapper.find('.row.added .token').exists()).toBe(true))
    wrapper.unmount()
  })

  it('highlights read lines and grep matches while keeping grep context unhighlighted', async () => {
    const readMount = mountToolBody(
      makeToolBlock({
        name: 'read',
        input: { path: 'src/a.rs' },
        output: '[src/a.rs#1a2b]\n1:let s = "hi";\n',
        meta: null,
      }),
    )
    await flushPromises()
    await vi.waitFor(() => expect(readMount.wrapper.find('.rows .token').exists()).toBe(true))
    expect(readMount.wrapper.find('.rows span.token[style]').exists()).toBe(true)
    readMount.wrapper.unmount()

    const grepMount = mountToolBody(
      makeToolBlock({
        name: 'grep',
        input: { pattern: 'hi' },
        output: '[src/a.rs#1a2b]\n*1:let s = "hi";\n 2:let other = "no";\n',
        meta: { matches: 1, files: 1 },
      }),
    )
    await flushPromises()
    await vi.waitFor(() => expect(grepMount.wrapper.find('.rows .row.match .token').exists()).toBe(true))
    expect(grepMount.wrapper.find('.rows .row.context .token').exists()).toBe(false)
    expect(grepMount.wrapper.get('.rows .row.context .text').text()).toBe('let other = "no";')
    grepMount.wrapper.unmount()
  })

  it('highlights structured JSON input and keeps streaming rawInput plain', async () => {
    const input = { path: 'a.ts', count: 42 }
    const jsonMount = mountToolBody(
      makeToolBlock({
        name: 'custom_tool',
        input,
        output: 'ok',
        meta: null,
      }),
    )
    await flushPromises()
    await vi.waitFor(() => expect(jsonMount.wrapper.find('pre.text span.token[style]').exists()).toBe(true))
    expect(jsonMount.wrapper.get('pre.text').element.textContent).toBe(JSON.stringify(input, null, 2))
    jsonMount.wrapper.unmount()

    const rawInput = '{"path": "a.ts"'
    const rawMount = mountToolBody(
      makeToolBlock({
        name: 'custom_tool',
        state: 'streaming',
        input: {},
        rawInput,
        output: null,
        meta: null,
      }),
    )
    await flushPromises()
    expect(rawMount.wrapper.find('pre.text .token').exists()).toBe(false)
    expect(rawMount.wrapper.get('pre.text').element.textContent).toBe(rawInput)
    rawMount.wrapper.unmount()
  })
})

describe('ToolBody horizontal scroll previews', () => {
  it('wraps FoundList paths inside a .scroll container', () => {
    const { wrapper } = mountToolBody(
      makeToolBlock({
        name: 'find',
        state: 'done',
        input: { pattern: '*.ts', path: 'web/src' },
        output: 'web/src/components/very/deep/nested/directory/FoundList.vue',
        meta: { count: 1 },
      }),
    )

    const scroll = wrapper.get('.scroll')
    const paths = wrapper.get('.scroll > .paths')
    expect(paths.element.parentElement).toBe(scroll.element)
    expect(paths.findAll('.path')).toHaveLength(1)
    expect(paths.text()).toContain('FoundList.vue')
    wrapper.unmount()
  })

  it('keeps horizontal scroll styles on DiffView, SourceLines, FoundList, and their wrappers', () => {
    const diffSource = readFileSync(resolve(process.cwd(), 'src/components/DiffView.vue'), 'utf8')
    const linesSource = readFileSync(resolve(process.cwd(), 'src/components/SourceLines.vue'), 'utf8')
    const foundSource = readFileSync(resolve(process.cwd(), 'src/components/FoundList.vue'), 'utf8')
    const copyAreaSource = readFileSync(resolve(process.cwd(), 'src/components/CopyArea.vue'), 'utf8')
    const sectionSource = readFileSync(resolve(process.cwd(), 'src/components/ToolSection.vue'), 'utf8')
    const bodySource = readFileSync(resolve(process.cwd(), 'src/components/ToolBody.vue'), 'utf8')

    for (const source of [diffSource, linesSource, foundSource]) {
      expect(source).toMatch(/\.scroll\s*\{[^}]*min-width:\s*0;[^}]*max-width:\s*100%;/s)
      expect(source).toMatch(/\.scroll\s*\{[^}]*overflow-x:\s*auto;[^}]*overflow-y:\s*hidden;/s)
    }
    expect(diffSource).toMatch(/\.diff-view\s*\{[^}]*min-width:\s*0;[^}]*max-width:\s*100%;/s)
    expect(linesSource).toMatch(/\.file\s*\{[^}]*min-width:\s*0;/s)
    expect(foundSource).toMatch(/\.paths\s*\{[^}]*min-width:\s*max-content;/s)
    expect(copyAreaSource).toMatch(/\.area\s*\{[^}]*min-width:\s*0;[^}]*max-width:\s*100%;/s)
    expect(sectionSource).toMatch(/\.section\s*\{[^}]*min-width:\s*0;/s)
    expect(bodySource).toMatch(/\.body\s*\{[^}]*min-width:\s*0;/s)
    expect(bodySource).toMatch(/\.file\s*\{[^}]*min-width:\s*0;[^}]*text-overflow:\s*ellipsis;/s)
  })
})

describe('ToolBody session goal section', () => {
  it('renders goal_text and goal_files between target link and prompt quote on create_session', () => {
    const { wrapper } = mountToolBody(
      makeToolBlock({
        name: 'create_session',
        input: {
          name: 'helper',
          goal_text: 'Keep API strictly typed',
          goal_files: ['/repo/docs/spec.md', '/repo/src/index.ts'],
          prompt: 'Start working',
        },
        output: 'Created session "helper" (id ses_child).',
        meta: { session_id: 'ses_child' },
      }),
    )

    const peerEl = wrapper.get('.peer').element
    const goalEl = wrapper.get('.peer-goal').element
    const quoteEl = wrapper.get('blockquote.quote').element
    expect(peerEl.compareDocumentPosition(goalEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(goalEl.compareDocumentPosition(quoteEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(wrapper.get('.peer-goal-header').text()).toBe('Goal')
    expect(wrapper.get('.peer-goal-text').text()).toBe('Keep API strictly typed')
    const files = wrapper.findAll('.peer-goal-file')
    expect(files).toHaveLength(2)
    expect(files[0]?.attributes('title')).toBe('/repo/docs/spec.md')
    expect(files[0]?.text()).toBe('/repo/docs/spec.md')
    expect(files[1]?.attributes('title')).toBe('/repo/src/index.ts')
    wrapper.unmount()
  })

  it('renders localized label on resume_session and omits missing goal sections', () => {
    const filesOnly = mountToolBody(
      makeToolBlock({
        name: 'resume_session',
        input: {
          session: 'helper',
          goal_files: ['  /repo/plan.md  ', ''],
          prompt: 'Continue',
        },
        output: 'Resumed session "helper" (id ses_child).',
        meta: { session_id: 'ses_child' },
      }),
      'zh-CN',
    )
    expect(filesOnly.wrapper.get('.peer-goal-header').text()).toBe('目标')
    expect(filesOnly.wrapper.find('.peer-goal-text').exists()).toBe(false)
    expect(filesOnly.wrapper.findAll('.peer-goal-file')).toHaveLength(1)
    expect(filesOnly.wrapper.get('.peer-goal-file').attributes('title')).toBe('/repo/plan.md')
    filesOnly.wrapper.unmount()

    const empty = mountToolBody(
      makeToolBlock({
        name: 'create_session',
        input: { name: 'helper', goal_text: '   ', goal_files: [], prompt: 'Go' },
        output: 'Created session "helper" (id ses_child).',
        meta: { session_id: 'ses_child' },
      }),
    )
    expect(empty.wrapper.find('.peer-goal').exists()).toBe(false)
    empty.wrapper.unmount()

    const sendMsg = mountToolBody(
      makeToolBlock({
        name: 'send_message',
        input: { to: 'worker-1', goal_text: 'Should not show', message: 'Hi' },
      }),
    )
    expect(sendMsg.wrapper.find('.peer-goal').exists()).toBe(false)
    sendMsg.wrapper.unmount()
  })

  it('renders goal_text as Markdown via RichContent', () => {
    const { wrapper } = mountToolBody(
      makeToolBlock({
        name: 'create_session',
        input: { name: 'helper', goal_text: 'Keep **API** typed', prompt: 'Go' },
        output: 'Created session "helper" (id ses_child).',
        meta: { session_id: 'ses_child' },
      }),
    )
    expect(wrapper.get('.peer-goal-text .rich-content strong').text()).toBe('API')
    wrapper.unmount()
  })

  it('opens goalFile dialog for meta.goal_files chips and keeps unbound chips inert', async () => {
    const bound = mountToolBody(
      makeToolBlock({
        name: 'create_session',
        messageId: 'msg_parent',
        callId: 'call_42',
        input: { name: 'helper', goal_files: ['docs/spec.md'], prompt: 'Go' },
        output: 'Created session "helper" (id ses_child).',
        meta: { session_id: 'ses_child', goal_files: ['/repo/docs/spec.md'] },
      }),
    )
    const button = bound.wrapper.get('button.peer-goal-file.previewable')
    expect(button.text()).toBe('/repo/docs/spec.md')
    expect(button.attributes('aria-label')).toBe('Preview /repo/docs/spec.md')
    await button.trigger('click')
    expect(bound.dialogs.current).toEqual({
      kind: 'goalFile',
      sessionId: 'ses_1',
      messageId: 'msg_parent',
      callId: 'call_42',
      path: '/repo/docs/spec.md',
    })
    bound.wrapper.unmount()

    const unbound = mountToolBody(
      makeToolBlock({
        name: 'create_session',
        input: { name: 'helper', goal_files: ['docs/spec.md'], prompt: 'Go' },
        output: 'Created session "helper" (id ses_child).',
        meta: { session_id: 'ses_child' },
      }),
    )
    const chip = unbound.wrapper.get('.peer-goal-file')
    expect(chip.element.tagName).toBe('DIV')
    expect(chip.classes('previewable')).toBe(false)
    expect(chip.text()).toBe('docs/spec.md')
    unbound.wrapper.unmount()
  })
})
