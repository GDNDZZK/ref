import { isDeepStrictEqual } from 'node:util'
import { createPinia, disposePinia, getActivePinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createAppI18n } from '../i18n/index.ts'
import { RefError, RefResponseError } from '../net/connection.ts'
import type { TransportHandlers } from '../net/transport.ts'
import { PROTOCOL_VERSION, type ConfigFilesInfo, type ServerConfigInfo } from '../proto/generated'
import { boot } from './boot.ts'
import { useConnectionStore } from './connection.ts'
import { useNoticesStore } from './notices.ts'
import { useWorkspaceStore } from './workspace.ts'

let handlers: TransportHandlers | undefined
const sent: Record<string, unknown>[] = []

vi.mock('../net/transport.ts', () => ({
  defaultServerUrl: () => 'ws://direct/ws',
  directServerUrl: () => 'ws://direct/ws',
  webSocket: () => () => ({ send: () => {}, close: () => {} }),
  webSocketTransport: () => (h: TransportHandlers) => {
    handlers = h
    return {
      send: (raw: string) => {
        sent.push(JSON.parse(raw) as Record<string, unknown>)
      },
      close: () => {},
    }
  },
}))

const EMPTY_CONFIG: ServerConfigInfo = {
  agents: [],
  default_agent: 'build',
  models: [],
  commands: [],
  mcp: [],
  tui: null,
  warnings: [],
}

const SAMPLE_FILES: ConfigFilesInfo = {
  config_dir: '/home/user/.config/ref',
  files: [
    {
      file: 'ref.json',
      active: true,
      exists: true,
      label: 'Work',
      summary: '1 provider',
      modified_at: 1,
      size: 20,
      is_external: false,
    },
  ],
  selected_file: 'ref.json',
  raw_text: '{}\n',
  parsed: {},
  env_status: {},
  has_jsonc_override: false,
  project_overrides: [],
  warnings: [],
}

const SUBSCRIBED: ConfigFilesInfo = {
  ...SAMPLE_FILES,
  files: [
    {
      ...SAMPLE_FILES.files[0]!,
      subscription: {
        url: 'https://example.test/config',
        auto_update: true,
        interval_minutes: 60,
        update_on_startup: true,
      },
    },
  ],
  subscription_edits: { revision: 'r2', status: 'ready', changes: [] },
  warnings: ['sensitive-data'],
}

function respond(id: unknown, result: unknown): void {
  handlers!.message(JSON.stringify({ kind: 'response', id, ok: true, result, error: null }))
}

