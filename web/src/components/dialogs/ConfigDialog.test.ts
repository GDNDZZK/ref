import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { parseJsonc } from '../../config/jsonc.ts'
import { highlight, type Highlighted } from '../../highlight/highlighter.ts'
import { createAppI18n } from '../../i18n/index.ts'
import { RefError, RefResponseError } from '../../net/connection.ts'
import { PROTOCOL_VERSION } from '../../proto/generated'
import type {
  ConfigFilesInfo,
  ConfigResetPreview,
  ServerConfigInfo,
  SubscriptionEdits,
} from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useWorkspaceStore } from '../../stores/workspace.ts'
import { useNoticesStore } from '../../stores/notices.ts'
import { useUpdateStore } from '../../stores/update.ts'
import ConfigDialog from './ConfigDialog.vue'

vi.mock('../../highlight/highlighter.ts', () => ({ MAX_CHARS: 200_000, highlight: vi.fn() }))

function makeInfo(overrides: Partial<ConfigFilesInfo> = {}): ConfigFilesInfo {
  const raw =
    '{\n  "$name": "Work",\n  "model": "anthropic/claude-sonnet-4-5",\n  "customKey": { "keep": 1 },\n  "provider": {\n    "anthropic": {\n      "options": {\n        "apiKey": "{env:ANTHROPIC_API_KEY}"\n      }\n    }\n  },\n  "agent": {\n    "build": {\n      "color": "blue"\n    }\n  }\n}\n'
  return {
    config_dir: '/home/user/.config/ref',
    files: [
      {
        file: 'ref.json',
        active: true,
        exists: true,
        label: 'Work',
        summary: '1 provider · anthropic/claude-sonnet-4-5',
        modified_at: 1000,
        size: raw.length,
        is_external: false,
      },
      {
        file: 'ref.json.1.bak',
        active: false,
        exists: true,
        label: 'Personal',
        summary: '1 provider · openai/gpt-5',
        modified_at: 900,
        size: 120,
        is_external: false,
      },
    ],
    selected_file: 'ref.json',
    raw_text: raw,
    parsed: JSON.parse(raw),
    env_status: { ANTHROPIC_API_KEY: true },
    has_jsonc_override: true,
    env_config_override: '/tmp/override.json',
    project_overrides: ['/work/.ref/ref.json'],
    warnings: ['sample warning'],
    ...overrides,
  }
}

function subscribed(raw = '{"model":"p/a"}', overrides: Partial<SubscriptionEdits> = {}): ConfigFilesInfo {
  const info = makeInfo({ raw_text: raw, parsed: JSON.parse(raw) })
  info.files[0]!.subscription = {
    url: 'https://example.com/profile',
    auto_update: true,
    interval_minutes: 60,
    update_on_startup: true,
  }
  info.subscription_edits = {
    revision: 'r1',
    status: 'ready',
    changes: [{ id: 'pin', path: ['model'], kind: 'set', blocked: false }],
    ...overrides,
  }
  return info
}

function result(raw: string, ids = ['pin']): ConfigResetPreview {
  return { file: 'ref.json', revision: 'r1', raw_text: raw, release_ids: ids, changes: [] }
}

