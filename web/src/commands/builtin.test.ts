import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createAppI18n } from '../i18n/index.ts'
import { useCommandsStore } from '../stores/commands.ts'
import { info } from '../model/testMessages.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useDialogsStore } from '../stores/dialogs.ts'
import { useMcpStore } from '../stores/mcp.ts'
import { useLayoutStore } from '../stores/layout.ts'
import { useNoticesStore } from '../stores/notices.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import { useUpdateStore } from '../stores/update.ts'
import { registerBuiltinCommands } from './builtin.ts'
import { formatShortcut } from './shortcuts.ts'
import { IS_MAC } from './platform.ts'

beforeEach(() => {
  createAppI18n(['en'])
  setActivePinia(createPinia())
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
})

describe('built-in commands', () => {
  it('has the TUI commands under their slash names', () => {
    registerBuiltinCommands()
    const slashes = useCommandsStore()
      .slashEntries()
      .map((entry) => entry.name)
    for (const name of ['new', 'sessions', 'models', 'agents', 'variant', 'compact', 'undo', 'rename', 'cd'])
      expect(slashes).toContain(name)
    for (const name of ['close', 'close-session', 'export', 'copy', 'thinking', 'details', 'peers'])
      expect(slashes).toContain(name)
    for (const name of ['peername', 'peers-inbox', 'peers-outbox', 'watch', 'sidebar', 'mcp', 'help'])
      expect(slashes).toContain(name)
    expect(useCommandsStore().find('peername')?.aliases).toEqual(['peers-name'])
    expect(slashes).toContain('detach')
    expect(slashes).not.toContain('exit')
  })

  it('gives no two commands the same shortcut', () => {
    registerBuiltinCommands()
    const keys = useCommandsStore().commands.flatMap((command) =>
      command.shortcut ? [formatShortcut(command.shortcut)] : [],
    )
    expect(new Set(keys).size).toBe(keys.length)
  })

  it('needs a session for the commands that act on one', () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const undo = commands.find('undo')
    expect(undo?.enabled?.('')).toBe(false)
    expect(undo?.enabled?.('ses_1')).toBe(true)
    expect(commands.find('new')?.enabled).toBeUndefined()
  })

  it('has no shortcut for starting a session in another folder', () => {
    registerBuiltinCommands()
    expect(useCommandsStore().find('new-in')?.shortcut).toBeUndefined()
  })

  it('registers detach with background/leave aliases and enables it only when currentId or zoomedId is set', async () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const workspace = useWorkspaceStore()
    const detachSpy = vi.spyOn(workspace, 'detachCurrent').mockResolvedValue(undefined)
    const detach = commands.find('detach')!
    expect(detach.aliases).toEqual(['background', 'leave'])
    expect(detach.enabled?.('')).toBe(false)
    workspace.currentId = 'ses_1'
    expect(detach.enabled?.('')).toBe(true)
    await commands.runSlash('/background')
    expect(detachSpy).toHaveBeenCalledTimes(1)
    workspace.currentId = undefined
    workspace.zoomedId = 'ses_2'
    expect(detach.enabled?.('')).toBe(true)
  })

  it('registers config and reload commands with aliases and refreshes config + MCP', async () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const connection = useConnectionStore()
    const workspace = useWorkspaceStore()
    const dialogs = useDialogsStore()
    const notices = useNoticesStore()
    const mcp = useMcpStore()
    workspace.cwd = '/proj'

    await commands.runSlash('/configuration')
    expect(dialogs.current).toEqual({ kind: 'config' })

    const update = useUpdateStore()
    update.releases = [
      {
        tag: 'v0.2.7',
        name: 'v0.2.7',
        body: '',
        published_at: '2026-03-01T00:00:00Z',
        html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
        prerelease: false,
        is_current: true,
        has_matching_asset: true,
      },
    ]
    update.releasesLoaded = true
    update.releasesIncludePrerelease = false

    const reloadSpy = vi.spyOn(connection, 'reloadConfig').mockResolvedValue({
      config: {
        agents: [],
        default_agent: 'build',
        models: [],
        commands: [],
        mcp: [],
        tui: null,
        warnings: [],
      },
      warnings: [],
    })
    const mcpSpy = vi.spyOn(mcp, 'refresh').mockResolvedValue(undefined)
    await commands.runSlash('/RELOAD-CONFIG')
    expect(reloadSpy).toHaveBeenCalledWith('/proj')
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.releasesIncludePrerelease).toBeNull()
    expect(mcpSpy).toHaveBeenCalledTimes(1)
    expect(notices.notices.map((n) => [n.level, n.text])).toEqual([['info', 'Configuration reloaded']])
  })

  it('executes direct arguments and singular/case-insensitive aliases for model, agent, variant, sessions, and close-session', async () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const connection = useConnectionStore()
    const workspace = useWorkspaceStore()
    const dialogs = useDialogsStore()

    connection.config = {
      default_agent: 'build',
      agents: [
        { name: 'build', description: 'Builder', model: null, creatable: true, can_spawn: true, color: null },
        {
          name: 'compaction',
          description: 'Hidden',
          model: null,
          creatable: false,
          can_spawn: false,
          color: null,
        },
      ],
      models: [
        {
          provider: 'anthropic',
          provider_name: 'Anthropic',
          id: 'claude-sonnet-4-5',
          name: 'Claude Sonnet 4.5',
          context: 200000,
          output: 64000,
          images: true,
          reasoning: true,
          variants: ['low', 'high'],
        },
      ],
      commands: [],
      mcp: [],
      tui: null,
      warnings: [],
    }
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 'ses_1', name: 'Alpha', model: { provider: 'openai', model: 'gpt-5', variant: 'high' } }),
      ],
    })
    workspace.history = [info({ id: 'ses_hist', name: 'Archived', live: false })]
    workspace.historyLoaded = true
    workspace.currentId = 'ses_1'

    const setModelSpy = vi.spyOn(workspace, 'setModel').mockResolvedValue(undefined)
    const setAgentSpy = vi.spyOn(workspace, 'setAgent').mockResolvedValue(undefined)
    const setVariantSpy = vi.spyOn(workspace, 'setVariant').mockResolvedValue(undefined)
    const clearVariantSpy = vi.spyOn(workspace, 'clearVariant').mockResolvedValue(undefined)
    const openSessionSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
    const closeSessionSpy = vi.spyOn(workspace, 'closeSession').mockResolvedValue(undefined)

    await commands.runSlash('/MODEL claude sonnet 4.5', 'ses_1')
    expect(setModelSpy).toHaveBeenCalledWith('ses_1', {
      provider: 'anthropic',
      model: 'claude-sonnet-4-5',
      variant: 'high',
    })
    await expect(commands.runSlash('/model unknown-model', 'ses_1')).rejects.toThrow('No model matching')

    await commands.runSlash('/AGENT BUILD', 'ses_1')
    expect(setAgentSpy).toHaveBeenCalledWith('ses_1', 'build')
    await expect(commands.runSlash('/agent compaction', 'ses_1')).rejects.toThrow('No agent named')

    await commands.runSlash('/variant DEFAULT', 'ses_1')
    expect(clearVariantSpy).toHaveBeenCalledWith('ses_1')
    await commands.runSlash('/variant', 'ses_1')
    expect(setVariantSpy).toHaveBeenCalledWith('ses_1', '')
    await commands.runSlash('/variant low', 'ses_1')
    expect(setVariantSpy).toHaveBeenCalledWith('ses_1', 'low')

    await commands.runSlash('/sessions archived')
    expect(openSessionSpy).toHaveBeenCalledWith('ses_hist')

    await commands.runSlash('/close-session')
    expect(dialogs.current).toEqual({ kind: 'sessions', mode: 'close' })
    await commands.runSlash('/close-session ALPHA')
    expect(closeSessionSpy).toHaveBeenCalledWith('ses_1')
  })

  it('registers /backend (/server), /stash [name], and /stashed (/groups)', async () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const workspace = useWorkspaceStore()
    const dialogs = useDialogsStore()
    const stashSpy = vi.spyOn(workspace, 'stashAll').mockResolvedValue(null)

    await commands.runSlash('/server')
    expect(dialogs.current).toEqual({ kind: 'backend' })

    await commands.runSlash('/groups')
    expect(dialogs.current).toEqual({ kind: 'stash' })

    await commands.runSlash('/stash sprint-1')
    expect(stashSpy).toHaveBeenCalledWith('sprint-1')
  })

  it('keeps watch and zoom commands enabled on narrow viewports', () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const layout = useLayoutStore()
    const workspace = useWorkspaceStore()

    layout.narrow = true
    const watch = commands.find('watch')!
    expect(watch.enabled ? watch.enabled('') : true).toBe(true)

    workspace.mode = 'split'
    workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 'ses_1', live: true, attached: 0 })],
    })
    workspace.focusTile('ses_1')
    const zoom = commands.find('zoom')!
    expect(zoom.enabled?.('ses_1')).toBe(true)
  })

  it('runs /rename via renameSession and /peername (or /peers-name) directly when given args', async () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const workspace = useWorkspaceStore()
    const dialogs = useDialogsStore()
    workspace.currentId = 'ses_1'

    const renameSpy = vi.spyOn(workspace, 'renameSession').mockResolvedValue(undefined)
    const peerNameSpy = vi.spyOn(workspace, 'setPeerName').mockResolvedValue('Renamed to "worker".')

    await commands.runSlash('/rename', 'ses_1')
    expect(dialogs.current).toEqual({ kind: 'rename', sessionId: 'ses_1' })
    dialogs.close()

    await commands.runSlash('/rename Fix parser', 'ses_1')
    expect(renameSpy).toHaveBeenCalledWith('ses_1', 'Fix parser')

    await commands.runSlash('/peername', 'ses_1')
    expect(dialogs.current).toEqual({ kind: 'peers', sessionId: 'ses_1', tab: 'name' })
    dialogs.close()

    await commands.runSlash('/peers-name', 'ses_1')
    expect(dialogs.current).toEqual({ kind: 'peers', sessionId: 'ses_1', tab: 'name' })
    dialogs.close()

    await commands.runSlash('/peername worker', 'ses_1')
    expect(peerNameSpy).toHaveBeenCalledWith('ses_1', 'worker')
    expect(dialogs.current).toBeUndefined()

    await commands.runSlash('/peers-name reviewer', 'ses_1')
    expect(peerNameSpy).toHaveBeenCalledWith('ses_1', 'reviewer')
    expect(dialogs.current).toBeUndefined()
  })

  it('keeps only copy, thinking, details, and zoom enabled in readonly mode', async () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const connection = useConnectionStore()
    const workspace = useWorkspaceStore()
    connection.hello = { server_version: '0.2.8', cwd: '', readonly: true }
    workspace.mode = 'split'
    workspace.onFrame({ kind: 'sessions', sessions: [info({ id: 'ses_1', live: true, attached: 1 })] })
    workspace.focusTile('ses_1')

    expect(commands.available('ses_1').map((c) => c.id)).toEqual(['copy', 'thinking', 'details', 'zoom'])
    expect(commands.find('goal')?.enabled?.('')).toBe(false)
    expect(commands.find('goal')?.enabled?.('ses_1')).toBe(true)
    expect(commands.find('goal')?.aliases).toEqual(['goals'])
    const paletteKey = new KeyboardEvent('keydown', { code: 'KeyP', ctrlKey: !IS_MAC, metaKey: IS_MAC })
    expect(commands.matchKey(paletteKey)).toBeUndefined()
    expect(commands.matchKey(new KeyboardEvent('keydown', { code: 'KeyZ', altKey: true }))?.id).toBe('zoom')
    await expect(commands.run('new')).rejects.toThrow('not available')
    await expect(commands.run('palette')).rejects.toThrow('not available')
  })

  it('runs /goal (/goals) subcommands and updates notices cleanly', async () => {
    registerBuiltinCommands()
    const commands = useCommandsStore()
    const workspace = useWorkspaceStore()
    const notices = useNoticesStore()

    const baseSession = info({ id: 'ses_1', name: 'Alpha', goal: null })
    workspace.onFrame({ kind: 'sessions', sessions: [baseSession] })
    workspace.currentId = 'ses_1'

    const setGoalSpy = vi.spyOn(workspace, 'setGoal').mockImplementation(async (id, goal) => {
      const updated = info({ id, name: 'Alpha', goal: goal ?? null })
      workspace.onFrame({ kind: 'event', session_id: id, event: { type: 'info', info: updated } })
      return updated
    })

    await commands.runSlash('/goal', 'ses_1')
    expect(notices.notices.at(-1)?.text).toBe('No goal is set for this session.')
    await commands.runSlash('/goal show', 'ses_1')
    expect(notices.notices.at(-1)?.text).toBe('No goal is set for this session.')
    await commands.runSlash('/goals text Keep tests green', 'ses_1')
    expect(setGoalSpy).toHaveBeenLastCalledWith('ses_1', { text: 'Keep tests green' })
    expect(notices.notices.at(-1)?.text).toBe('Goal:\nText: Keep tests green\nFiles: (none)')

    await commands.runSlash('/goal add README.md "docs/my spec.md" README.md', 'ses_1')
    expect(setGoalSpy).toHaveBeenLastCalledWith('ses_1', {
      text: 'Keep tests green',
      files: ['README.md', 'docs/my spec.md'],
    })
    expect(notices.notices.at(-1)?.text).toBe(
      'Goal:\nText: Keep tests green\nFiles:\n- README.md\n- docs/my spec.md',
    )

    await commands.runSlash('/goal files src/main.ts', 'ses_1')
    expect(setGoalSpy).toHaveBeenLastCalledWith('ses_1', {
      text: 'Keep tests green',
      files: ['src/main.ts'],
    })

    await commands.runSlash('/goal rm main.ts', 'ses_1')
    expect(setGoalSpy).toHaveBeenLastCalledWith('ses_1', { text: 'Keep tests green' })

    await commands.runSlash('/goal add a.md', 'ses_1')
    await commands.runSlash('/goal clear text', 'ses_1')
    expect(setGoalSpy).toHaveBeenLastCalledWith('ses_1', { files: ['a.md'] })
    expect(notices.notices.at(-1)?.text).toBe('Goal text cleared.')

    await commands.runSlash('/goal clear files', 'ses_1')
    expect(setGoalSpy).toHaveBeenLastCalledWith('ses_1', null)
    expect(notices.notices.at(-1)?.text).toBe('Goal files cleared.')

    await commands.runSlash('/goal text Final', 'ses_1')
    await commands.runSlash('/goal clear', 'ses_1')
    expect(setGoalSpy).toHaveBeenLastCalledWith('ses_1', null)
    expect(notices.notices.at(-1)?.text).toBe('Goal cleared.')

    await expect(commands.runSlash('/goal remove nonexistent.md', 'ses_1')).rejects.toThrow(
      'Goal file is not in the current goal: nonexistent.md',
    )
    await expect(commands.runSlash('/goal show extra', 'ses_1')).rejects.toThrow('Usage: /goal show')
    await expect(commands.runSlash('/goal unknown', 'ses_1')).rejects.toThrow('Unknown /goal subcommand')
  })
})