describe('config reload & config_changed coordination', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    sent.length = 0
    handlers = undefined
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
    vi.stubGlobal('location', new URL('http://localhost:3000/?cwd=/proj'))
    vi.stubGlobal('Notification', undefined)
  })

  it.each(['en', 'zh-CN'] as const)('unmatched values never reach notices %s', async (locale) => {
    createAppI18n([locale])
    const expected =
      locale === 'en' ? 'Ignored an unrecognized server message.' : '已忽略无法识别的服务端消息。'
    const connection = useConnectionStore()
    const notices = useNoticesStore()
    let repeats = 0
    function ignore(raw: string): void {
      handlers!.message(raw)
      expect(connection.state).toBe('open')
      expect(notices.notices.length).toBe(1)
      const notice = notices.notices[0]!
      expect(notice.text === expected).toBe(true)
      expect(notice.level).toBe('error')
      expect(notice.repeats).toBe(repeats++)
    }
    try {
      connection.start('ws://direct/ws', '/proj', { direct: true })
      handlers!.opened()
      respond(sent[0]!['id'], { server_version: 'test', protocol: PROTOCOL_VERSION, cwd: '/proj' })
      await vi.waitFor(() => expect(connection.state).toBe('open'))
      ignore('sensitive-data{')
      ignore('["sensitive-data"]')
      ignore('"sensitive-data"')
      ignore('{"kind":"sensitive-data"}')
      ignore('{"kind":"response","id":999,"error":"sensitive-data"}')
      const first = connection.getConfigFiles()
      const second = connection.getConfigFiles()
      const both = Promise.allSettled([first, second])
      const id = sent[1]!['id']
      ignore(JSON.stringify({ kind: 'response', id: String(id), error: 'sensitive-data' }))
      ignore(JSON.stringify({ kind: { toString: null }, id }))
      ignore('{"kind":"response","id":{"toString":null}}')
      ignore('{"kind":"response","error":"sensitive-data"}')
      respond(sent[2]!['id'], SUBSCRIBED)
      respond(id, SAMPLE_FILES)
      expect((await both).map((result) => result.status)).toEqual(['fulfilled', 'fulfilled'])
      ignore(JSON.stringify({ kind: 'response', id, ok: false, error: 'sensitive-data' }))
      expect(sent.length).toBe(3)
      connection.onFrame(() => {
        throw new Error('listener failed')
      })
      handlers!.message('{"kind":"sessions","sessions":[]}')
      expect(notices.notices[1]?.text === 'listener failed').toBe(true)
    } finally {
      connection.stop()
      notices.clear()
    }
  })

  const row = SAMPLE_FILES.files[0]!
  const backup = { ...row, file: 'other.json', active: false }
  const edits = SUBSCRIBED.subscription_edits!
  const malformedReads: Record<string, object> = {
    raw: { raw_text: [] },
    files: { files: {} },
    row: { files: [null] },
    blank: { selected_file: ' ', files: [{ ...row, file: ' ' }] },
    inactive: { files: [row, backup], selected_file: backup.file },
    multiple: { files: [row, { ...backup, active: true }] },
    external: { files: [{ ...row, is_external: null }] },
    otherRow: { files: [row, { ...backup, size: '1' }] },
    flag: { files: [{ ...row, exists: 1 }] },
    directory: { config_dir: null },
    override: { has_jsonc_override: 1 },
    envOverride: { env_config_override: false },
    projects: { project_overrides: [false] },
    env: { env_status: { 'read-marker': 1 } },
    warnings: { warnings: [null] },
    scalar: { parsed: 1 },
    array: { parsed: [] },
    missingParsed: { parsed: undefined, parse_error: 'syntax' },
    missingError: { parsed: null },
    conflictError: { parse_error: 'syntax' },
    badError: { parsed: null, parse_error: false },
    localEdits: { subscription_edits: edits },
    revision: { ...SUBSCRIBED, subscription_edits: { ...edits, revision: '' } },
    status: { ...SUBSCRIBED, subscription_edits: { ...edits, status: 'future' } },
    pin: { ...SUBSCRIBED, subscription_edits: { ...edits, changes: [{}] } },
    binding: { files: [{ ...row, subscription: {} }] },
  }
  const staleReads: Record<string, object> = {
    missing: { files: [backup] },
    duplicate: { files: [row, row] },
    wrongFile: {},
  }
  const goodReads: Record<string, object> = {
    renamed: { files: [{ ...backup, active: true }], selected_file: backup.file },
    named: { files: [row, backup], selected_file: backup.file },
    create: { files: [{ ...row, exists: false }] },
    repair: { raw_text: '{', parsed: null, parse_error: 'syntax' },
    defaults: { files: [{ ...row, is_external: undefined, extra: true }], parse_error: null },
    legacy: { ...SUBSCRIBED, subscription_edits: undefined },
    hidden: {
      ...SUBSCRIBED,
      subscription_edits: { ...edits, changes: [{ id: 'pin', kind: 'removed', path: [], blocked: false }] },
    },
  }
  for (const status of ['ready', 'conflict', 'trust_required', 'baseline_missing', 'drift', 'damaged']) {
    goodReads[status] = { ...SUBSCRIBED, subscription_edits: { ...edits, status } }
  }
  const snapshots = { ...malformedReads, ...staleReads, ...goodReads }
  it.each(Object.keys(snapshots))(
    'checks Get snapshots before publication #%#',
    async (scenario: string): Promise<void> => {
      const pinia = getActivePinia()!
      const connection = useConnectionStore()
      const notices = useNoticesStore()
      try {
        connection.start('ws://direct/ws', '/proj', { direct: true })
        handlers!.opened()
        respond(sent[0]!['id'], { server_version: 'test', protocol: PROTOCOL_VERSION, cwd: '/proj' })
        await vi.waitFor(() => expect(connection.state).toBe('open'))
        const file = ['named', 'wrongFile'].includes(scenario) ? backup.file : undefined
        const pending = connection.getConfigFiles(file)
        expect(sent[1]?.['op'] === 'get_config_files' && sent[1]?.['file'] === file).toBe(true)
        const body = { ...SAMPLE_FILES, ...snapshots[scenario], future: true }
        respond(sent[1]!['id'], body)
        const [out] = await Promise.allSettled([pending])
        expect(out.status === 'fulfilled').toBe(scenario in goodReads)
        if (out.status === 'fulfilled') {
          const expected = scenario === 'defaults' ? { ...body, files: [{ ...row, extra: true }] } : body
          expect(isDeepStrictEqual(out.value, JSON.parse(JSON.stringify(expected)))).toBe(true)
        } else {
          const error: unknown = out.reason
          expect(
            error instanceof RefError &&
              !(error instanceof RefResponseError) &&
              error.code === (scenario in staleReads ? 'config_stale' : undefined),
          ).toBe(true)
        }
        expect(sent.length === 2 && notices.notices.length === 0).toBe(true)
      } finally {
        connection.stop()
        notices.clear()
        handlers = undefined
        disposePinia(pinia)
        vi.unstubAllGlobals()
      }
    },
  )

  it('previews without saving, notifying or reloading, and releases IDs only on explicit save', async () => {
    const connection = useConnectionStore()
    const notices = useNoticesStore()
    connection.start('ws://direct/ws', '/proj', { direct: true })
    handlers!.opened()
    respond(sent[0]!['id'], { server_version: 'test', protocol: PROTOCOL_VERSION, cwd: '/proj' })
    await vi.waitFor(() => expect(connection.state).toBe('open'))
    sent.length = 0
    const target = { kind: 'items' as const, ids: ['i'], draft_paths: [['x.y', '0']] }
    const preview = connection.previewConfigReset('ref.json', 'r', '{}', [], target)
    expect(sent).toEqual([
      {
        id: expect.any(Number),
        op: 'preview_config_reset',
        file: 'ref.json',
        content: '{}',
        expected_revision: 'r',
        release_ids: [],
        target,
      },
    ])
    const draft = { file: 'ref.json', revision: 'r', release_ids: ['i'], raw_text: '{}', changes: [] }
    respond(sent[0]!['id'], draft)
    expect(await preview).toEqual(draft)
    expect(notices.notices).toEqual([])
    const save = connection.saveConfigFile('ref.json', '{}', '/proj', 'r', ['i'])
    expect(sent[1]).toMatchObject({ op: 'save_config_file', expected_revision: 'r', release_ids: ['i'] })
    respond(sent[1]!['id'], SUBSCRIBED)
    await save
    expect(notices.notices).toEqual([])
    const unlink = connection.setConfigSubscription('ref.json', null, '/proj', 'r2')
    expect(sent[2]).toMatchObject({ op: 'set_config_subscription', expected_revision: 'r2' })
    respond(sent[2]!['id'], SAMPLE_FILES)
    await unlink
    const remove = connection.deleteConfigFile('ref.json', '/proj', 'r3')
    expect(sent[3]).toMatchObject({ op: 'delete_config_file', expected_revision: 'r3' })
    respond(sent[3]!['id'], SAMPLE_FILES)
    await remove
    expect(sent).toHaveLength(4)
    const stale = connection.previewConfigReset('ref.json', 'r', '{}', [], { kind: 'all' })
    respond(sent[4]!['id'], { ...draft, file: 'other.json' })
    await expect(stale).rejects.toMatchObject({ code: 'config_stale' })
  })

  it.each([undefined, 'r'])('never toasts a mismatched save result #%#', async (revision) => {
    const connection = useConnectionStore()
    connection.start('ws://direct/ws', '/proj', { direct: true })
    handlers!.opened()
    respond(sent[0]!['id'], { server_version: 'test', protocol: PROTOCOL_VERSION, cwd: '/proj' })
    await vi.waitFor(() => expect(connection.state).toBe('open'))
    const saving = connection.saveConfigFile('ref.json', '{}', '/proj', revision)
    respond(sent.at(-1)!['id'], { ...SAMPLE_FILES, warnings: ['sensitive-data'] })
    await expect(saving).rejects.toMatchObject({ code: 'config_commit_unknown' })
    expect(useNoticesStore().notices).toEqual([])
  })

  it.each([
    { protocol: PROTOCOL_VERSION, readonly: true },
    { protocol: PROTOCOL_VERSION - 1, readonly: false },
  ])('rejects unsupported editor access before sending content %#', async (hello) => {
    const connection = useConnectionStore()
    connection.start('ws://direct/ws', '/proj', { direct: true })
    handlers!.opened()
    respond(sent[0]!['id'], { server_version: 'test', cwd: '/proj', ...hello })
    await vi.waitFor(() => expect(connection.state).toBe('open'))
    const request = connection.previewConfigReset('ref.json', 'r', '{}', [], { kind: 'all' })
    await expect(request).rejects.toMatchObject({ code: 'config_unavailable' })
    await expect(connection.getConfigFiles()).rejects.toMatchObject({ code: 'config_unavailable' })
    expect(sent).toHaveLength(1)
  })

  it('deduplicates warnings during local reloadConfig, keeps saveConfigFile non-reloading, and reacts to external config_changed broadcasts', async () => {
    await boot()
    const connection = useConnectionStore()
    const notices = useNoticesStore()
    const workspace = useWorkspaceStore()

    // Complete handshake + initial startup requests
    handlers!.opened()
    respond(sent[0]!['id'], { server_version: '0.2.3', protocol: PROTOCOL_VERSION, cwd: '/proj' })
    await vi.waitFor(() => expect(connection.state).toBe('open'))

    for (const req of sent.slice(1)) {
      if (req['op'] === 'get_config') respond(req['id'], { config: EMPTY_CONFIG })
      if (req['op'] === 'list_sessions') respond(req['id'], { sessions: [] })
      if (req['op'] === 'list_history') respond(req['id'], { sessions: [] })
    }
    await vi.waitFor(() => expect(workspace.cwd).toBe('/proj'))
    sent.length = 0
    notices.notices.splice(0)

    // 1. reloadConfig: server broadcasts config_changed BEFORE responding to reload_config -> warning toasted ONCE!
    const reloading = connection.reloadConfig('/proj')
    const reloadReq = sent.find((r) => r['op'] === 'reload_config')!
    expect(reloadReq).toMatchObject({ op: 'reload_config', cwd: '/proj' })
    handlers!.message(JSON.stringify({ kind: 'config_changed', warnings: ['bad model'] }))
    respond(reloadReq['id'], {
      config: { ...EMPTY_CONFIG, warnings: ['bad model'] },
      warnings: ['bad model'],
    })
    await reloading
    expect(sent.filter((r) => r['op'] === 'get_config')).toHaveLength(0)
    expect(notices.notices.map((n) => [n.level, n.text, n.repeats])).toEqual([['warn', 'bad model', 0]])

    // 2. saveConfigFile('ref.json'): does NOT trigger get_config and does NOT swallow concurrent external config_changed!
    sent.length = 0
    notices.notices.splice(0)
    const saving = connection.saveConfigFile('ref.json', '{}\n', '/proj')
    const saveReq = sent.find((r) => r['op'] === 'save_config_file')!
    expect(saveReq).not.toHaveProperty('expected_revision')
    expect(saveReq).toHaveProperty('release_ids', [])
    handlers!.message(JSON.stringify({ kind: 'config_changed', warnings: ['concurrent external'] }))
    await vi.waitFor(() => expect(sent.some((r) => r['op'] === 'get_config')).toBe(true))
    expect(sent.some((r) => r['op'] === 'mcp_status')).toBe(true)
    const concurrentGetCfg = sent.find((r) => r['op'] === 'get_config')!
    respond(concurrentGetCfg['id'], { config: EMPTY_CONFIG })
    respond(saveReq['id'], { ...SAMPLE_FILES, warnings: ['save warning'] })
    await saving
    expect(notices.notices.map((n) => [n.level, n.text, n.repeats])).toEqual([
      ['warn', 'concurrent external', 0],
      ['warn', 'save warning', 0],
    ])

    await new Promise((resolve) => setTimeout(resolve, 0))
    // 3. saveConfigFile('ref.json') on its own pushes info.warnings without sending get_config or mcp_status.
    sent.length = 0
    notices.notices.splice(0)
    const quietSave = connection.saveConfigFile('ref.json', '{}\n', '/proj', 'r', [])
    const quietSaveReq = sent.find((r) => r['op'] === 'save_config_file')!
    expect(quietSaveReq).toMatchObject({ expected_revision: 'r', release_ids: [] })
    respond(quietSaveReq['id'], SUBSCRIBED)
    expect(await quietSave).toEqual(SUBSCRIBED)
    expect(notices.notices).toEqual([])
    const local = connection.saveConfigFile('ref.json', '{}\n', '/proj')
    respond(sent.at(-1)!['id'], { ...SAMPLE_FILES, warnings: ['file warning'] })
    expect(await local).toEqual({ ...SAMPLE_FILES, warnings: ['file warning'] })
    expect(sent.filter((r) => r['op'] === 'get_config')).toHaveLength(0)
    expect(sent.filter((r) => r['op'] === 'mcp_status')).toHaveLength(0)
    expect(notices.notices.map((n) => [n.level, n.text, n.repeats])).toEqual([['warn', 'file warning', 0]])

    // 4. External config_changed broadcast triggers get_config + mcp_status and toasts warning!
    sent.length = 0
    notices.notices.splice(0)
    handlers!.message(JSON.stringify({ kind: 'config_changed', warnings: ['external warning'] }))
    await vi.waitFor(() => expect(sent.some((r) => r['op'] === 'get_config')).toBe(true))
    expect(sent.some((r) => r['op'] === 'mcp_status')).toBe(true)
    expect(notices.notices.map((n) => [n.level, n.text])).toEqual([['warn', 'external warning']])
  })

  it('ignores stale out-of-order loadConfig and reloadConfig responses', async () => {
    await boot()
    const connection = useConnectionStore()
    const notices = useNoticesStore()
    const workspace = useWorkspaceStore()

    handlers!.opened()
    respond(sent[0]!['id'], { server_version: '0.2.3', protocol: PROTOCOL_VERSION, cwd: '/proj' })
    await vi.waitFor(() => expect(connection.state).toBe('open'))

    for (const req of sent.slice(1)) {
      if (req['op'] === 'get_config') respond(req['id'], { config: EMPTY_CONFIG })
      if (req['op'] === 'list_sessions') respond(req['id'], { sessions: [] })
      if (req['op'] === 'list_history') respond(req['id'], { sessions: [] })
    }
    await vi.waitFor(() => expect(workspace.cwd).toBe('/proj'))
    sent.length = 0
    notices.notices.splice(0)

    const slowOld = connection.loadConfig('/dir-a')
    const oldReq = sent.find((r) => r['op'] === 'get_config' && r['cwd'] === '/dir-a')!
    const fastNew = connection.loadConfig('/dir-b', { silentWarnings: true })
    const newReq = sent.find((r) => r['op'] === 'get_config' && r['cwd'] === '/dir-b')!

    const newConfig: ServerConfigInfo = { ...EMPTY_CONFIG, default_agent: 'plan', warnings: ['new warn'] }
    const oldConfig: ServerConfigInfo = { ...EMPTY_CONFIG, default_agent: 'build', warnings: ['stale warn'] }

    respond(newReq['id'], { config: newConfig })
    expect(await fastNew).toEqual(newConfig)
    expect(connection.config).toEqual(newConfig)

    respond(oldReq['id'], { config: oldConfig })
    expect(await slowOld).toEqual(oldConfig)
    expect(connection.config).toEqual(newConfig)
    expect(notices.notices).toEqual([])

    sent.length = 0
    const slowReload = connection.reloadConfig('/dir-a')
    const reloadReq = sent.find((r) => r['op'] === 'reload_config' && r['cwd'] === '/dir-a')!
    const fastLoad = connection.loadConfig('/dir-c', { silentWarnings: true })
    const loadReq = sent.find((r) => r['op'] === 'get_config' && r['cwd'] === '/dir-c')!

    const dirCConfig: ServerConfigInfo = { ...EMPTY_CONFIG, default_agent: 'review' }
    respond(loadReq['id'], { config: dirCConfig })
    expect(await fastLoad).toEqual(dirCConfig)
    expect(connection.config).toEqual(dirCConfig)

    const staleReloadResult = { config: oldConfig, warnings: ['stale reload warn'] }
    respond(reloadReq['id'], staleReloadResult)
    expect(await slowReload).toEqual(staleReloadResult)
    expect(connection.config).toEqual(dirCConfig)
    expect(notices.notices).toEqual([])
  })
})