describe('ConfigDialog', () => {
  let pinia = createPinia()

  beforeEach(() => {
    vi.mocked(highlight).mockReset()
    pinia = createPinia()
    setActivePinia(pinia)
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  })

  afterEach(() => {
    document.body.innerHTML = ''
    vi.unstubAllGlobals()
  })

  async function setup(initial = makeInfo(), section?: 'providers' | 'agents' | 'mcp', locale = 'en') {
    const connection = useConnectionStore()
    const config: ServerConfigInfo = {
      agents: [],
      default_agent: 'build',
      models: [],
      commands: [],
      mcp: [],
      tui: null,
      warnings: [],
    }
    const loadConfig = vi.spyOn(connection, 'loadConfig').mockResolvedValue(config)
    connection.state = 'open'
    connection.hello = { server_version: '0.2.8', cwd: '/work', protocol: PROTOCOL_VERSION }
    const dialogs = useDialogsStore()
    const notices = useNoticesStore()
    const workspace = useWorkspaceStore()
    workspace.cwd = '/work'

    // A newly saved backup must be present in subsequent listings, including
    // a reload of the same file. Never synthesize a missing selected entry.
    const saved = new Map<string, ConfigFilesInfo>()
    const getConfigFiles = vi.spyOn(connection, 'getConfigFiles').mockImplementation(async (file) => {
      const latest = file && saved.get(file)
      if (latest) return latest
      if (!file || file === initial.selected_file) return initial
      return makeInfo({
        selected_file: file,
        raw_text: '{\n  "$name": "Personal"\n}\n',
        parsed: { $name: 'Personal' },
      })
    })
    const previewConfigReset = vi.spyOn(connection, 'previewConfigReset')
    const saveConfigFile = vi.spyOn(connection, 'saveConfigFile').mockImplementation(async (file, content) => {
      const parsed = parseJsonc(content) as ConfigFilesInfo['parsed']
      const info = makeInfo({ selected_file: file, raw_text: content, parsed })
      if (!info.files.some((entry) => entry.file === file)) {
        info.files.push({ ...info.files[0]!, file, active: false })
      }
      saved.set(file, info)
      return info
    })
    const createConfigFile = vi
      .spyOn(connection, 'createConfigFile')
      .mockResolvedValue(makeInfo({ raw_text: '{\n  "$name": "Lab"\n}\n', parsed: { $name: 'Lab' } }))
    const selectConfigFile = vi.spyOn(connection, 'selectConfigFile').mockImplementation(async (file) => ({
      ...initial,
      selected_file: file,
      files: initial.files.map((entry) => ({ ...entry, active: entry.file === file })),
    }))
    const deleteConfigFile = vi.spyOn(connection, 'deleteConfigFile').mockResolvedValue(initial)
    const setConfigSubscription = vi.spyOn(connection, 'setConfigSubscription').mockResolvedValue(initial)
    const refreshConfigSubscription = vi
      .spyOn(connection, 'refreshConfigSubscription')
      .mockResolvedValue(initial)
    const reloadConfig = vi.spyOn(connection, 'reloadConfig').mockResolvedValue({ config, warnings: [] })

    dialogs.open({ kind: 'config', section })
    const wrapper = mount(ConfigDialog, {
      props: { section },
      attachTo: document.body,
      global: { plugins: [pinia, createAppI18n([locale])] },
    })
    await flushPromises()
    return {
      connection,
      wrapper,
      dialogs,
      notices,
      loadConfig,
      getConfigFiles,
      previewConfigReset,
      saveConfigFile,
      createConfigFile,
      selectConfigFile,
      deleteConfigFile,
      setConfigSubscription,
      refreshConfigSubscription,
      reloadConfig,
    }
  }

  async function shortcut(key: string): Promise<void> {
    window.dispatchEvent(new KeyboardEvent('keydown', { key, ctrlKey: true }))
    await flushPromises()
  }

  it('loads workspace config on mount and surfaces a later load failure', async () => {
    const dialog = await setup()
    expect(dialog.loadConfig.mock.calls).toEqual([['/work', { silentWarnings: true }]])
    expect(dialog.getConfigFiles.mock.calls).toEqual([[undefined, '/work']])
    expect(dialog.reloadConfig).not.toHaveBeenCalled()
    expect(dialog.notices.notices).toEqual([])

    dialog.loadConfig.mockRejectedValueOnce(new Error('workspace load failed'))
    useWorkspaceStore().cwd = '/other'
    await flushPromises()

    expect(dialog.loadConfig).toHaveBeenCalledTimes(2)
    expect(dialog.loadConfig).toHaveBeenLastCalledWith('/other', { silentWarnings: true })
    expect(dialog.notices.notices).toEqual([
      { id: expect.any(Number), level: 'error', text: 'workspace load failed', repeats: 0 },
    ])
    expect(dialog.reloadConfig).not.toHaveBeenCalled()
    expect(dialog.saveConfigFile).not.toHaveBeenCalled()
    expect(dialog.createConfigFile).not.toHaveBeenCalled()
    expect(dialog.selectConfigFile).not.toHaveBeenCalled()
    expect(dialog.deleteConfigFile).not.toHaveBeenCalled()
    expect(dialog.setConfigSubscription).not.toHaveBeenCalled()
    expect(dialog.refreshConfigSubscription).not.toHaveBeenCalled()
    dialog.wrapper.unmount()
  })

  it('never reports success for a response with no matching selected entry', async () => {
    const initial = makeInfo({ selected_file: 'ref.json.1.bak' })
    const { wrapper, notices, createConfigFile } = await setup(initial)
    const invalid = makeInfo({ selected_file: 'team.json' })
    createConfigFile.mockResolvedValueOnce(invalid)
    await wrapper.get('button[title="New"]').trigger('click')
    await wrapper.get('.create-bar .file-input').setValue('team.json')
    await wrapper
      .findAll('.create-bar button')
      .find((btn) => btn.text() === 'Create')!
      .trigger('click')
    await flushPromises()
    expect(createConfigFile).toHaveBeenCalledTimes(1)
    expect(notices.notices).toEqual([])
    expect(wrapper.text()).toContain('Copy your draft')
    expect(wrapper.get('.file-path').text()).toContain('ref.json.1.bak')
    wrapper.unmount()

    const fresh = await setup(initial)
    fresh.getConfigFiles.mockResolvedValueOnce({ ...initial, files: [initial.files[0]!] })
    await fresh.wrapper.get('button[aria-label="Reload profile from disk"]').trigger('click')
    await flushPromises()
    expect(fresh.wrapper.text()).toContain('Copy your draft')
    expect(fresh.notices.notices).toEqual([])
    fresh.wrapper.unmount()
  })

  it('cancels a vetoed backend change, including after an explicit discard', async () => {
    const { wrapper, connection, dialogs } = await setup()
    const action = { mode: 'temporary', url: 'wss://new/ws', token: 'discarded' } as const
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('Unsaved')
    connection.switchBackend(action)
    await flushPromises()
    expect(connection.temporaryBackend).toBeUndefined()
    await wrapper.get('.prompt-bar button:first-child').trigger('click')
    expect(dialogs.current?.kind).toBe('config')
    connection.switchBackend(action)
    await flushPromises()
    await wrapper
      .findAll('.prompt-bar button')
      .find((btn) => btn.text() === 'Discard')!
      .trigger('click')
    await flushPromises()
    expect(dialogs.current).toBeUndefined()
    expect(connection.temporaryBackend).toBeUndefined()
    connection.switchBackend({ mode: 'temporary', url: action.url })
    expect(connection.temporaryBackend).toEqual({ url: action.url })
    wrapper.unmount()
  })

  it('requires a guarded disk read after idle reconnect, including for unversioned edits', async () => {
    const { wrapper, connection, getConfigFiles, reloadConfig, saveConfigFile } = await setup()
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    const draft = '{"secret":"copy this"}'
    await wrapper.get('.json-pane textarea').setValue(draft)
    connection.state = 'connecting'
    await shortcut('s')
    connection.hello = { ...connection.hello! }
    connection.state = 'open'
    await shortcut('s')
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).toContain('Connection changed')
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(draft)
    await wrapper.get('button[aria-label="Reload profile from disk"]').trigger('click')
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    await wrapper
      .findAll('.prompt-bar button')
      .find((btn) => btn.text() === 'Discard')!
      .trigger('click')
    await flushPromises()
    expect(reloadConfig).not.toHaveBeenCalled()
    expect(getConfigFiles).toHaveBeenLastCalledWith(undefined, '/work')
    expect(getConfigFiles).toHaveBeenCalledTimes(2)
    await wrapper.get('.json-pane textarea').setValue('{"new":1}')
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', '{"new":1}', '/work']])
    wrapper.unmount()
  })

  it('drops a preview across hello changes and clears the retained draft on observer downgrade', async () => {
    const { wrapper, connection, dialogs, previewConfigReset, saveConfigFile } = await setup(subscribed())
    let finish!: (value: ConfigResetPreview) => void
    previewConfigReset.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.json-pane textarea').setValue('{"model":"p/b"}')
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    connection.hello = { ...connection.hello! }
    finish(result('{}'))
    await flushPromises()
    expect(wrapper.text()).not.toContain('Undo reset')
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toContain('p/b')
    await wrapper.get('[role="listitem"] button').trigger('click')
    await shortcut('s')
    expect(previewConfigReset).toHaveBeenCalledTimes(1)
    expect(saveConfigFile).not.toHaveBeenCalled()
    connection.hello = { ...connection.hello!, readonly: true }
    expect(dialogs.current).toBeUndefined()
    await flushPromises()
    expect(wrapper.find('.subscription-bar').exists()).toBe(false)
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe('')
    wrapper.unmount()
  })

  it('loads profiles, displays override banners, and preserves untouched keys across visual edits and save', async () => {
    const { wrapper, getConfigFiles, saveConfigFile } = await setup()
    expect(getConfigFiles).toHaveBeenCalledWith(undefined, '/work')
    expect(wrapper.text()).toContain('ref.jsonc also exists')
    expect(wrapper.text()).toContain('/tmp/override.json')
    expect(wrapper.text()).toContain('/work/.ref/ref.json')
    expect(wrapper.text()).toContain('sample warning')
    expect(wrapper.get('.file-path').text()).toBe('/home/user/.config/ref/ref.json')

    // Edit profile label ($name) in General section
    const nameInput = wrapper.get('input[placeholder="e.g. Work, Local"]')
    await nameInput.setValue('Studio')

    // Navigate through all 6 sections
    const navButtons = wrapper.findAll('.nav-item')
    expect(navButtons).toHaveLength(6)
    await navButtons[1]!.trigger('click') // Providers
    expect(wrapper.text()).toContain('anthropic')

    await navButtons[2]!.trigger('click') // Agents
    expect(wrapper.text()).toContain('Customized')

    await navButtons[3]!.trigger('click') // Permissions & Delays
    expect(wrapper.text()).toContain('Global tool permissions')

    await navButtons[4]!.trigger('click') // MCP Servers
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add local server'))!
      .trigger('click')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Create')!
      .trigger('click')
    const pasteInput = wrapper.get('input[placeholder*="npx -y"]')
    await pasteInput.setValue('npx -y "@mcp/fs" /work')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Split into argv')!
      .trigger('click')

    await navButtons[5]!.trigger('click') // Commands & Skills
    expect(wrapper.text()).toContain('Custom slash commands')

    // Save via Ctrl+S
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    const savedJson = JSON.parse(saveConfigFile.mock.calls[0]![1])
    expect(savedJson.$name).toBe('Studio')
    expect(savedJson.customKey).toEqual({ keep: 1 })
    expect(savedJson.provider.anthropic.options.apiKey).toBe('{env:ANTHROPIC_API_KEY}')
    expect(savedJson['mcp']['local-mcp'].command).toEqual(['npx', '-y', '@mcp/fs', '/work'])
    wrapper.unmount()
  })

  it('parses JSONC when switching JSON -> Visual and blocks invalid JSON without losing edits', async () => {
    const { wrapper } = await setup()
    const radios = wrapper.findAll('.topbar-right [role="radio"]')
    await radios[1]!.trigger('click') // JSON mode

    const area = wrapper.get('.json-pane textarea')
    await area.setValue('{ invalid json ')
    await radios[0]!.trigger('click') // attempt Visual mode
    expect(wrapper.text()).toContain('JSON syntax error')
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe('{ invalid json ')

    // Valid JSONC with comment + trailing comma switches cleanly to Visual mode
    await area.setValue('{\n  // comment\n  "$name": "FromJsonc",\n}\n')
    await radios[0]!.trigger('click')
    expect(wrapper.find('.json-pane').exists()).toBe(false)
    expect((wrapper.get('input[placeholder="e.g. Work, Local"]').element as HTMLInputElement).value).toBe(
      'FromJsonc',
    )
    wrapper.unmount()
  })

  it('guards Esc, scrim click, profile switching, and activation when dirty until Discard is confirmed', async () => {
    const {
      wrapper,
      dialogs,
      notices,
      getConfigFiles,
      selectConfigFile,
      createConfigFile,
      deleteConfigFile,
    } = await setup()
    const nameInput = wrapper.get('input[placeholder="e.g. Work, Local"]')
    await nameInput.setValue('UnsavedName')

    // Esc and scrim click are intercepted while dirty
    dialogs.requestClose('escape')
    await flushPromises()
    expect(dialogs.current?.kind).toBe('config')
    expect(wrapper.text()).toContain('Unsaved changes')

    // Cancel keeps dialog open and dirty
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Cancel')!
      .trigger('click')
    expect(wrapper.find('.prompt-bar').exists()).toBe(false)

    // Profile switch while dirty triggers unsaved prompt; Discard loads backup via getConfigFiles without calling selectConfigFile
    const select = wrapper.get('select.profile-select')
    ;(select.element as HTMLSelectElement).value = 'ref.json.1.bak'
    await select.trigger('change')
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    expect(selectConfigFile).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('Unsaved changes')

    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Discard')!
      .trigger('click')
    await flushPromises()
    expect(getConfigFiles).toHaveBeenCalledWith('ref.json.1.bak', '/work')
    expect(selectConfigFile).not.toHaveBeenCalled()
    expect(wrapper.get('.file-path').text()).toBe('/home/user/.config/ref/ref.json.1.bak')

    // Set active button is shown for non-active backup profiles and respects dirty guard
    const setActiveBtn = wrapper.findAll('button').find((b) => b.text() === 'Set active')
    expect(setActiveBtn?.exists()).toBe(true)
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('EditedPersonal')
    await setActiveBtn!.trigger('click')
    expect(selectConfigFile).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('Unsaved changes')

    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Discard')!
      .trigger('click')
    await flushPromises()
    expect(selectConfigFile).toHaveBeenCalledWith('ref.json.1.bak', '/work')
    expect(notices.notices.map((n) => n.text)).toContain('Activated profile — click Reload to apply')
    expect(wrapper.findAll('button').find((b) => b.text() === 'Set active')).toBeUndefined()

    // + New profile and Delete profile
    await wrapper.find('button[title="New"]').trigger('click')
    await wrapper.get('.inline-input').setValue('Lab')
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Create')!
      .trigger('click')
    await flushPromises()
    expect(createConfigFile).toHaveBeenCalledWith({ label: 'Lab', cloneCurrent: true, cwd: '/work' })

    await wrapper.find('button[title="Delete"]').trigger('click')
    expect(wrapper.text()).toContain('Another profile will become active')
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Delete')!
      .trigger('click')
    await flushPromises()
    expect(deleteConfigFile).toHaveBeenCalledWith('ref.json', '/work')
    wrapper.unmount()
  })

  it('shows distinct notices for backup creation, active vs backup save/delete, and reloads active configuration', async () => {
    const { wrapper, notices, getConfigFiles, createConfigFile, deleteConfigFile, reloadConfig } =
      await setup()

    // Creating a profile when ref.json already exists creates a numbered backup without overwriting ref.json
    createConfigFile.mockResolvedValueOnce(
      makeInfo({
        selected_file: 'ref.json.2.bak',
        files: [
          ...makeInfo().files,
          {
            file: 'ref.json.2.bak',
            active: false,
            exists: true,
            label: 'Lab',
            summary: 'empty',
            modified_at: 1100,
            size: 18,
            is_external: false,
          },
        ],
        raw_text: '{\n  "$name": "Lab"\n}\n',
        parsed: { $name: 'Lab' },
      }),
    )
    await wrapper.find('button[title="New"]').trigger('click')
    await wrapper.get('.inline-input').setValue('Lab')
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Create')!
      .trigger('click')
    await flushPromises()
    expect(wrapper.get('.file-path').text()).toBe('/home/user/.config/ref/ref.json.2.bak')
    expect(notices.notices.map((n) => n.text)).toContain(
      'Created profile ref.json.2.bak (active config unchanged)',
    )

    // Saving the non-active profile shows profile-specific toast
    notices.clear()
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('Lab Edited')
    await wrapper
      .findAll('.footer-actions button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()
    expect(notices.notices.map((n) => n.text)).toEqual(['Saved profile ref.json.2.bak'])

    // Reload on a non-active local profile re-reads disk without calling reloadConfig
    notices.clear()
    const reloadDiskBtn = wrapper.get('button[aria-label="Reload profile from disk"]')
    await reloadDiskBtn.trigger('click')
    await flushPromises()
    expect(reloadConfig).not.toHaveBeenCalled()
    expect(getConfigFiles).toHaveBeenCalledWith('ref.json.2.bak', '/work')
    expect(wrapper.get('.file-path').text()).toContain('ref.json.2.bak')
    expect(notices.notices.map((n) => n.text)).toEqual(['Reloaded ref.json.2.bak'])

    notices.clear()
    getConfigFiles.mockRejectedValueOnce(
      new RefError('Config profile not found: ref.json.2.bak', 'not_found'),
    )
    getConfigFiles.mockResolvedValueOnce(makeInfo())
    await reloadDiskBtn.trigger('click')
    await flushPromises()
    expect(getConfigFiles).toHaveBeenLastCalledWith(undefined, '/work')
    expect(wrapper.get('.file-path').text()).toBe('/home/user/.config/ref/ref.json')
    expect(notices.notices.map((n) => n.text)).toEqual(['Reloaded ref.json.2.bak'])

    // Reload on the active profile calls reloadConfig and clears release catalog
    notices.clear()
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
    const reloadBtn = wrapper.get('button[aria-label="Reload and apply active configuration"]')
    await reloadBtn.trigger('click')
    await flushPromises()
    expect(reloadConfig).toHaveBeenCalledWith('/work')
    expect(getConfigFiles).toHaveBeenLastCalledWith('ref.json', '/work')
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.releasesIncludePrerelease).toBeNull()
    expect(notices.notices.map((n) => n.text)).toEqual(['Configuration reloaded'])

    // Saving active ref.json prompts user to click Reload to apply
    notices.clear()
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('Work v2')
    await wrapper
      .findAll('.footer-actions button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()
    expect(notices.notices.map((n) => n.text)).toEqual(['Saved ref.json — click Reload to apply'])

    // Deleting active ref.json vs deleting a backup profile show distinct toasts
    notices.clear()
    await wrapper.find('button[title="Delete"]').trigger('click')
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Delete')!
      .trigger('click')
    await flushPromises()
    expect(notices.notices.map((n) => n.text)).toEqual(['Deleted ref.json — click Reload to apply'])

    const select = wrapper.get('select.profile-select')
    ;(select.element as HTMLSelectElement).value = 'ref.json.1.bak'
    await select.trigger('change')
    await flushPromises()
    notices.clear()
    deleteConfigFile.mockResolvedValueOnce(makeInfo())
    await wrapper.find('button[title="Delete"]').trigger('click')
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Delete')!
      .trigger('click')
    await flushPromises()
    expect(deleteConfigFile).toHaveBeenLastCalledWith('ref.json.1.bak', '/work')
    expect(notices.notices.map((n) => n.text)).toEqual(['Deleted ref.json.1.bak'])
    wrapper.unmount()
  })

  it('edits MCP executable and arguments independently while supporting legacy command/args schemas', async () => {
    const raw = JSON.stringify(
      {
        mcp: {
          'legacy-str': { type: 'local', command: 'uvx mcp-git --repo /tmp' },
          'legacy-pair': { type: 'local', command: 'npx', args: ['-y', '@mcp/fs'] },
        },
      },
      null,
      2,
    )
    const { wrapper, saveConfigFile } = await setup(
      makeInfo({ raw_text: raw, parsed: JSON.parse(raw) }),
      'mcp',
    )

    const cards = wrapper.findAll('.card')
    expect(cards).toHaveLength(2)
    await cards[0]!.get('.expand-btn').trigger('click')
    await cards[1]!.get('.expand-btn').trigger('click')

    // Legacy string command splits into executable + args
    const legacyStrExec = cards[0]!.get('.mcp-exec-input')
    expect((legacyStrExec.element as HTMLInputElement).value).toBe('uvx')
    expect(
      cards[0]!.findAll('.mcp-args-editor .item-row input').map((i) => (i.element as HTMLInputElement).value),
    ).toEqual(['mcp-git', '--repo', '/tmp'])

    // Clearing executable temporarily preserves arguments without shifting args[0] into command[0]
    // while showing validation error and blocking Save until an executable is provided
    await legacyStrExec.setValue('')
    expect(
      cards[0]!.findAll('.mcp-args-editor .item-row input').map((i) => (i.element as HTMLInputElement).value),
    ).toEqual(['mcp-git', '--repo', '/tmp'])
    expect(cards[0]!.get('.error').text()).toContain('Command is required')
    const saveBtn = wrapper.findAll('button').find((b) => b.text() === 'Save')!
    expect((saveBtn.element as HTMLButtonElement).disabled).toBe(true)
    await legacyStrExec.setValue('uvx')
    expect((saveBtn.element as HTMLButtonElement).disabled).toBe(false)

    // Legacy command + args pair loads cleanly and supports separate executable/arg edits
    const legacyPairExec = cards[1]!.get('.mcp-exec-input')
    expect((legacyPairExec.element as HTMLInputElement).value).toBe('npx')
    await legacyPairExec.setValue('bunx')
    await cards[1]!.get('.mcp-args-editor .add-row input').setValue('/work')
    await cards[1]!.get('.mcp-args-editor .add-row button').trigger('click')

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    const savedJson = JSON.parse(saveConfigFile.mock.calls[0]![1])
    expect(savedJson.mcp['legacy-str'].command).toEqual(['uvx', 'mcp-git', '--repo', '/tmp'])
    expect(savedJson.mcp['legacy-str'].args).toBeUndefined()
    expect(savedJson.mcp['legacy-pair'].command).toEqual(['bunx', '-y', '@mcp/fs', '/work'])
    expect(savedJson.mcp['legacy-pair'].args).toBeUndefined()
    wrapper.unmount()
  })

  it('flushes unsplit MCP paste command draft on save and clears it on discard', async () => {
    const raw = JSON.stringify({ mcp: { srv: { type: 'local', command: [] } } }, null, 2)
    const { wrapper, saveConfigFile } = await setup(
      makeInfo({ raw_text: raw, parsed: JSON.parse(raw) }),
      'mcp',
    )

    await wrapper.get('.card .expand-btn').trigger('click')
    const pasteInput = wrapper.get('input[placeholder*="npx -y"]')
    await pasteInput.setValue('npx -y "@mcp/github" --readonly')

    // Unsplit paste draft marks the dialog dirty and enables Discard/Save
    const discardBtn = wrapper.findAll('button').find((b) => b.text() === 'Discard')
    expect(discardBtn?.exists()).toBe(true)
    const saveBtn = wrapper.findAll('button').find((b) => b.text() === 'Save')!
    expect((saveBtn.element as HTMLButtonElement).disabled).toBe(false)

    // Discard clears the unsplit paste draft
    await discardBtn!.trigger('click')
    await flushPromises()
    await wrapper.get('.card .expand-btn').trigger('click')
    expect((wrapper.get('input[placeholder*="npx -y"]').element as HTMLInputElement).value).toBe('')

    // Re-enter paste command without clicking Split, then Save directly
    await wrapper.get('input[placeholder*="npx -y"]').setValue('npx -y "@mcp/github" --readonly')
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    const savedJson = JSON.parse(saveConfigFile.mock.calls[0]![1])
    expect(savedJson.mcp.srv.command).toEqual(['npx', '-y', '@mcp/github', '--readonly'])
    await wrapper.get('.card .expand-btn').trigger('click')
    expect((wrapper.get('input[placeholder*="npx -y"]').element as HTMLInputElement).value).toBe('')
    wrapper.unmount()
  })

  it('warns when MCP command[0] contains whitespace and prepends split tokens before existing arguments', async () => {
    const raw = JSON.stringify(
      { mcp: { broken: { type: 'local', command: ['npx @browsermcp/mcp@latest', '--port', '3000'] } } },
      null,
      2,
    )
    const { wrapper, saveConfigFile } = await setup(
      makeInfo({ raw_text: raw, parsed: JSON.parse(raw) }),
      'mcp',
    )

    await wrapper.get('.card .expand-btn').trigger('click')
    expect((wrapper.get('.mcp-exec-input').element as HTMLInputElement).value).toBe(
      'npx @browsermcp/mcp@latest',
    )
    expect(wrapper.find('.warn-banner').exists()).toBe(true)

    await wrapper.get('.warn-banner button').trigger('click')
    expect((wrapper.get('.mcp-exec-input').element as HTMLInputElement).value).toBe('npx')
    expect(
      wrapper.findAll('.mcp-args-editor .item-row input').map((i) => (i.element as HTMLInputElement).value),
    ).toEqual(['@browsermcp/mcp@latest', '--port', '3000'])
    expect(wrapper.find('.warn-banner').exists()).toBe(false)

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    const savedJson = JSON.parse(saveConfigFile.mock.calls[0]![1])
    expect(savedJson.mcp.broken.command).toEqual(['npx', '@browsermcp/mcp@latest', '--port', '3000'])
    wrapper.unmount()
  })

  it('formats profile option badges and creates a remote subscription profile with validation', async () => {
    const subscribedInfo = makeInfo({
      subscription_edits: { revision: 'r1', status: 'ready', changes: [] },
      files: [
        {
          file: 'ref.json',
          active: true,
          exists: true,
          label: 'Work',
          summary: '1 provider',
          modified_at: 1000,
          size: 100,
          is_external: false,
          subscription: {
            name: 'Work sub',
            url: 'https://example.com/work.json',
            auto_update: true,
            interval_minutes: 60,
            update_on_startup: true,
          },
        },
        {
          file: '/shared/ext.json',
          active: false,
          exists: true,
          label: 'Shared',
          summary: '1 provider',
          modified_at: 900,
          size: 90,
          is_external: true,
        },
      ],
    })
    const { wrapper, notices, createConfigFile } = await setup(subscribedInfo)

    const optionTexts = wrapper.findAll('select.profile-select option').map((o) => o.text())
    expect(optionTexts[0]).toContain('Work (ref.json) (Active) [URL]')
    expect(optionTexts[1]).toContain('Shared (/shared/ext.json) [External]')

    // Open + New and switch to From URL mode
    await wrapper.get('button[title="New"]').trigger('click')
    await wrapper.get('.create-header [role="radio"]:last-child').trigger('click')

    // Validate empty URL and invalid URL scheme
    const createBtn = () => wrapper.findAll('.create-bar button').find((b) => b.text() === 'Create')!
    await createBtn().trigger('click')
    expect(wrapper.get('.sub-form-error').text()).toBe('Subscription URL is required.')
    expect(createConfigFile).not.toHaveBeenCalled()

    const urlInput = wrapper.get('.create-bar input[type="url"]')
    await urlInput.setValue('ftp://example.com/ref.json')
    await createBtn().trigger('click')
    expect(wrapper.get('.sub-form-error').text()).toBe('Enter a valid http:// or https:// URL.')

    // Validate minimum interval of 5 minutes
    await urlInput.setValue('https://example.com/team.json')
    const intervalInput = wrapper.get('.create-bar .interval-input')
    await intervalInput.setValue('3')
    await createBtn().trigger('click')
    expect(wrapper.get('.sub-form-error').text()).toBe('Interval must be an integer of at least 5 minutes.')

    // Clicking a preset sets interval and clears validation error
    await wrapper
      .findAll('.create-bar .preset-btn')
      .find((b) => b.text() === '6h')!
      .trigger('click')
    expect(wrapper.find('.sub-form-error').exists()).toBe(false)
    expect((intervalInput.element as HTMLInputElement).value).toBe('360')

    // Fill optional display name and custom file name
    await wrapper.get('.create-bar .sub-name-input').setValue('Team')
    await wrapper.get('.create-bar .file-input').setValue('team.json')

    createConfigFile.mockResolvedValueOnce(
      makeInfo({
        selected_file: 'team.json',
        files: [
          ...subscribedInfo.files,
          {
            ...subscribedInfo.files[0]!,
            active: false,
            file: 'team.json',
            label: 'Team',
            subscription: {
              ...subscribedInfo.files[0]!.subscription!,
              name: 'Team',
              url: 'https://example.com/team.json',
              interval_minutes: 360,
            },
          },
        ],
        subscription_edits: { revision: 'team-r1', status: 'ready', changes: [] },
        raw_text: '{\n  "$name": "Team"\n}\n',
        parsed: { $name: 'Team' },
      }),
    )
    await createBtn().trigger('click')
    await flushPromises()

    expect(createConfigFile).toHaveBeenCalledWith({
      label: 'Team',
      file: 'team.json',
      cloneCurrent: false,
      subscription: {
        name: 'Team',
        url: 'https://example.com/team.json',
        auto_update: true,
        interval_minutes: 360,
        update_on_startup: true,
      },
      cwd: '/work',
    })
    expect(wrapper.get('.file-path').text()).toContain('team.json')
    expect(wrapper.get('.sub-pill').text()).toContain('360m')
    expect(notices.notices.map((n) => n.text)).toContain('Created subscription profile team.json')
    wrapper.unmount()
  })

  const localDraft = '{"n":2}\n'
  const localRow = makeInfo().files[0]!
  it.each([
    { raw_text: '{"n":1}' },
    { raw_text: '{"n":2}\r\n' },
    { raw_text: `\uFEFF${localDraft}` },
    { raw_text: `/*note*/${localDraft}` },
    { raw_text: localDraft.trimEnd() },
    { files: [] },
    { files: [localRow, localRow] },
    { files: [{ ...localRow, exists: false }] },
    { files: [{ ...localRow, summary: null }] },
    { files: [{ ...localRow, subscription: subscribed().files[0]!.subscription }] },
    { selected_file: 'other' },
    { subscription_edits: subscribed().subscription_edits },
    { parse_error: 'sensitive-data' },
    { parsed: [] },
    { env_status: { x: 1 } },
    { warnings: [false] },
    { project_overrides: null },
    { config_dir: undefined },
    { has_jsonc_override: null },
  ])('local reply must echo submitted text #%#', async (patch) => {
    const dialog = await setup(makeInfo({ raw_text: '{"n":1}', parsed: { n: 1 } }))
    const { wrapper, dialogs, notices, saveConfigFile, getConfigFiles } = dialog
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.json-pane textarea').setValue(localDraft)
    await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    const reply = { ...makeInfo({ raw_text: localDraft }), ...patch }
    saveConfigFile.mockResolvedValueOnce(reply as ConfigFilesInfo)
    await wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(localDraft)
    expect(wrapper.text()).toContain('Copy your draft')
    expect(wrapper.text()).not.toContain('sensitive-data')
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', localDraft, '/work']])
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    expect(dialog.selectConfigFile).not.toHaveBeenCalled()
    expect(dialog.reloadConfig).not.toHaveBeenCalled()
    expect(dialogs.current?.kind).toBe('config')
    expect(notices.notices).toEqual([])
    wrapper.unmount()
  })

  it('accepts exact JSONC on an external profile and continues once', async () => {
    const draft = '\uFEFF{ /*note*/ "n":2, }\n'
    const info = makeInfo({ files: [{ ...localRow, is_external: true }, makeInfo().files[1]!] })
    const { wrapper, saveConfigFile, getConfigFiles, notices } = await setup(info)
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.json-pane textarea').setValue(draft)
    await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    saveConfigFile.mockResolvedValueOnce({ ...info, raw_text: draft, parsed: { n: 2 } })
    await wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', draft, '/work']])
    expect(getConfigFiles).toHaveBeenCalledTimes(2)
    expect(getConfigFiles).toHaveBeenLastCalledWith('ref.json.1.bak', '/work')
    expect(notices.notices).toHaveLength(1)
    wrapper.unmount()
  })

  it.each(['hello', 'readonly', 'unmount', 'edit'])('ignores late save after change #%#', async (change) => {
    const { wrapper, connection, saveConfigFile, notices } = await setup()
    let finish!: (reply: ConfigFilesInfo) => void
    saveConfigFile.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.json-pane textarea').setValue(localDraft)
    await shortcut('s')
    if (change === 'unmount') wrapper.unmount()
    else if (change === 'edit') {
      wrapper.getComponent({ name: 'TextAreaField' }).vm.$emit('update:modelValue', '{}')
    } else connection.hello = { ...connection.hello!, readonly: change === 'readonly' }
    finish(makeInfo({ raw_text: localDraft, parsed: { n: 2 } }))
    await flushPromises()
    expect(notices.notices).toEqual([])
    if (change !== 'unmount') wrapper.unmount()
  })

  const sentDraft = '{"n":0.1,"delay":{"b":1,"a":2}}'
  const priorText = sentDraft.replace('0.1', '0.10000000000000001')
  const updated = subscribed(sentDraft, { revision: 'r2', changes: [] })
  const binding = updated.files[0]!.subscription!
  it.each([
    subscribed(priorText),
    subscribed(priorText, { revision: 'r2' }),
    subscribed(sentDraft, { revision: 'r2', status: 'conflict' }),
    subscribed(sentDraft, { revision: 'r2', status: 'damaged' }),
    subscribed(sentDraft, {
      revision: 'r2',
      changes: [{ id: 'x', path: ['n'], kind: 'set', blocked: true }],
    }),
    subscribed('{"n":0.1,"delay":{"a":2,"b":1}}', { revision: 'r2' }),
    { ...updated, raw_text: '{' },
    { ...updated, raw_text: sentDraft.replace('{', '{"n":0.1,') },
    { ...updated, files: [{ ...localRow, subscription: { ...binding, auto_update: false } }] },
    { ...updated, files: [{ ...localRow, subscription: { ...binding, url: 'https://other.test' } }] },
    { ...updated, files: [{ ...localRow, subscription: { ...binding, name: 'other' } }] },
  ])('subscription reply proves D #%#', async (reply) => {
    const { wrapper, notices, saveConfigFile } = await setup(subscribed(priorText))
    await wrapper.get('.json-pane textarea').setValue(sentDraft)
    saveConfigFile.mockResolvedValueOnce(reply)
    await shortcut('s')
    expect(wrapper.text()).toContain('Copy your draft')
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(sentDraft)
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', sentDraft, '/work', 'r1', []]])
    expect(notices.notices).toEqual([])
    wrapper.unmount()
  })

  it.each(['pin', 'same', 'new'])('subscription reply proves releases #%#', async (scenario) => {
    const info = subscribed()
    const { wrapper, notices, previewConfigReset, saveConfigFile } = await setup(info)
    previewConfigReset.mockResolvedValueOnce(result(info.raw_text))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    const draft = scenario === 'same' ? info.raw_text : '{"model":"p/b"}'
    await wrapper.get('.json-pane textarea').setValue(draft)
    const id = scenario === 'new' ? 'replacement' : 'pin'
    const changes = scenario === 'same' ? [] : [{ ...info.subscription_edits!.changes[0]!, id }]
    const reply = subscribed(draft, { revision: scenario === 'same' ? 'r1' : 'r2', changes })
    saveConfigFile.mockResolvedValueOnce(reply)
    await shortcut('s')
    expect(notices.notices).toHaveLength(scenario === 'new' ? 1 : 0)
    if (scenario !== 'new') {
      expect(wrapper.text()).toContain('Undo reset')
      expect(wrapper.text()).toContain('Copy your draft')
      expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(draft)
    }
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', draft, '/work', 'r1', ['pin']]])
    wrapper.unmount()
  })

  it.each(['same', 'different', 'ledger'])('checks structural no-op ledger #%#', async (scenario) => {
    const info = subscribed('{"n":1}', { changes: [] })
    const { wrapper, notices, saveConfigFile } = await setup(info)
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.json-pane textarea').setValue('{"n":1.0}')
    const revision = scenario === 'different' ? 'r2' : 'r1'
    const reply =
      scenario === 'ledger' ? subscribed(info.raw_text) : subscribed(info.raw_text, { revision, changes: [] })
    saveConfigFile.mockResolvedValueOnce(reply)
    await shortcut('s')
    expect(notices.notices).toHaveLength(scenario === 'ledger' ? 0 : 1)
    if (scenario === 'same') expect(notices.notices[0]!.text).toContain('Only structural changes')
    wrapper.unmount()
  })

  it('redacts subscription errors, marks edits and stays subscribed on save', async () => {
    const subUrl = 'https://user:secret@example.com/very-long-team-config.json?key=tok123'
    const subscribedInfo = makeInfo({
      subscription_edits: { revision: 'r1', status: 'ready', changes: [] },
      files: [
        {
          file: 'ref.json',
          active: true,
          exists: true,
          label: 'Work',
          summary: '1 provider',
          modified_at: 1000,
          size: 120,
          is_external: false,
          subscription: {
            name: 'Team',
            url: subUrl,
            auto_update: true,
            interval_minutes: 60,
            update_on_startup: true,
            last_updated_at: 1760000060000,
            last_error: subUrl,
          },
        },
      ],
    })
    const { wrapper, notices, saveConfigFile } = await setup(subscribedInfo)

    expect(wrapper.get('.sub-url').text()).toBe('example.com')
    expect(wrapper.get('.sub-url').attributes('title')).toBeUndefined()
    expect(wrapper.get('.sub-pill').text()).toBe('Auto · every 60m')
    expect(wrapper.get('.sub-time').text()).toContain('Updated ')
    expect(wrapper.get('.sub-error').text()).toContain('Configuration request failed')
    expect(wrapper.text()).not.toContain('tok123')
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('Work Local')
    expect(wrapper.text()).toContain('Unsaved — save to apply')
    expect(wrapper.text()).toContain('Modified: 1')
    saveConfigFile.mockImplementationOnce(async (_file, content) => ({
      ...subscribed(content, { revision: 'r2' }),
      files: subscribedInfo.files,
    }))
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', metaKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledWith('ref.json', expect.any(String), '/work', 'r1', [])
    expect(wrapper.find('.subscription-bar').exists()).toBe(true)
    expect(notices.notices.map((n) => n.text)).toEqual(['Saved ref.json — click Reload to apply'])
    wrapper.unmount()
  })

  it('previews an equal-value unpin as one undoable unit; only explicit save releases it', async () => {
    const initial = subscribed()
    const { wrapper, saveConfigFile, previewConfigReset, notices } = await setup(initial)
    const save = () => wrapper.get('.footer-actions button:last-child')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    expect(saveConfigFile).not.toHaveBeenCalled()
    previewConfigReset.mockResolvedValueOnce(result(initial.raw_text))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledWith('ref.json', 'r1', initial.raw_text, [], {
      kind: 'items',
      ids: ['pin'],
      draft_paths: [],
    })
    expect(notices.notices).toEqual([])
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(save().attributes('disabled')).toBeUndefined()
    expect(wrapper.text()).toContain('Modified: 0')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true }))
    await flushPromises()
    expect(save().attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('Modified: 1')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', metaKey: true, shiftKey: true }))
    await flushPromises()
    saveConfigFile.mockResolvedValueOnce(subscribed(initial.raw_text, { revision: 'r2', changes: [] }))
    await save().trigger('click')
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledWith('ref.json', initial.raw_text, '/work', 'r1', ['pin'])
    expect(save().attributes('disabled')).toBeDefined()
    expect(wrapper.text()).not.toContain('Undo reset')
    wrapper.unmount()
  })

  it('carries accumulated release IDs across reset, editing, mode changes and save failure', async () => {
    const initial = subscribed('{"local":false}', {
      changes: [
        { id: 'pin', path: ['model'], kind: 'removed', blocked: false },
        { id: 'local', path: ['local'], kind: 'added', blocked: false },
      ],
    })
    const { wrapper, saveConfigFile, previewConfigReset, getConfigFiles } = await setup(initial)
    const radios = wrapper.findAll('.topbar-right [role="radio"]')
    await radios[1]!.trigger('click')
    const draft = '{"local":false,"retry":{"max_delay":9}}'
    await wrapper.get('.json-pane textarea').setValue(draft)
    const restored = '{"model":"p/b","local":false,"retry":{"max_delay":9}}'
    previewConfigReset.mockResolvedValueOnce({
      ...result(restored),
      changes: [
        { id: 'local', path: ['local'], kind: 'added', blocked: false },
        { path: ['retry', 'max_delay'], kind: 'set', blocked: false },
      ],
    })
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset.mock.calls[0]?.[2]).toBe(draft)
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(restored)
    await wrapper.get('.subscription-bar button:last-child.text-button').trigger('click')
    expect(previewConfigReset).toHaveBeenCalledTimes(1)
    const latest = '{"model":"p/b","retry":{"max_delay":2}}'
    previewConfigReset.mockResolvedValueOnce(result(latest, ['pin', 'local']))
    await wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenLastCalledWith('ref.json', 'r1', restored, ['pin'], { kind: 'all' })
    expect(saveConfigFile).not.toHaveBeenCalled()
    const edited = latest.replace(':2', ':7')
    await wrapper.get('.json-pane textarea').setValue(edited)
    await radios[0]!.trigger('click')
    await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    saveConfigFile.mockRejectedValueOnce(new RefError('sensitive-data', 'config_stale'))
    await wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledWith('ref.json', edited, '/work', 'r1', ['pin', 'local'])
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).not.toContain('sensitive-data')
    expect(wrapper.text()).toContain('Copy your draft')
    expect(wrapper.text()).toContain('Undo reset')
    await wrapper.get('.footer-actions button:first-child').trigger('click')
    expect(wrapper.text()).toContain('Modified: 2')
    expect(wrapper.text()).not.toContain('Undo reset')
    wrapper.unmount()
  })

  it('keeps the draft writable after a codeless rejection without continuing the switch', async () => {
    const { wrapper, saveConfigFile, getConfigFiles } = await setup(subscribed())
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    const area = () => wrapper.get('.json-pane textarea')
    const draft = JSON.stringify(Object.fromEntries(Array.from({ length: 4097 }, (_, i) => [`k${i}`, i])))
    await area().setValue(draft)
    await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    saveConfigFile.mockRejectedValueOnce(new RefResponseError('sensitive-data'))
    await wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('The server rejected this request')
    expect(wrapper.text()).not.toContain('sensitive-data')
    expect((area().element as HTMLTextAreaElement).value).toBe(draft)
    const corrected = '{"model":"p/b"}'
    await area().setValue(corrected)
    saveConfigFile.mockResolvedValueOnce(subscribed(corrected, { revision: 'r2' }))
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([
      ['ref.json', draft, '/work', 'r1', []],
      ['ref.json', corrected, '/work', 'r1', []],
    ])
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it.each([
    new RefError('sensitive-data'),
    new RefError('sensitive-data', 'config_conflict'),
    new RefError('sensitive-data', 'future'),
    new RefResponseError('sensitive-data', 'future'),
    new TypeError('sensitive-data'),
  ])('unconfirmed save never continues #%#', async (error) => {
    const { wrapper, saveConfigFile, getConfigFiles, notices, reloadConfig } = await setup(subscribed())
    const name = wrapper.get('input[placeholder="e.g. Work, Local"]')
    await name.setValue('Unsaved')
    await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    saveConfigFile.mockRejectedValueOnce(error)
    await wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect(wrapper.text()).not.toContain('sensitive-data')
    expect(wrapper.text()).toContain('Save not confirmed')
    expect((name.element as HTMLInputElement).value).toBe('Unsaved')
    await shortcut('s')
    expect(saveConfigFile).toHaveBeenCalledExactlyOnceWith('ref.json', expect.any(String), '/work', 'r1', [])
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    expect(reloadConfig).not.toHaveBeenCalled()
    expect(notices.notices).toEqual([])
    wrapper.unmount()
  })

  it('does not infer a write from an uncertain preview', async () => {
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(subscribed())
    previewConfigReset.mockRejectedValueOnce(new RefResponseError('sensitive-data', 'config_commit_unknown'))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(wrapper.text()).not.toMatch(/sensitive-data|Save not confirmed|Undo reset/)
    expect(wrapper.text()).toContain('Modified: 1')
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('locks writes on a lost or explicitly uncertain save and retains the draft', async () => {
    for (const error of [new RefError('lost'), new RefResponseError('unknown', 'config_commit_unknown')]) {
      const { wrapper, saveConfigFile } = await setup(subscribed())
      const name = wrapper.get('input[placeholder="e.g. Work, Local"]')
      await name.setValue('Unsaved')
      saveConfigFile.mockRejectedValueOnce(error)
      await shortcut('s')
      expect(wrapper.text()).toContain('Save not confirmed')
      expect((name.element as HTMLInputElement).value).toBe('Unsaved')
      await shortcut('s')
      expect(saveConfigFile).toHaveBeenCalledTimes(1)
      wrapper.unmount()
    }
  })

  it('keeps draft intact after a stale preview and does not send an unversioned subscription write', async () => {
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(subscribed())
    previewConfigReset.mockResolvedValueOnce({ ...result('{}'), revision: 'wrong' })
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Modified: 1')
    expect(wrapper.text()).not.toContain('Undo reset')
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
    const initial = subscribed()
    delete initial.subscription_edits
    const missing = await setup(initial)
    await missing.wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('Local')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(missing.saveConfigFile).not.toHaveBeenCalled()
    missing.wrapper.unmount()
  })

  it('previews blocked items together without writing, then saves the final edited draft', async () => {
    const initial = subscribed('{"a":1,"b":2}', {
      status: 'conflict',
      changes: [
        { id: 'a', path: ['a'], kind: 'set', blocked: true },
        { id: 'b', path: [], kind: 'removed', blocked: true },
      ],
    })
    const { wrapper, saveConfigFile, previewConfigReset, reloadConfig } = await setup(initial)
    previewConfigReset.mockResolvedValueOnce(result('{"model":"p/b"}', ['a', 'b']))
    const resolve = wrapper
      .findAll('.subscription-bar button')
      .find((b) => b.text() === 'Reset conflicting items')
    await resolve!.trigger('click')
    await flushPromises()
    expect(previewConfigReset.mock.calls[0]?.[4]).toEqual({ kind: 'items', ids: ['a', 'b'], draft_paths: [] })
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(wrapper.find('.prompt-bar').exists()).toBe(false)
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('After')
    saveConfigFile.mockImplementationOnce(async (_file, content) => subscribed(content, { revision: 'r2' }))
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    const args = saveConfigFile.mock.calls[0]!
    expect(JSON.parse(args[1])).toEqual({ model: 'p/b', $name: 'After' })
    expect(args.slice(2)).toEqual(['/work', 'r1', ['a', 'b']])
    expect(reloadConfig).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('allows explicit creation of a missing local file without subscription fields', async () => {
    const initial = makeInfo({ raw_text: '{}', parsed: {} })
    initial.files[0]!.exists = false
    const { wrapper, saveConfigFile } = await setup(initial)
    await wrapper.get('.footer-actions button:last-child').trigger('click')
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledWith('ref.json', '{}', '/work')
    wrapper.unmount()
  })

  it('recovers an omitted pin after a reset, keeping later typing on its own undo branch', async () => {
    const initial = subscribed('{"model":"p/b","delay":9}', {
      changes: [
        { id: 'pin', path: ['model'], kind: 'set', blocked: false },
        { id: 'wait', path: ['delay'], kind: 'set', blocked: false },
      ],
    })
    const { wrapper, previewConfigReset } = await setup(initial)
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    const area = () => wrapper.get('.json-pane textarea')
    const value = () => (area().element as HTMLTextAreaElement).value
    const before = '{"model":"p/a","delay":9}'
    const boundary = '{"model":"p/a","delay":1}'
    const after = '{"model":"p/c","delay":1}'
    await area().setValue(before)
    previewConfigReset.mockResolvedValueOnce(result(boundary, ['wait']))
    await wrapper.findAll('[role="listitem"] button')[1]!.trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledWith('ref.json', 'r1', before, [], {
      kind: 'items',
      ids: ['wait'],
      draft_paths: [],
    })
    expect(wrapper.text()).toContain('Modified: 0')
    await area().setValue(after)
    await shortcut('z')
    expect(value()).toBe(boundary)
    await shortcut('z')
    expect(value()).toBe(before)
    await shortcut('y')
    expect(value()).toBe(boundary)
    await shortcut('y')
    expect(value()).toBe(after)
    previewConfigReset.mockResolvedValueOnce(result(boundary, ['wait', 'pin']))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenLastCalledWith('ref.json', 'r1', after, ['wait'], {
      kind: 'items',
      ids: ['pin'],
      draft_paths: [],
    })
    expect(value()).toBe(boundary)
    wrapper.unmount()
  })

  const aliasPath = ['agent', 'a', 'can_spawn']
  const hidden = { id: 'opaque', path: [], kind: 'removed' as const, blocked: false }
  const visible = { id: 'known', path: aliasPath, kind: 'set' as const, blocked: false }
  const aliasRaw = '{"agent":{"a":{"can_spawn":false}}}'

  it.each([
    ['n'],
    ['model'],
    ['permission'],
    ['agent', 'a', 'tools'],
    ['agent', 'a', 'can_spawn', 'child'],
    ['x', 'a', 'can_spawn'],
    ['provider', 'p.options', 'baseURL'],
    ['mcp', 's', 'env', 'key'],
  ].map((path) => ({ path })))('rejects unrelated hidden releases #%#', async ({ path }) => {
    const initial = subscribed(aliasRaw, { changes: [{ ...visible, path }, hidden] })
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(initial)
    previewConfigReset.mockResolvedValueOnce(result('{}', ['known', 'opaque']))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledTimes(1)
    expect(wrapper.find('.prompt-bar').exists()).toBe(false)
    expect(wrapper.text()).toContain('Modified: 2')
    expect(wrapper.text()).not.toContain('Undo reset')
    await shortcut('s')
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it.each([
    result('{}', ['known', 'opaque', 'third']),
    result('{}', ['known', 'known']),
    result('{}', ['opaque']),
    result('{}', ['known', 'unknown']),
    result('{"a":1,"a":2}', ['known']),
    { ...result('{}', ['known']), changes: [{ ...hidden, blocked: true }] },
    { ...result('{}', ['known']), changes: [{ ...hidden, kind: 'set' as const }] },
    { ...result('{}', ['known']), changes: [visible] },
  ])('rejects impossible or malformed release sets #%#', async (reply) => {
    const initial = subscribed(aliasRaw, { changes: [visible, hidden, { ...hidden, id: 'third' }] })
    const { wrapper, previewConfigReset } = await setup(initial)
    previewConfigReset.mockResolvedValueOnce(reply)
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Copy your draft')
    expect(wrapper.find('.prompt-bar').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('Undo reset')
    wrapper.unmount()
  })

  it.each(['possible', 'occupied', 'excess'])('counts only available baseURL aliases #%#', async (scenario) => {
    const options = scenario === 'occupied' ? { baseURL: 'a', base_url: 'b' } : { baseURL: 'a' }
    const raw = JSON.stringify({ provider: { 'p.q': { options } } })
    const path = ['provider', 'p.q', 'options', 'baseURL']
    const changes = [{ ...visible, path }, hidden, { ...hidden, id: 'third' }]
    if (scenario === 'excess') changes.push({ ...hidden, id: 'fourth' })
    const { wrapper, previewConfigReset } = await setup(subscribed(raw, { changes }))
    previewConfigReset.mockResolvedValueOnce(result('{}', changes.map((item) => item.id)))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledTimes(1)
    if (scenario === 'possible') {
      expect(wrapper.get('.prompt-bar').text()).toContain('2 hidden and 0 visible')
      await wrapper.get('.prompt-bar button:first-child').trigger('click')
    } else expect(wrapper.text()).toContain('Copy your draft')
    expect(wrapper.text()).not.toContain('Undo reset')
    wrapper.unmount()
  })

  it.each(['unrelated', 'multiple', 'valid', 'child'])('checks reverse aliases #%#', async (scenario) => {
    let path = aliasPath
    if (scenario === 'unrelated') path = ['n']
    if (scenario === 'child') path = [...aliasPath, 'x']
    const changes = [hidden, { ...visible, path }]
    if (scenario === 'multiple') changes.push({ ...visible, id: 'third', path: ['mcp', 'a', 'env'] })
    const raw = scenario === 'child' ? aliasRaw.replace('false', '{"x":false}') : aliasRaw
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(subscribed(raw, { changes }))
    previewConfigReset.mockResolvedValueOnce(result('{}', changes.map((item) => item.id)))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    if (scenario === 'valid' || scenario === 'child') {
      expect(wrapper.get('.prompt-bar').text()).toContain('0 hidden and 1 visible')
      await wrapper.get('.prompt-bar button:first-child').trigger('click')
    } else expect(wrapper.text()).toContain('Copy your draft')
    expect(wrapper.text()).not.toContain('Undo reset')
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it.each(['{}', 'null', 'false', '[]', '1'])('uses saved type for draft parents #%#', async (value) => {
    const initial = subscribed(`{"parent":${value}}`, { changes: [hidden] })
    const { wrapper, previewConfigReset } = await setup(initial)
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.json-pane textarea').setValue('{"parent":42}')
    previewConfigReset.mockResolvedValueOnce(result('{}', ['opaque']))
    await wrapper.findAll('[role="listitem"] button')[1]!.trigger('click')
    await flushPromises()
    expect(previewConfigReset.mock.calls[0]![4]).toEqual({
      kind: 'items',
      ids: [],
      draft_paths: [['parent']],
    })
    expect(wrapper.find('.prompt-bar').exists()).toBe(value === '{}')
    expect(wrapper.text()).not.toContain('Undo reset')
    wrapper.unmount()
  })

  it.each([
    'escape',
    'scrim',
    'button',
    'cancel',
    'hello',
    'offline',
    'readonly',
    'unmount',
    'ids',
    'changes',
    'ledger',
  ])('confirms only possible opaque groups #%#', async (action) => {
    const initial = subscribed(aliasRaw, { changes: [visible, hidden, { ...hidden, id: 'other' }] })
    const dialog = await setup(initial, undefined, 'zh-CN')
    const { wrapper, connection, dialogs, previewConfigReset, saveConfigFile } = dialog
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    const reply = result('{"sensitive-data":true}', ['known', 'opaque'])
    previewConfigReset.mockResolvedValueOnce(reply)
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    const prompt = wrapper.get('.prompt-bar')
    expect(prompt.text()).toContain('另有 1 个隐藏项和 0 个可见项')
    expect(prompt.text()).toContain('一并重置到草稿')
    expect(document.activeElement).toBe(prompt.get('button').element)
    expect(wrapper.text()).not.toMatch(/sensitive-data|opaque/)
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(aliasRaw)
    if (action === 'escape' || action === 'scrim' || action === 'button') dialogs.requestClose(action)
    if (action === 'cancel') await prompt.get('button').trigger('click')
    if (action === 'hello') connection.hello = { ...connection.hello! }
    if (action === 'offline') connection.state = 'connecting'
    if (action === 'readonly') connection.hello = { ...connection.hello!, readonly: true }
    if (action === 'unmount') wrapper.unmount()
    if (action === 'ids' || action === 'changes' || action === 'ledger') {
      if (action === 'ids') reply.release_ids[1] = 'other'
      if (action === 'changes') reply.changes.push({ path: ['x'], kind: 'added', blocked: false })
      if (action === 'ledger') initial.subscription_edits!.changes[0] = { ...visible, kind: 'added' }
      await prompt.get('button:last-child').trigger('click')
    }
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledTimes(1)
    expect(saveConfigFile).not.toHaveBeenCalled()
    if (action === 'unmount') return
    expect(wrapper.find('.prompt-bar').exists()).toBe(false)
    if (action !== 'readonly') {
      expect(dialogs.current?.kind).toBe('config')
      expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(aliasRaw)
    }
    wrapper.unmount()
  })

  it('recovers atomic ancestor after zero delta and never reuses a released ID', async () => {
    const changes = [
      { ...visible, id: 'X', path: ['x'] },
      { ...visible, id: 'Y', path: ['y'] },
    ]
    const initial = subscribed('{"x":{"a":1,"b":1},"y":1}', { changes })
    const { wrapper, previewConfigReset } = await setup(initial)
    const base = '{"x":{"a":1,"b":2}}'
    const edited = base.replace(':2', ':3')
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    const area = () => wrapper.get('.json-pane textarea')
    await area().setValue(initial.raw_text.replace('"b":1', '"b":2'))
    previewConfigReset.mockResolvedValueOnce(result(base, ['Y']))
    await wrapper.findAll('[role="listitem"] button')[1]!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Modified: 0')
    await area().setValue(edited)
    await shortcut('z')
    await shortcut('y')
    previewConfigReset.mockResolvedValueOnce(result(base, ['X', 'Y']))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset.mock.calls[1]?.slice(2)).toEqual([
      edited,
      ['Y'],
      { kind: 'items', ids: ['X'], draft_paths: [] },
    ])
    await area().setValue(edited)
    previewConfigReset.mockResolvedValueOnce(result(base, ['X']))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset.mock.calls[2]?.slice(2)).toEqual([
      edited,
      ['X', 'Y'],
      { kind: 'items', ids: [], draft_paths: [['x', 'b']] },
    ])
    expect((area().element as HTMLTextAreaElement).value).toBe(edited)
    expect(wrapper.text()).toContain('Copy your draft')
    wrapper.unmount()
  })

  it('requests one alias ID but saves every release returned for its group', async () => {
    // subscription_patch::tests::aliases_and_invalid_targets: the old spawn
    // removal has an ID, but its dynamic path is deliberately not exposed.
    const initial = subscribed('{"agent":{"a":{"can_spawn":false}},"list":[1]}', {
      changes: [
        { id: 'op0', path: ['agent', 'a', 'can_spawn'], kind: 'added', blocked: false },
        { id: 'op1', path: [], kind: 'removed', blocked: false },
      ],
    })
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(initial)
    const base = '{"agent":{"a":{"spawn":true}},"list":[1]}'
    previewConfigReset.mockResolvedValueOnce(result(base, ['op0', 'op1']))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledWith('ref.json', 'r1', initial.raw_text, [], {
      kind: 'items',
      ids: ['op0'],
      draft_paths: [],
    })
    expect(wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
    expect(wrapper.text()).toContain('Modified: 2')
    await shortcut('s')
    expect(saveConfigFile).not.toHaveBeenCalled()
    const confirm = wrapper.get('.prompt-bar button:last-child')
    await Promise.all([confirm.trigger('click'), confirm.trigger('click')])
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledTimes(1)
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(wrapper.text()).toContain('Undo reset')
    saveConfigFile.mockResolvedValueOnce(subscribed(base, { revision: 'r2', changes: [] }))
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', base, '/work', 'r1', ['op0', 'op1']]])
    wrapper.unmount()
  })

  it('never adopts a preview that releases another visible pin', async () => {
    const initial = subscribed('{"model":"p/b","delay":9}', {
      changes: [
        { id: 'pin', path: ['model'], kind: 'set', blocked: false },
        { id: 'wait', path: ['delay'], kind: 'set', blocked: false },
      ],
    })
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(initial)
    previewConfigReset.mockResolvedValueOnce(result('{}', ['pin', 'wait']))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset.mock.calls[0]?.[4]).toEqual({ kind: 'items', ids: ['pin'], draft_paths: [] })
    expect(wrapper.text()).toContain('Modified: 2')
    expect(wrapper.text()).not.toContain('Undo reset')
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('clears and restores just the last retry leaf, not its parent', async () => {
    const initial = subscribed('{"retry":{"max_delay":2}}', { changes: [] })
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(initial)
    const delay = () => wrapper.get('input[aria-label="Max retry delay (seconds)"]')
    await delay().setValue('')
    previewConfigReset.mockResolvedValueOnce(result(initial.raw_text, []))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledWith('ref.json', 'r1', '{"retry":{}}', [], {
      kind: 'items',
      ids: [],
      draft_paths: [['retry', 'max_delay']],
    })
    expect((delay().element as HTMLInputElement).value).toBe('2')
    await delay().setValue('')
    saveConfigFile.mockResolvedValueOnce(
      subscribed('{"retry":{}}', {
        revision: 'r2',
        changes: [{ id: 'retry', path: ['retry', 'max_delay'], kind: 'removed', blocked: false }],
      }),
    )
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', '{"retry":{}}', '/work', 'r1', []]])
    wrapper.unmount()
  })

  it('removes reverted pure markers without inferring a conflict candidate from the old E', async () => {
    for (const status of ['ready', 'conflict'] as const) {
      const initial = subscribed('{"model":"p/b","a":1}', { status })
      const { wrapper, previewConfigReset } = await setup(initial)
      await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
      const area = () => wrapper.get('.json-pane textarea')
      await area().setValue('{"model":"p/b","a":2,"extra":true}')
      previewConfigReset.mockResolvedValueOnce({
        ...result('{"model":"p/a","a":2,"extra":true}'),
        changes: [
          { path: ['a'], kind: 'set', blocked: false },
          { path: ['extra'], kind: 'added', blocked: false },
        ],
      })
      await wrapper.get('[role="listitem"] button').trigger('click')
      await flushPromises()
      expect(wrapper.text()).toContain('Modified: 2')
      await area().setValue('{"model":"p/a","a":1}')
      expect(wrapper.text()).toContain(status === 'ready' ? 'Modified: 0' : 'Modified: 1')
      await shortcut('z')
      await shortcut('y')
      expect(wrapper.text()).toContain(status === 'ready' ? 'Modified: 0' : 'Modified: 1')
      wrapper.unmount()
    }
  })

  it('re-masks a revealed API key on preview and undo, even for the same provider', async () => {
    const raw = '{"provider":{"p":{"options":{"apiKey":"synthetic-old"}}}}'
    const initial = subscribed(raw, {
      changes: [{ id: 'pin', path: ['provider', 'p', 'options', 'apiKey'], kind: 'set', blocked: false }],
    })
    const { wrapper, previewConfigReset } = await setup(initial, 'providers')
    const reveal = async (value: string) => {
      await wrapper.get('.card .expand-btn').trigger('click')
      const input = wrapper.get('.secret-field .input')
      expect(input.attributes('type')).toBe('password')
      expect((input.element as HTMLInputElement).value).toBe(value)
      await wrapper.get('.secret-field .toggle').trigger('click')
      expect(input.attributes('type')).toBe('text')
    }
    await reveal('synthetic-old')
    previewConfigReset.mockResolvedValueOnce(result(raw.replace('old', 'new')))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    await reveal('synthetic-new')
    await shortcut('z')
    await reveal('synthetic-old')
    wrapper.unmount()
  })

  it('keeps the Visual edit after an equal reset as a separate reversible step', async () => {
    const initial = subscribed()
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(initial)
    const name = () => wrapper.get('input[placeholder="e.g. Work, Local"]')
    previewConfigReset.mockResolvedValueOnce(result(initial.raw_text))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    await name().setValue('Edited')
    await wrapper
      .findAll('.subscription-bar button')
      .find((btn) => btn.text() === 'Undo reset')!
      .trigger('click')
    await flushPromises()
    expect((name().element as HTMLInputElement).value).toBe('')
    expect(wrapper.text()).toContain('Modified: 0')
    await shortcut('z')
    expect(wrapper.text()).toContain('Modified: 1')
    await shortcut('y')
    await shortcut('y')
    expect((name().element as HTMLInputElement).value).toBe('Edited')
    await shortcut('z')
    await name().setValue('Branch')
    expect(wrapper.text()).not.toContain('Redo reset')
    saveConfigFile.mockImplementationOnce(async (_file, text) =>
      subscribed(text, {
        revision: 'r2',
        changes: [{ id: 'name', path: ['$name'], kind: 'added', blocked: false }],
      }),
    )
    await shortcut('s')
    const branch = expect.stringContaining('Branch')
    expect(saveConfigFile).toHaveBeenCalledWith('ref.json', branch, '/work', 'r1', ['pin'])
    wrapper.unmount()
  })

  it('keeps an ordinary local JSON object writable beyond the preview node budget', async () => {
    const raw = `{"array":[${'0,'.repeat(250_000)}1],"n":1,"n":2}`
    const { wrapper, saveConfigFile } = await setup(makeInfo({ raw_text: raw, parsed: JSON.parse(raw) }))
    await shortcut('s')
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(wrapper.text()).not.toContain('JSON syntax error')
    const draft = raw.replace('"n":2', '"n":3')
    await wrapper.get('.json-pane textarea').setValue(draft)
    await shortcut('s')
    expect(saveConfigFile.mock.calls).toEqual([['ref.json', draft, '/work']])
    wrapper.unmount()
  })

  it('does not reuse a reset target after a pending server rename changes its path', async () => {
    const initial = subscribed('{"mcp":{"old":{"type":"local","command":["uvx"]}}}', {
      changes: [{ id: 'pin', path: ['mcp', 'old', 'command'], kind: 'set', blocked: false }],
    })
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(initial, 'mcp')
    await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.get('.rename-row input').setValue('new')
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(wrapper.get('.card .expand-btn').text()).toContain('new')
    expect(previewConfigReset).not.toHaveBeenCalled()
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('vetoes a backend switch during preview and invalidates on sign-out', async () => {
    const { wrapper, dialogs, previewConfigReset, saveConfigFile } = await setup(subscribed())
    let resolve!: (value: ConfigResetPreview) => void
    previewConfigReset.mockImplementationOnce(() => new Promise((done) => (resolve = done)))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    useConnectionStore().switchBackend({ mode: 'temporary', url: 'ws://example.test/ws' })
    expect(dialogs.current?.kind).toBe('config')
    expect(useConnectionStore().temporaryBackend).toBeUndefined()
    resolve(result('{"model":"late"}'))
    await flushPromises()
    expect(wrapper.text()).toContain('Undo reset')
    useConnectionStore().signOut()
    await flushPromises()
    expect(dialogs.current).toBeUndefined()
    expect(wrapper.find('.subscription-bar').exists()).toBe(false)
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('renders preview tokens only as text, preserves unsafe original and never saves a clean shortcut', async () => {
    const raw = '{"n":9007199254740993,"html":"<b>test</b>"}'
    vi.mocked(highlight).mockImplementationOnce(async (text) => ({
      text,
      tokens: [{ content: text, style: {} }],
    }))
    const { wrapper, saveConfigFile } = await setup(subscribed(raw, { changes: [] }))
    expect(highlight).toHaveBeenCalledWith(expect.stringContaining('\n  "n"'), 'jsonc')
    expect(wrapper.get('.json-pane pre').text()).toContain('9007199254740993')
    expect(wrapper.find('.json-pane pre b').exists()).toBe(false)
    await wrapper.get('.json-pane button').trigger('click')
    await flushPromises()
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(raw)
    await wrapper.findAll('.topbar-right [role="radio"]')[0]!.trigger('click')
    expect(wrapper.text()).toContain('Use JSON')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', metaKey: true }))
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('rejects mismatched highlighting and ignores a highlight finishing on another file', async () => {
    const raw = '{"a":1}'
    const { wrapper } = await setup(makeInfo({ raw_text: raw }))
    const radios = wrapper.findAll('.topbar-right [role="radio"]')
    vi.mocked(highlight).mockImplementationOnce(async (text) => ({ text, tokens: [] }))
    await radios[1]!.trigger('click')
    await flushPromises()
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toBe(raw)
    await radios[0]!.trigger('click')
    let finish!: (value: Highlighted) => void
    vi.mocked(highlight).mockImplementationOnce(() => new Promise((done) => (finish = done)))
    await radios[1]!.trigger('click')
    await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    await flushPromises()
    const text = '{\n  "a": 1\n}'
    finish({ text, tokens: [{ content: text, style: {} }] })
    await flushPromises()
    expect(wrapper.find('.json-pane pre').exists()).toBe(false)
    expect((wrapper.get('.json-pane textarea').element as HTMLTextAreaElement).value).toContain('Personal')
    wrapper.unmount()
  })

  it('subscribes, edits, and unlinks subscriptions via setConfigSubscription', async () => {
    const { wrapper, notices, setConfigSubscription } = await setup()

    // Local profile shows Subscribe button in topbar
    await wrapper.get('button.subscribe-btn').trigger('click')
    await wrapper.get('.sub-editor input[type="url"]').setValue('https://example.com/ref.json')
    await wrapper.get('.sub-editor .sub-name-input').setValue('Remote')

    const afterSubscribe = makeInfo({
      subscription_edits: { revision: 'r1', status: 'ready', changes: [] },
      files: [
        {
          file: 'ref.json',
          active: true,
          exists: true,
          label: 'Work',
          summary: '1 provider',
          modified_at: 1000,
          size: 120,
          is_external: false,
          subscription: {
            name: 'Remote',
            url: 'https://example.com/ref.json',
            auto_update: true,
            interval_minutes: 60,
            update_on_startup: true,
          },
        },
      ],
    })
    setConfigSubscription.mockResolvedValueOnce(afterSubscribe)
    await wrapper
      .findAll('.sub-editor button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(setConfigSubscription).toHaveBeenCalledWith(
      'ref.json',
      {
        name: 'Remote',
        url: 'https://example.com/ref.json',
        auto_update: true,
        interval_minutes: 60,
        update_on_startup: true,
      },
      '/work',
    )
    expect(wrapper.find('.subscription-bar').exists()).toBe(true)
    expect(notices.notices.map((n) => n.text)).toContain('Subscription updated')

    // Edit existing subscription to manual mode
    notices.clear()
    await wrapper
      .findAll('.sub-actions button')
      .find((b) => b.text() === 'Edit')!
      .trigger('click')
    await wrapper.get('.sub-editor button[aria-label="Auto-update"]').trigger('click')
    expect(wrapper.find('.sub-editor .interval-presets').exists()).toBe(false)

    const afterManual = makeInfo({
      subscription_edits: { revision: 'r2', status: 'ready', changes: [] },
      files: [
        {
          ...afterSubscribe.files[0]!,
          subscription: {
            ...afterSubscribe.files[0]!.subscription!,
            auto_update: false,
          },
        },
      ],
    })
    setConfigSubscription.mockResolvedValueOnce(afterManual)
    await wrapper
      .findAll('.sub-editor button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(setConfigSubscription.mock.calls[1]?.[3]).toBe('r1')
    expect(wrapper.get('.sub-pill').text()).toBe('Manual')

    // Unlink calls setConfigSubscription(file, null) and respects dirty guard
    notices.clear()
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('DirtyEdit')
    await wrapper
      .findAll('.sub-actions button')
      .find((b) => b.text() === 'Unlink')!
      .trigger('click')
    expect(setConfigSubscription).toHaveBeenCalledTimes(2)
    expect(wrapper.text()).toContain('Unsaved changes')

    setConfigSubscription.mockResolvedValueOnce(makeInfo())
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Discard')!
      .trigger('click')
    await flushPromises()

    expect(setConfigSubscription).toHaveBeenLastCalledWith('ref.json', null, '/work', 'r2')
    expect(wrapper.find('.subscription-bar').exists()).toBe(false)
    expect(notices.notices.map((n) => n.text)).toEqual([
      'Detached from remote subscription — local file kept',
    ])
    wrapper.unmount()
  })

  it.each(['missing', 'existing', 'still bound', 'missing metadata', 'duplicate active'])(
    'checks active fallback after unlink: %s',
    async (scenario) => {
      const initial = subscribed('{}', { revision: 'team-r1', status: 'drift', changes: [] })
      const team = { ...initial.files[0]!, file: 'team.json', active: false, exists: scenario === 'existing' }
      initial.files = [makeInfo().files[0]!, team]
      initial.selected_file = team.file
      const { wrapper, notices, setConfigSubscription, getConfigFiles } = await setup(initial)
      const active = subscribed()
      if (scenario === 'still bound') active.files.push(team)
      if (scenario === 'missing metadata') delete active.subscription_edits
      if (scenario === 'duplicate active') active.files[1]!.active = true
      setConfigSubscription.mockResolvedValueOnce(active)
      await wrapper.get('.sub-actions button.danger').trigger('click')
      await flushPromises()
      expect(setConfigSubscription.mock.calls).toEqual([['team.json', null, '/work', 'team-r1']])
      expect(getConfigFiles).toHaveBeenCalledTimes(1)
      if (scenario === 'missing') {
        expect(wrapper.get('.file-path').text()).toContain('/ref.json')
        expect(wrapper.text()).toContain('Modified: 1')
        expect(notices.notices).toHaveLength(1)
      } else {
        expect(wrapper.get('.file-path').text()).toContain('/team.json')
        expect(notices.notices).toEqual([])
        expect(wrapper.text()).toContain('Copy your draft')
      }
      wrapper.unmount()
    },
  )

  it('routes Reload differently for active vs non-active subscribed profiles', async () => {
    const subEntry = {
      file: 'team.json',
      active: false,
      exists: true,
      label: 'Team',
      summary: '1 provider',
      modified_at: 900,
      size: 120,
      is_external: false,
      subscription: {
        name: 'Team',
        url: 'https://example.com/team.json',
        auto_update: true,
        interval_minutes: 60,
        update_on_startup: true,
      },
    }
    const activeSubInfo = makeInfo({
      subscription_edits: { revision: 'r1', status: 'ready', changes: [] },
      selected_file: 'ref.json',
      files: [
        {
          file: 'ref.json',
          active: true,
          exists: true,
          label: 'Work',
          summary: '1 provider',
          modified_at: 1000,
          size: 120,
          is_external: false,
          subscription: {
            name: 'Work',
            url: 'https://example.com/work.json',
            auto_update: true,
            interval_minutes: 60,
            update_on_startup: true,
          },
        },
        subEntry,
      ],
    })
    const { wrapper, notices, getConfigFiles, refreshConfigSubscription, reloadConfig } =
      await setup(activeSubInfo)

    // Active subscribed profile calls reloadConfig + getConfigFiles
    await wrapper.get('button[aria-label="Reload and apply active configuration"]').trigger('click')
    await flushPromises()
    expect(reloadConfig).toHaveBeenCalledWith('/work')
    expect(refreshConfigSubscription).not.toHaveBeenCalled()
    expect(getConfigFiles).toHaveBeenLastCalledWith('ref.json', '/work')

    // Switch to non-active subscribed profile -> Reload calls refreshConfigSubscription only
    getConfigFiles.mockResolvedValueOnce({
      ...activeSubInfo,
      selected_file: 'team.json',
      raw_text: '{\n  "$name": "Team"\n}\n',
      parsed: { $name: 'Team' },
    })
    const select = wrapper.get('select.profile-select')
    ;(select.element as HTMLSelectElement).value = 'team.json'
    await select.trigger('change')
    await flushPromises()

    notices.clear()
    reloadConfig.mockClear()
    refreshConfigSubscription.mockResolvedValueOnce({
      ...activeSubInfo,
      selected_file: 'team.json',
      raw_text: '{\n  "$name": "Team Updated"\n}\n',
      parsed: { $name: 'Team Updated' },
    })
    await wrapper.get('button[aria-label="Refresh remote subscription"]').trigger('click')
    await flushPromises()

    expect(reloadConfig).not.toHaveBeenCalled()
    expect(refreshConfigSubscription).toHaveBeenCalledWith('team.json', '/work')
    expect(notices.notices.map((n) => n.text)).toEqual(['Refreshed subscription team.json'])
    expect((wrapper.get('input[placeholder="e.g. Work, Local"]').element as HTMLInputElement).value).toBe(
      'Team Updated',
    )
    wrapper.unmount()
  })

  it('shows reference-only removal prompt for external profiles', async () => {
    const externalPath = '/shared/team.json'
    const externalInfo = makeInfo({
      selected_file: externalPath,
      files: [
        {
          file: 'ref.json',
          active: true,
          exists: true,
          label: 'Work',
          summary: '1 provider',
          modified_at: 1000,
          size: 120,
          is_external: false,
        },
        {
          file: externalPath,
          active: false,
          exists: true,
          label: 'Shared Team',
          summary: '1 provider',
          modified_at: 900,
          size: 120,
          is_external: true,
        },
      ],
    })
    const { wrapper, notices, deleteConfigFile } = await setup(externalInfo)

    expect(wrapper.get('.file-path').text()).toBe(externalPath)
    await wrapper.find('button[title="Remove"]').trigger('click')
    expect(wrapper.get('.prompt-bar').text()).toContain('Only its entry in profiles.json is removed')
    expect(wrapper.get('.prompt-bar').text()).toContain('the source file on disk is kept')

    const removeBtn = wrapper.findAll('.prompt-bar button').find((b) => b.text() === 'Remove')!
    expect(removeBtn.exists()).toBe(true)

    deleteConfigFile.mockResolvedValueOnce(makeInfo())
    await removeBtn.trigger('click')
    await flushPromises()

    expect(deleteConfigFile).toHaveBeenCalledWith(externalPath, '/work')
    expect(notices.notices.map((n) => n.text)).toEqual([`Removed reference to ${externalPath}`])
    wrapper.unmount()
  })
})
