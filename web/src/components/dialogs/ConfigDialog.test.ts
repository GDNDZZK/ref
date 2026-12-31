import { isDeepStrictEqual } from 'node:util'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, disposePinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest'
import { readConfig } from '../../config/configPreview.ts'
import { parseJsonc } from '../../config/jsonc.ts'
import { coversUnpickedChild, nextKnownPaths, reviewPreview } from '../../config/subscriptionEdits.ts'
import { highlight, type Highlighted } from '../../highlight/highlighter.ts'
import { createAppI18n, translate } from '../../i18n/index.ts'
import { RefConnection, RefError, RefResponseError } from '../../net/connection.ts'
import { PROTOCOL_VERSION } from '../../proto/generated'
import type {
  ConfigChange,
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
    const saveConfigFile = vi
      .spyOn(connection, 'saveConfigFile')
      .mockImplementation(async (file, content) => {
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

  // Drive the real store/API, including response provenance and the pre-send access gate.
  function startSaveWire() {
    const sockets: SaveSocket[] = []
    const sent: Record<string, unknown>[] = []
    const seen = new Set<number>()
    class SaveSocket {
      onopen?: () => void
      onmessage?: (event: { data: string }) => void
      onclose?: (event: { code: number; reason: string }) => void

      constructor() {
        sockets.push(this)
      }

      send(raw: string): void {
        sent.push(JSON.parse(raw) as Record<string, unknown>)
      }

      close(): void {
        this.onclose?.({ code: 1000, reason: 'closed' })
      }
    }

    vi.stubGlobal('WebSocket', SaveSocket)
    const connection = useConnectionStore()
    connection.start('ws://direct/ws', '/work', { direct: true })
    const socket = sockets[0]!
    socket.onopen!()

    function idle(): void {
      expect(sockets.length).toBe(1)
      expect(connection.state).toBe('open')
      expect(sent.length).toBe(0)
    }

    async function replyStep(expected: Record<string, unknown>, response: object): Promise<void> {
      expect(sent.length).toBe(1)
      const { id, ...request } = sent.shift()!
      if (typeof id !== 'number' || !Number.isSafeInteger(id) || id < 1 || seen.has(id)) {
        throw new Error('invalid request id')
      }
      seen.add(id)
      if (expected['op'] === 'hello') {
        expect(request['op']).toBe('hello')
        expect(request['version']).toBe(PROTOCOL_VERSION)
      } else expect(isDeepStrictEqual(request, expected)).toBe(true)
      socket.onmessage!({ data: JSON.stringify({ kind: 'response', id, ...response }) })
      await flushPromises()
    }

    async function reply(expected: Record<string, unknown>, response: object): Promise<void> {
      await replyStep(expected, response)
      idle()
    }

    async function replayLast(response: object): Promise<void> {
      const id = [...seen].at(-1)
      if (id === undefined) throw new Error('no settled request')
      socket.onmessage!({ data: JSON.stringify({ kind: 'response', id, ...response }) })
      await flushPromises()
      idle()
    }
    return { connection, idle, reply, replyStep, replayLast }
  }

  const refusals = [
    { code: undefined, locked: false, reason: 'rejected' },
    { code: null, locked: false, reason: 'rejected' },
    { code: 'config_conflict', locked: false, reason: 'config_conflict' },
    { code: 'config_trust_required', locked: false, reason: 'config_trust_required' },
    { code: 'invalid_reset', locked: false, reason: 'invalid_reset' },
    { code: 'config_stale', locked: true, reason: 'config_stale' },
    { code: 'config_commit_unknown', locked: true, reason: 'config_commit_unknown' },
    { code: 'config_unavailable', locked: true, reason: 'config_unavailable' },
    { code: 'sensitive-future', locked: true, reason: 'config_commit_unknown' },
    { code: 'attachment_missing', locked: true, reason: 'config_commit_unknown' },
    { code: '  ', locked: true, reason: 'config_commit_unknown' },
    { code: '', locked: true, reason: 'config_commit_unknown' }, // malformed, not codeless
    { code: 'config_unavailable', locked: true, reason: 'config_unavailable', denied: true },
  ]
  it.each(refusals.flatMap((row) => [true, false].map((local) => ({ ...row, local }))))(
    'save refusal gate uses provenance and code %#',
    async ({ local, code, locked, reason, denied }) => {
      const i18n = createAppI18n(['en'])
      const { connection, reply, idle } = startSaveWire()
      const notices = useNoticesStore()
      const dialogs = useDialogsStore()
      const base = '{"model":"p/a"}'
      const draft = '{"model":"p/a","small_model":"p/b"}'
      const corrected = draft.replace('p/b', 'p/c')
      const file = 'ref.json'
      const read = { op: 'get_config_files' }
      const write = (content: string, fresh: boolean) => ({
        op: 'save_config_file',
        file,
        content,
        ...(local ? {} : { expected_revision: fresh ? 'r2' : 'r1' }),
        release_ids: local || fresh ? [] : ['pin'],
      })
      const snapshot = (raw: string, revision: string) => {
        const info = local
          ? makeInfo({ raw_text: raw, parsed: JSON.parse(raw) })
          : subscribed(raw, revision === 'r1' ? {} : { revision, changes: [] })
        return { ok: true, result: { ...info, warnings: [] } }
      }
      let unmount: (() => void) | undefined
      try {
        await reply(
          { op: 'hello' },
          {
            ok: true,
            result: { server_version: 'test', protocol: PROTOCOL_VERSION, cwd: '/work' },
          },
        )
        const hello = connection.hello
        dialogs.open({ kind: 'config' })
        const wrapper = mount(ConfigDialog, { attachTo: document.body, global: { plugins: [pinia, i18n] } })
        unmount = () => wrapper.unmount()
        await reply(read, snapshot(base, 'r1'))
        await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
        const area = () => wrapper.get('.json-pane textarea')
        const input = () => area().element as HTMLTextAreaElement
        const save = () => wrapper.get('.footer-actions button:last-child')
        const saveDisabled = () => save().attributes('disabled') !== undefined
        const discard = () => wrapper.get('.footer-actions button:first-child').trigger('click')
        const reload = () => wrapper.get('button[aria-label="Reload profile from disk"]').trigger('click')
        const dirty = () => wrapper.findAll('.footer-actions button').length === 2
        const selected = () => (wrapper.get('select.profile-select').element as HTMLSelectElement).value
        if (!local) {
          const preview = {
            op: 'preview_config_reset',
            file,
            content: base,
            expected_revision: 'r1',
            release_ids: [],
            target: { kind: 'items', ids: ['pin'], draft_paths: [] },
          }
          const reset = async () => {
            await wrapper.get('[role="listitem"] button').trigger('click')
            await flushPromises()
          }
          if (code === 'config_unavailable' && !denied) {
            await reset()
            await reply(preview, { ok: false, code, error: 'sensitive-data' })
            expect(wrapper.text().includes('sensitive-data')).toBe(false)
          }
          await reset()
          await reply(preview, { ok: true, result: result(base) })
          expect(dirty() && wrapper.text().includes('Undo reset')).toBe(true)
        }
        await area().setValue(draft)
        expect(saveDisabled()).toBe(false)
        await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
        // Only the access check changes; restore it before probing the editor's own gate.
        const access = denied
          ? vi.spyOn(RefConnection.prototype, 'readonly', 'get').mockReturnValue(true)
          : undefined
        try {
          await wrapper.get('.prompt-bar button:last-child').trigger('click')
          await flushPromises()
          if (access) {
            expect(access).toHaveBeenCalledOnce()
            idle()
          } else await reply(write(draft, false), { ok: false, code, error: 'sensitive-data' })
        } finally {
          access?.mockRestore()
        }
        const message = i18n.global.t(`config.editor.subscription.${reason}`)
        expect(wrapper.get('.banner.error > span:last-child').text() === message).toBe(true)
        expect(/sensitive-|attachment_missing/.test(wrapper.text())).toBe(false)
        expect(wrapper.find('.prompt-bar').exists()).toBe(false)
        expect(selected() === file && connection.hello === hello).toBe(true)
        expect(input().value === draft && !input().disabled && dirty()).toBe(true)
        expect(notices.notices.length).toBe(0)
        if (locked) {
          await shortcut('s')
          idle()
        }
        expect(saveDisabled()).toBe(locked)
        if (!local) {
          // Undo the text edit, then the equal-value release; replay both without another request.
          await shortcut('z')
          expect(input().value === base && dirty()).toBe(true)
          expect(wrapper.findAll('[role="listitem"]').length).toBe(0)
          await shortcut('z')
          expect(dirty()).toBe(false)
          expect(wrapper.findAll('[role="listitem"]').length).toBe(1)
          await shortcut('y')
          expect(dirty()).toBe(true)
          await shortcut('y')
          expect(input().value === draft).toBe(true)
          expect(saveDisabled()).toBe(locked)
          idle()
        }
        if (locked) {
          // Discard and even a failed fresh read must leave the gate closed on an edited draft.
          for (const failedRead of [false, true]) {
            await discard()
            expect(!dirty() && input().value === base).toBe(true)
            idle()
            if (failedRead) {
              await reload()
              await reply(read, { ok: false, error: 'sensitive-data' })
              expect(wrapper.text().includes('sensitive-data')).toBe(false)
            }
            await area().setValue(draft)
            await shortcut('s')
            idle()
            expect(dirty() && saveDisabled()).toBe(true)
          }
          await discard()
          await reload()
          await reply(read, snapshot(base, 'r2'))
        }
        await area().setValue(corrected)
        expect(saveDisabled()).toBe(false)
        expect(notices.notices.length).toBe(0)
        await shortcut('s')
        await reply(write(corrected, locked), snapshot(corrected, 'r3'))
        expect(!dirty() && selected() === file && dialogs.current?.kind === 'config').toBe(true)
        expect(notices.notices.length).toBe(1)
        expect(notices.notices[0]?.level).toBe('info')
        expect(notices.notices[0]?.text === 'Saved ref.json — click Reload to apply').toBe(true)
        expect(notices.notices[0]?.repeats).toBe(0)
      } finally {
        unmount?.()
        connection.stop()
        notices.clear()
        disposePinia(pinia)
      }
    },
  )

  const readRows = (names: string[]) =>
    names.flatMap((name) => [true, false].map((local): [string, boolean] => [name, local]))

  async function checkReadGate(
    local: boolean,
    invalid: (info: ConfigFilesInfo) => object,
    named = false,
  ): Promise<void> {
    const i18n = createAppI18n(['en'])
    const { connection, idle, reply, replayLast } = startSaveWire()
    const dialogs = useDialogsStore()
    const notices = useNoticesStore()
    const file = 'ref.json'
    const read = { op: 'get_config_files' }
    const a = '{"model":"p/a"}'
    const b = '{"model":"p/b"}'
    const d = '{"model":"p/a","small_model":"p/d"}'
    const c = '{"model":"p/b","small_model":"p/c"}'
    const snapshot = (raw: string, revision: string): ConfigFilesInfo => {
      const info = local
        ? makeInfo({ raw_text: raw, parsed: JSON.parse(raw) })
        : subscribed(raw, revision === 'r1' ? {} : { revision, changes: [] })
      return { ...info, warnings: [] }
    }
    let unmount: (() => void) | undefined
    try {
      await reply(
        { op: 'hello' },
        {
          ok: true,
          result: { server_version: 'test', protocol: PROTOCOL_VERSION, cwd: '/work' },
        },
      )
      dialogs.open({ kind: 'config' })
      const wrapper = mount(ConfigDialog, { attachTo: document.body, global: { plugins: [pinia, i18n] } })
      unmount = () => wrapper.unmount()
      await reply(read, { ok: true, result: snapshot(a, 'r1') })
      await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
      const area = () => wrapper.get('.json-pane textarea')
      const value = () => (area().element as HTMLTextAreaElement).value
      const selected = () => (wrapper.get('select.profile-select').element as HTMLSelectElement).value
      const disabled = () =>
        wrapper.get('.footer-actions button:last-child').attributes('disabled') !== undefined
      const dirty = () => wrapper.findAll('.footer-actions button').length === 2
      const discard = () => wrapper.get('.footer-actions button:first-child').trigger('click')
      const reload = () =>
        wrapper.get(`button[aria-label="${i18n.global.t('config.editor.reloadFile')}"]`).trigger('click')
      if (!local) {
        await wrapper.get('[role="listitem"] button').trigger('click')
        await flushPromises()
        await reply(
          {
            op: 'preview_config_reset',
            file,
            content: a,
            expected_revision: 'r1',
            release_ids: [],
            target: { kind: 'items', ids: ['pin'], draft_paths: [] },
          },
          { ok: true, result: result(a) },
        )
      }
      await area().setValue(d)
      await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
      await wrapper.get('.prompt-bar button:last-child').trigger('click')
      await flushPromises()
      await reply(
        {
          op: 'save_config_file',
          file,
          content: d,
          release_ids: local ? [] : ['pin'],
          ...(local ? {} : { expected_revision: 'r1' }),
        },
        { ok: false, code: 'config_unavailable' },
      )
      expect(dirty() && disabled() && value() === d).toBe(true)
      await shortcut('s')
      idle()
      if (!local) {
        await shortcut('z')
        expect(value() === a && dirty()).toBe(true)
        await shortcut('y')
        expect(value() === d).toBe(true)
      }
      await discard()
      expect(!dirty() && value() === a).toBe(true)
      if (!local) expect(wrapper.findAll('[role="listitem"]').length).toBe(1)
      idle()
      const target = named ? 'ref.json.1.bak' : file
      const request = named ? { ...read, file: target } : read
      const retry = () => (named ? wrapper.get('select.profile-select').setValue(target) : reload())
      const next = (raw: string, revision: string) =>
        named
          ? makeInfo({ selected_file: target, raw_text: raw, parsed: JSON.parse(raw), warnings: [] })
          : snapshot(raw, revision)
      await retry()
      const fresh = next(b, 'r2')
      await reply(request, invalid({ ...fresh, warnings: ['read-marker'] }))
      expect(!dirty() && selected() === file && value() === a).toBe(true)
      expect(wrapper.find('.banner.error').exists() && !wrapper.text().includes('read-marker')).toBe(true)
      expect(notices.notices.length).toBe(0)
      await replayLast({ ok: true, result: fresh })
      expect(value() === a && notices.notices.length === 1).toBe(true)
      expect(notices.notices[0]?.text === 'Ignored an unrecognized server message.').toBe(true)
      notices.clear()
      await area().setValue(c)
      await shortcut('s')
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', metaKey: true }))
      await flushPromises()
      expect(dirty() && disabled()).toBe(true)
      idle()
      await discard()
      await retry()
      await reply(request, { ok: true, result: fresh })
      await shortcut('z')
      expect(!dirty() && value() === b).toBe(true)
      await area().setValue(c)
      expect(disabled()).toBe(false)
      await shortcut('s')
      await reply(
        {
          op: 'save_config_file',
          file: target,
          content: c,
          release_ids: [],
          ...(local || named ? {} : { expected_revision: 'r2' }),
        },
        { ok: true, result: next(c, 'r3') },
      )
      expect(!dirty() && selected() === target && dialogs.current?.kind === 'config').toBe(true)
      expect(notices.notices.length === 1 && notices.notices[0]?.level === 'info').toBe(true)
    } finally {
      unmount?.()
      connection.stop()
      notices.clear()
      disposePinia(pinia)
    }
  }

  it.each(readRows(['error', 'code', 'emptyError', 'emptyCode']))(
    'only a valid fresh read releases the save gate #%#',
    async (scenario: string, local: boolean): Promise<void> => {
      const key = scenario.toLowerCase().endsWith('error') ? 'error' : 'code'
      await checkReadGate(local, (result) => ({
        ok: true,
        result,
        [key]: scenario.startsWith('empty') ? '' : 'read-marker',
      }))
    },
  )

  it.each(readRows(['array', 'inactive', 'missing', 'duplicate', 'named']))(
    'invalidReadKeepsGate #%#',
    async (scenario: string, local: boolean): Promise<void> => {
      await checkReadGate(
        local,
        (result) => {
          if (scenario === 'array') return { ok: true, result: { ...result, parsed: [] } }
          if (scenario === 'named') return { ok: true, result, error: 'read-marker' }
          if (scenario === 'inactive')
            result.files = result.files.map((row) => ({ ...row, active: !row.active }))
          if (scenario === 'missing') result.files = result.files.slice(1)
          if (scenario === 'duplicate') result.files = [...result.files, result.files[0]!]
          return { ok: true, result }
        },
        scenario === 'named',
      )
    },
  )

  async function openReadWire(initial: ConfigFilesInfo, locale = 'en') {
    const i18n = createAppI18n([locale])
    const wire = startSaveWire()
    const notices = useNoticesStore()
    let unmount: (() => void) | undefined
    onTestFinished(() => {
      unmount?.()
      wire.connection.stop()
      notices.clear()
      disposePinia(pinia)
    })
    await wire.reply(
      { op: 'hello' },
      {
        ok: true,
        result: { server_version: 'test', protocol: PROTOCOL_VERSION, cwd: '/work' },
      },
    )
    useDialogsStore().open({ kind: 'config' })
    const wrapper = mount(ConfigDialog, { attachTo: document.body, global: { plugins: [pinia, i18n] } })
    unmount = () => wrapper.unmount()
    await wire.reply({ op: 'get_config_files' }, { ok: true, result: initial })
    if (!wrapper.find('.json-pane textarea').exists()) {
      await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    }
    const area = () => wrapper.get('.json-pane textarea')
    const selected = () => (wrapper.get('select.profile-select').element as HTMLSelectElement).value
    const value = () => (area().element as HTMLTextAreaElement).value
    const disabled = () =>
      wrapper.get('.footer-actions button:last-child').attributes('disabled') !== undefined
    const choose = (file: string) => wrapper.get('select.profile-select').setValue(file)
    const reload = (label = 'reloadFile') =>
      wrapper.get(`button[aria-label="${i18n.global.t(`config.editor.${label}`)}"]`).trigger('click')
    const dispose = () => {
      unmount?.()
      unmount = undefined
    }
    return { ...wire, notices, wrapper, i18n, area, value, selected, disabled, choose, reload, dispose }
  }

  it.each(['environment', 'wrong', 'unmount', 'hello'])(
    'named read checks selection and owner before replacing the draft #%#',
    async (scenario: string): Promise<void> => {
      const initial = makeInfo({ warnings: [] })
      const w = await openReadWire(initial)
      const file = 'ref.json.1.bak'
      await w.choose(file)
      const result = makeInfo({
        selected_file: scenario === 'wrong' ? initial.selected_file : file,
        raw_text: '{}',
        parsed: {},
        warnings: ['read-marker'],
      })
      if (scenario === 'unmount') w.dispose()
      if (scenario === 'hello') w.connection.hello = { ...w.connection.hello!, server_version: 'other' }
      await w.reply(
        { op: 'get_config_files', file },
        {
          ok: true,
          result: scenario === 'environment' ? { ...result, env_status: { key: 1 } } : result,
        },
      )
      expect(w.notices.notices.length).toBe(0)
      if (scenario === 'unmount') return
      expect(w.value() === initial.raw_text && w.selected() === initial.selected_file).toBe(true)
      expect(w.wrapper.text().includes('read-marker')).toBe(false)
      await w.area().setValue('{"x":1}')
      expect(w.disabled()).toBe(scenario !== 'environment')
      w.idle()
    },
  )

  it.each(['N0', 'N1', 'N2', 'N3', 'N4', 'N5', 'N6'])(
    'named selection precedes broken rows #%#',
    async (scenario: string): Promise<void> => {
      const fallback = scenario === 'N6'
      const file = 'ref.json'
      const target = 'ref.json.1.bak'
      const snapshot = (model: string, selected: string = file): ConfigFilesInfo => {
        const raw = JSON.stringify({ model })
        const info = fallback
          ? subscribed(raw, { changes: [] })
          : makeInfo({ raw_text: raw, parsed: JSON.parse(raw) })
        info.files[0]!.summary = `snapshot-${model}`
        return {
          ...info,
          selected_file: selected,
          warnings: [],
          env_status: { key: true },
          has_jsonc_override: false,
          env_config_override: null,
        }
      }
      const a = snapshot('p/a')
      const w = await openReadWire(a, scenario === 'N1' ? 'zh-CN' : 'en')
      const hello = w.connection.hello
      const t = w.i18n.global.t
      const buttons = () => w.wrapper.findAll('.footer-actions button').length
      const errors = () => w.wrapper.findAll('.banner.error[role="alert"] > span:last-child')
      const checkBase = (base: ConfigFilesInfo, busy = false) => {
        expect(w.selected() === file && w.value() === base.raw_text).toBe(true)
        const options = w.wrapper.findAll('select.profile-select option')
        expect(options.length).toBe(base.files.length)
        base.files.forEach((row, index) => {
          const option = options[index]!
          expect(option.attributes('value') === row.file && option.text().includes(row.summary)).toBe(true)
        })
        expect((w.area().element as HTMLTextAreaElement).disabled).toBe(busy)
        expect(w.connection.hello === hello && buttons() === 1).toBe(true)
        expect(w.wrapper.find('.prompt-bar, .banner.warn').exists()).toBe(false)
        expect(/named-marker-|snapshot-p\/b/.test(w.wrapper.text())).toBe(false)
        expect(w.notices.notices.length).toBe(0)
      }
      checkBase(a)
      if (fallback) {
        const read = { op: 'get_config_files', file }
        await w.reload('reload')
        await w.replyStep(
          { op: 'reload_config' },
          {
            ok: true,
            result: { config: { agents: [], models: [], commands: [], mcp: [], warnings: [] }, warnings: [] },
          },
        )
        checkBase(a, true)
        await w.replyStep(read, { ok: false, result: null, error: 'named-marker-first' })
        checkBase(a, true)
        await w.reply(read, { ok: true, result: {} })
      } else {
        const b = snapshot('p/b', target)
        const wrong = { ...b, selected_file: file }
        const replies: Record<string, object> = {
          N0: { ok: true, result: {} },
          N1: { ok: true, result: { ...wrong, files: {} } },
          N2: { ok: true, result: { ...wrong, files: [null] } },
          N3: { ok: true, result: { ...b, files: {} } },
          N4: { ok: true, result: { ...b, env_status: { key: 1 } } },
          N5: { ok: true, result: wrong, error: 'named-marker-mixed' },
        }
        await w.choose(target)
        checkBase(a, true)
        await w.reply({ op: 'get_config_files', file: target }, replies[scenario]!)
      }
      checkBase(a)
      const locked = ['N0', 'N1', 'N2', 'N6'].includes(scenario)
      const key = `config.editor.subscription.${locked ? 'config_stale' : 'failed'}`
      const banners = errors()
      const correctMessage =
        banners.length === 1 &&
        t(key) !== key &&
        banners[0]!.text() === t(key) &&
        !w.wrapper.text().includes(t('config.editor.subscription.config_commit_unknown'))
      const edit = async (content: string) => {
        await w.area().setValue(content)
        expect(buttons() === 2 && w.value() === content).toBe(true)
        w.idle()
        return w.disabled()
      }
      let saved = snapshot('p/d')
      let disabled = await edit(saved.raw_text)
      if (locked) {
        await shortcut('s')
        w.idle()
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', metaKey: true }))
        await flushPromises()
        w.idle()
        expect(disabled && w.disabled() && buttons() === 2 && w.value() === saved.raw_text).toBe(true)
        expect(w.selected() === file && w.notices.notices.length === 0).toBe(true)
        expect(correctMessage).toBe(true)
        if (scenario !== 'N1') return

        await w.wrapper.get('.footer-actions button:first-child').trigger('click')
        w.idle()
        checkBase(a)
        const c = snapshot('p/c')
        await w.reload()
        await w.reply({ op: 'get_config_files' }, { ok: true, result: c })
        checkBase(c)
        expect(errors().length).toBe(0)
        saved = snapshot('p/e')
        disabled = await edit(saved.raw_text)
      } else expect(correctMessage).toBe(true)

      expect(disabled).toBe(false)
      expect(w.notices.notices.length).toBe(0)
      await shortcut('s')
      await w.reply(
        {
          op: 'save_config_file',
          file,
          content: saved.raw_text,
          release_ids: [],
        },
        { ok: true, result: saved },
      )
      expect(buttons() === 1 && w.selected() === file && w.value() === saved.raw_text).toBe(true)
      expect(useDialogsStore().current?.kind === 'config' && errors().length === 0).toBe(true)
      expect(w.notices.notices.length).toBe(1)
      const notice = w.notices.notices[0]!
      expect(notice.level === 'info' && notice.repeats === 0).toBe(true)
      expect(notice.text === t('config.editor.saved', { file })).toBe(true)
    },
  )

  it.each(['legacy', 'damaged', 'repair', 'missing'])(
    'Get preserves repair and subscription restrictions #%#',
    async (scenario: string): Promise<void> => {
      let initial: ConfigFilesInfo
      if (scenario === 'repair') initial = makeInfo({ raw_text: '{', parsed: null, parse_error: 'syntax' })
      else if (scenario === 'missing') initial = makeInfo()
      else initial = subscribed()
      if (scenario === 'legacy') delete initial.subscription_edits
      if (scenario === 'damaged') initial.subscription_edits!.status = 'damaged'
      if (scenario === 'missing') initial.files[0]!.exists = false
      const w = await openReadWire(initial)
      expect(w.value() === initial.raw_text).toBe(true)
      if (scenario !== 'missing') await w.area().setValue('{}')
      const restricted = scenario === 'legacy' || scenario === 'damaged'
      expect(w.disabled()).toBe(restricted)
      if (restricted) await shortcut('s')
      w.idle()
    },
  )

  it.each([
    ['en', false],
    ['en', true],
    ['zh-CN', false],
    ['zh-CN', true],
  ] as ['en' | 'zh-CN', boolean][])(
    'Get never claims a Save #%#',
    async (locale: 'en' | 'zh-CN', locked: boolean): Promise<void> => {
      const initial = makeInfo({ warnings: [], raw_text: '{}', parsed: {} })
      const w = await openReadWire(initial, locale)
      const file = 'ref.json.1.bak'
      const content = '{"x":1}'
      if (locked) {
        await w.area().setValue(content)
        await shortcut('s')
        await w.reply(
          { op: 'save_config_file', file: 'ref.json', content, release_ids: [] },
          {
            ok: false,
            code: 'config_unavailable',
          },
        )
        expect(w.disabled()).toBe(true)
        await w.wrapper.get('.footer-actions button:first-child').trigger('click')
        w.idle()
        await w.reload()
      } else await w.choose(file)
      await w.reply(
        { op: 'get_config_files', ...(locked ? {} : { file }) },
        {
          ok: false,
          code: 'config_commit_unknown',
          error: 'read-marker',
        },
      )
      const t = w.i18n.global.t
      expect(
        w.wrapper.get('.banner.error > span:last-child').text() === t('config.editor.subscription.failed'),
      ).toBe(true)
      expect(w.wrapper.text().includes(t('config.editor.subscription.config_commit_unknown'))).toBe(false)
      expect(!w.wrapper.text().includes('read-marker') && w.notices.notices.length === 0).toBe(true)
      expect(w.value() === initial.raw_text && w.selected() === initial.selected_file).toBe(true)
      await w.area().setValue(content)
      expect(w.disabled()).toBe(locked)
      if (locked) await shortcut('s')
      w.idle()
    },
  )

  it.each(['mixed', 'fallback', 'fallback-error', 'subscription', 'second-error'])(
    'reload fallback owns a distinct Get #%#',
    async (scenario: string): Promise<void> => {
      const sub = scenario === 'subscription' || scenario === 'second-error'
      const initial = sub ? subscribed() : makeInfo()
      const w = await openReadWire({ ...initial, warnings: [] })
      const file = sub ? 'ref.json' : 'ref.json.1.bak'
      const read = { op: 'get_config_files', file }
      const rejected = { ok: false, code: 'config_commit_unknown', error: 'read-marker' }
      if (sub) {
        await w.reload('reload')
        await w.replyStep(
          { op: 'reload_config' },
          {
            ok: true,
            result: { config: { agents: [], models: [], commands: [], mcp: [], warnings: [] }, warnings: [] },
          },
        )
      } else {
        await w.choose(file)
        await w.reply(read, { ok: true, result: makeInfo({ selected_file: file, warnings: [] }) })
        await w.reload()
      }
      const previous = w.value()
      const missing = { ok: false, code: 'not_found', error: 'read-marker' }
      if (scenario === 'mixed') {
        await w.reply(read, { ...missing, result: initial })
      } else {
        await w.replyStep(read, sub ? rejected : missing)
        expect(w.value() === previous && w.notices.notices.length === 0).toBe(true)
        const result = sub
          ? subscribed('{}', { revision: 'r2', changes: [] })
          : makeInfo({ raw_text: '{}', parsed: {} })
        await w.reply(
          sub ? read : { op: 'get_config_files' },
          scenario.endsWith('error') ? rejected : { ok: true, result: { ...result, warnings: [] } },
        )
      }
      const success = scenario === 'fallback'
      expect(w.value() === (success || scenario === 'subscription' ? '{}' : previous)).toBe(true)
      expect(w.selected() === (success ? 'ref.json' : file)).toBe(true)
      expect(w.notices.notices.length).toBe(success ? 1 : 0)
      if (!success) {
        const failed = w.i18n.global.t('config.editor.subscription.failed')
        expect(w.wrapper.get('.banner.error > span:last-child').text() === failed).toBe(true)
        await w.area().setValue('{"model":"p/c"}')
        expect(w.disabled()).toBe(false)
      }
      w.idle()
    },
  )

  it.each(['D0', 'D1', 'D2', 'D3', 'D4', 'D5', 'D6', 'D7', 'D8', 'D9', 'D10'])(
    'subscription fallback keeps the first locking error #%#',
    async (scenario: string): Promise<void> => {
      const refresh = ['D8', 'D9', 'D10'].includes(scenario)
      const active = 'ref.json'
      const file = refresh ? 'team.json' : active
      const read = { op: 'get_config_files', file }
      const snapshot = (model: string, revision: string, selected: string = active): ConfigFilesInfo => {
        const info = subscribed(JSON.stringify({ model }), { revision, changes: [] })
        if (refresh) {
          info.files.push({
            ...info.files[0]!,
            file: 'team.json',
            active: false,
            label: 'Team',
            subscription: { ...info.files[0]!.subscription!, url: 'https://example.com/team.json' },
          })
        }
        info.files.find((row) => row.file === selected)!.summary = `snapshot-${model}`
        return {
          ...info,
          selected_file: selected,
          warnings: [],
          has_jsonc_override: false,
          env_config_override: null,
        }
      }
      const a = snapshot('p/a', 'r1', file)
      const b = snapshot('p/b', 'r2', file)
      const initial = refresh ? snapshot('p/start', 'r0') : a
      const w = await openReadWire(initial, scenario === 'D2' || scenario === 'D8' ? 'zh-CN' : 'en')
      const hello = w.connection.hello
      const t = w.i18n.global.t
      const errors = () => w.wrapper.findAll('.banner.error[role="alert"] > span:last-child')
      const messageIs = (reason: string) => {
        const key = `config.editor.subscription.${reason}`
        const banners = errors()
        const unknown = t('config.editor.subscription.config_commit_unknown')
        return (
          banners.length === 1 &&
          t(key) !== key &&
          banners[0]!.text() === t(key) &&
          w.wrapper.text().includes(unknown) === (reason === 'config_commit_unknown')
        )
      }
      const buttons = () => w.wrapper.findAll('.footer-actions button').length
      const checkBase = (base: ConfigFilesInfo, busy = false) => {
        expect(w.selected() === base.selected_file && w.value() === base.raw_text).toBe(true)
        const options = w.wrapper.findAll('select.profile-select option')
        expect(options.length).toBe(base.files.length)
        base.files.forEach((row, index) => {
          const option = options[index]!
          expect(option.attributes('value') === row.file && option.text().includes(row.summary)).toBe(true)
          expect(option.text().includes(t('config.editor.activeBadge'))).toBe(row.active)
        })
        expect((w.area().element as HTMLTextAreaElement).disabled).toBe(busy)
        expect(w.connection.hello === hello && buttons() === 1).toBe(true)
        expect(w.wrapper.find('.prompt-bar, .banner.warn').exists()).toBe(false)
        expect(w.wrapper.text().includes('fallback-marker-')).toBe(false)
        expect(w.notices.notices.length).toBe(0)
      }
      if (refresh) {
        await w.choose(file)
        checkBase(initial, true)
        await w.reply(read, { ok: true, result: a })
      }
      checkBase(a)
      const stale = 'config_stale'
      const unknown = 'config_commit_unknown'
      const denied = (step: string, code?: string) => ({
        ok: false,
        result: null,
        error: `fallback-marker-${scenario}-${step}`,
        ...(code ? { code } : {}),
      })
      const latest = { ok: true, result: b }
      const pairs: Record<string, [object, object, string]> = {
        D0: [{ ok: true, result: { ...b, files: b.files.slice(1) } }, denied('second'), stale],
        D1: [
          { ok: true, result: { ...b, files: [...b.files, b.files[0]!] } },
          { ...latest, error: 'fallback-marker-mixed' },
          stale,
        ],
        D2: [denied('first', stale), denied('second', unknown), stale],
        D3: [denied('first', unknown), denied('second', stale), stale],
        D4: [denied('first', unknown), denied('second'), 'rejected'],
        D5: [denied('first'), denied('second', unknown), 'failed'],
        D6: [denied('first', stale), latest, stale],
        D7: [denied('first', stale), denied('second', 'config_unavailable'), stale],
        D8: [denied('first', unknown), denied('second', unknown), unknown],
        D9: [denied('first', unknown), denied('second', stale), unknown],
        D10: [denied('first', unknown), latest, unknown],
      }
      const [first, second, reason] = pairs[scenario]!
      await w.reload(refresh ? 'reloadSubscription' : 'reload')
      if (refresh) await w.replyStep({ op: 'refresh_config_subscription', file }, first)
      else if (scenario === 'D7') await w.replyStep({ op: 'reload_config' }, first)
      else {
        await w.replyStep(
          { op: 'reload_config' },
          {
            ok: true,
            result: { config: { agents: [], models: [], commands: [], mcp: [], warnings: [] }, warnings: [] },
          },
        )
        checkBase(a, true)
        await w.replyStep(read, first)
      }
      checkBase(a, true)
      await w.reply(read, second)
      const base = scenario === 'D6' || scenario === 'D10' ? b : a
      checkBase(base)
      const correctMessage = messageIs(reason)
      const draft = '{"model":"p/d"}'
      const edit = async (content: string) => {
        await w.area().setValue(content)
        expect(buttons() === 2 && w.value() === content).toBe(true)
        w.idle()
        return w.disabled()
      }
      const checkLocked = async () => {
        const disabled = await edit(draft)
        await shortcut('s')
        w.idle()
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', metaKey: true }))
        await flushPromises()
        w.idle()
        expect(disabled && w.disabled() && buttons() === 2 && w.value() === draft).toBe(true)
        expect(w.selected() === file && w.notices.notices.length === 0).toBe(true)
      }
      const discard = async () => {
        await w.wrapper.get('.footer-actions button:first-child').trigger('click')
        w.idle()
        checkBase(base)
      }
      const save = async (content: string, revision: string, next: string) => {
        expect(await edit(content)).toBe(false)
        expect(w.notices.notices.length).toBe(0)
        await shortcut('s')
        await w.reply(
          {
            op: 'save_config_file',
            file: active,
            content,
            expected_revision: revision,
            release_ids: [],
          },
          { ok: true, result: { ...subscribed(content, { revision: next }), warnings: [] } },
        )
        expect(buttons() === 1 && w.selected() === active && w.value() === content).toBe(true)
        expect(useDialogsStore().current?.kind === 'config' && errors().length === 0).toBe(true)
        expect(w.notices.notices.length).toBe(1)
        const notice = w.notices.notices[0]!
        expect(notice.level === 'info' && notice.repeats === 0).toBe(true)
        expect(notice.text === t('config.editor.saved', { file: active })).toBe(true)
      }
      if (scenario === 'D4' || scenario === 'D5') {
        expect(correctMessage).toBe(true)
        await save(draft, 'r1', 'r2')
        return
      }
      await checkLocked()
      expect(correctMessage).toBe(true)
      if (!['D2', 'D6', 'D8'].includes(scenario)) return

      // Neither publishing B in the same action nor discarding a draft authorizes a write.
      await discard()
      await checkLocked()
      await discard()
      await w.reload()
      await w.reply({ op: 'get_config_files' }, denied('recovery', unknown))
      checkBase(base)
      const failed = messageIs('failed')
      await checkLocked()
      expect(failed).toBe(true)
      await discard()
      const c = snapshot('p/c', 'r3')
      await w.reload()
      await w.reply({ op: 'get_config_files' }, { ok: true, result: c })
      checkBase(c)
      expect(errors().length).toBe(0)
      await save('{"model":"p/e"}', 'r3', 'r4')
    },
  )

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

  it.each([new RefError('lost'), new RefResponseError('unknown', 'config_commit_unknown')])(
    'locks writes on a lost or explicitly uncertain save and retains the draft #%#',
    async (error) => {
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
    },
  )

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

  const pin = (id: string, ...path: string[]): ConfigChange => ({ ...visible, id, path })
  const tomb = (id: string): ConfigChange => ({ ...hidden, id })
  const leaf = (key: string): ConfigChange => ({ path: [key], kind: 'set', blocked: false })
  const modelPath = ['provider', 'p', 'models', 'm']
  const modelRaw = (m: object) => JSON.stringify({ provider: { p: { models: { m } } } })
  const deep = pin('A', ...modelPath, 'reasoning', 'a')

  async function resetDialog(initial: ConfigFilesInfo, draft = initial.raw_text) {
    const dialog = await setup(initial)
    const { wrapper, previewConfigReset, saveConfigFile } = dialog
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    const area = () => wrapper.get('.json-pane textarea')
    const input = () => area().element as HTMLTextAreaElement
    if (draft !== initial.raw_text) await area().setValue(draft)
    const state = () => ({
      raw: input().value,
      selection: [input().selectionStart, input().selectionEnd],
      marks: wrapper.findAll('[role="listitem"]').map((row) => row.text()),
      history: wrapper.findAll('.subscription-bar button').map((button) => button.text()),
    })
    async function pick(
      index: number,
      reply: ConfigResetPreview,
      target: string | string[],
      released: string[] = [],
      selection: readonly [number, number] = [1, 2],
    ): Promise<ReturnType<typeof state>> {
      input().setSelectionRange(...selection)
      const before = state()
      const count = previewConfigReset.mock.calls.length
      previewConfigReset.mockResolvedValueOnce(reply)
      await wrapper.findAll('[role="listitem"] button')[index]!.trigger('click')
      await flushPromises()
      const ids = typeof target === 'string' ? [target] : []
      const draft_paths = typeof target === 'string' ? [] : [target]
      expect(previewConfigReset).toHaveBeenCalledTimes(count + 1)
      expect(previewConfigReset).toHaveBeenLastCalledWith('ref.json', 'r1', before.raw, released, {
        kind: 'items',
        ids,
        draft_paths,
      })
      expect(saveConfigFile).not.toHaveBeenCalled()
      return before
    }
    async function rejected(before: ReturnType<typeof state>) {
      expect(wrapper.find('.prompt-bar').exists()).toBe(false)
      expect(wrapper.text()).toContain('Copy your draft')
      expect(input().disabled).toBe(false)
      expect(state()).toEqual(before)
      await shortcut('s')
      expect(saveConfigFile).not.toHaveBeenCalled()
    }
    async function answer(accept: boolean) {
      await wrapper.get(`.prompt-bar button:${accept ? 'last' : 'first'}-child`).trigger('click')
      await flushPromises()
      expect(wrapper.find('.prompt-bar').exists()).toBe(false)
      expect(saveConfigFile).not.toHaveBeenCalled()
    }
    return { ...dialog, area, state, pick, rejected, answer }
  }

  it.each([
    ['agent', 'a', 'can_spawn', 'true', 'permission'],
    ['agent', 'a', 'can_spawn', 'true', 'unchanged'],
    ['agent', 'a', 'spawn', 'true', 'unchanged'],
    ['mode', 'a.b', 'disable', 'null', 'unchanged'],
    ['agent', 'a/b', 'disabled', '[]', 'unchanged'],
    ['agent', '', 'can_spawn', 'true', 'unchanged'],
    ['other', 'a', 'spawn', 'true', 'unchanged'],
    ['agent', 'a', 'can_spawn', 'true', 'valid'],
  ])('rejects an impossible draft alias release #%#', async (root, name, key, value, scenario) => {
    const raw = JSON.stringify({ [root]: { [name]: { [key]: JSON.parse(value) } } })
    const d = await resetDialog(subscribed(raw, { changes: [hidden] }), raw.replace(value, 'false'))
    const reply = result(raw, ['opaque'])
    if (scenario === 'permission') {
      reply.raw_text = '{"agent":{"a":{"can_spawn":true,"permission":{"*":"ask"}}}}'
    }
    if (scenario === 'valid') {
      reply.release_ids = []
      reply.changes = [hidden]
    }
    const before = await d.pick(1, reply, [root, name, key])
    if (scenario === 'valid') {
      expect(d.state().raw).toBe(raw)
      expect(d.wrapper.text()).toContain('Undo reset')
      expect(d.state().marks).toHaveLength(1)
      const edited = raw.replace('true', 'false')
      await d.area().setValue(edited)
      const changes = [hidden, pin('new', root, name, key)]
      d.saveConfigFile.mockResolvedValueOnce(subscribed(edited, { revision: 'r2', changes }))
      await shortcut('s')
      expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', edited, '/work', 'r1', []]])
      expect(d.notices.notices).toHaveLength(1)
    } else await d.rejected(before)
    d.wrapper.unmount()
  })

  it.each([1, 3])('allows reverse alias siblings but not other groups: %i siblings', async (count) => {
    const raw = modelRaw({ reasoning: { a: 2 } })
    const siblings = Array.from({ length: count }, (_, i) => `k${i}`)
    const restored = modelRaw({ reasoning: { a: 1, ...Object.fromEntries(siblings.map((k) => [k, 1])) } })
    const changes = [deep, ...siblings.map(tomb), tomb('H')]
    const d = await resetDialog(subscribed(raw, { changes }))
    const ids = ['A', 'H', ...siblings]
    for (const accept of [false, true]) {
      const before = await d.pick(count + 1, result(restored, ids), 'H')
      expect(d.wrapper.get('.prompt-bar').text()).toContain(`${count} hidden and 1 visible`)
      expect(d.wrapper.text()).not.toContain('reasoning')
      expect(d.state()).toEqual(before)
      await d.answer(accept)
      if (!accept) expect(d.state()).toEqual(before)
    }
    expect(d.state().raw).toBe(restored)
    expect(d.state().marks).toEqual([])
    await shortcut('z')
    expect(d.state().raw).toBe(raw)
    expect(d.state().marks).toHaveLength(count + 2)
    expect(d.wrapper.text()).not.toContain('Undo reset')
    await shortcut('y')
    expect(d.state().raw).toBe(restored)
    expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
    d.saveConfigFile.mockResolvedValueOnce(subscribed(restored, { revision: 'r2', changes: [] }))
    await shortcut('s')
    expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', restored, '/work', 'r1', ids]])
    expect(d.notices.notices).toHaveLength(1)
    d.wrapper.unmount()
  })

  it.each(['leaf', 'unrelated', 'missing', 'two roots', 'atomic'])(
    'allows reverse alias siblings but not other groups: %s',
    async (scenario) => {
      const changes = [tomb('H'), deep, tomb('K')]
      const reasoning = { a: 2, b: 3 }
      let raw = modelRaw({ reasoning })
      if (scenario === 'atomic') changes[1] = pin('A', ...modelPath, 'reasoning')
      if (scenario === 'missing') changes.push(pin('B', ...modelPath, 'reasoning', 'b'))
      if (scenario === 'unrelated') {
        raw = raw.replace('{', '{"n":1,')
        changes.push(pin('N', 'n'))
      }
      if (scenario === 'two roots') {
        raw = raw.replace('{', '{"agent":{"a":{"spawn":true}},')
        changes.push(pin('N', 'agent', 'a', 'spawn'))
      }
      const d = await resetDialog(subscribed(raw, { changes }))
      const ids = changes.map((c) => c.id!).filter((id) => id !== 'B')
      const leaf = scenario === 'leaf'
      await d.rejected(await d.pick(leaf ? 1 : 0, result(raw, ids), leaf ? 'A' : 'H'))
      d.wrapper.unmount()
    },
  )

  it.each(['alias', 'other', 'added'])(
    'guards canonical parents, removals and conflicts: %s',
    async (kind) => {
      const added = kind === 'added'
      const raw = added ? '{"agent":{"a":{}}}' : modelRaw({ reasoning: { a: 2 } })
      const draft = added ? aliasRaw : modelRaw({ [kind === 'other' ? 'thinking2' : 'thinking']: {} })
      const d = await resetDialog(subscribed(raw, { changes: [added ? hidden : deep] }), draft)
      if (kind === 'other') {
        const reply = result(modelRaw({}), [])
        await d.pick(2, reply, [...modelPath, 'thinking2'])
        expect(d.state().raw).toBe(reply.raw_text)
      } else {
        const before = d.state()
        d.previewConfigReset.mockResolvedValueOnce(result(modelRaw({}), ['A']))
        await d.wrapper.findAll('[role="listitem"] button').at(-1)!.trigger('click')
        await flushPromises()
        expect(d.wrapper.text()).toContain('Cannot reset this selection')
        expect(d.area().attributes('disabled')).toBeUndefined()
        expect(d.previewConfigReset).not.toHaveBeenCalled()
        expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
        expect(d.state()).toEqual(before)
      }
      d.wrapper.unmount()
    },
  )

  it('guards canonical parents, removals and conflicts: neutral Remove is not an atomic Put', async () => {
    const changes = [{ ...tomb('U'), path: ['retry'] }, pin('Y', 'y')]
    const restored = '{"retry":{"max_delay":1}}'
    const d = await resetDialog(subscribed('{"y":2}', { changes }), '{"retry":{"max_delay":1},"y":2}')
    await d.pick(1, result(restored, ['Y']), 'Y')
    expect(d.state().marks).toEqual([])
    const edited = '{"retry":{"max_delay":2}}'
    await d.area().setValue(edited)
    expect(d.state().marks[0]).toContain('retry.max_delay')
    d.previewConfigReset.mockRejectedValueOnce(new RefResponseError('rejected', 'invalid_reset'))
    await d.wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(d.previewConfigReset.mock.calls[1]?.slice(2)).toEqual([
      edited,
      ['Y'],
      { kind: 'items', ids: [], draft_paths: [['retry', 'max_delay']] },
    ])
    expect(d.wrapper.text()).toContain('Cannot reset this selection')
    expect(d.state().raw).toBe(edited)
    expect(d.saveConfigFile).not.toHaveBeenCalled()
    d.wrapper.unmount()
  })

  it.each(['single', 'empty', 'all', 'resolved', 'rollback'])(
    'guards canonical parents, removals and conflicts: %s',
    async (kind) => {
      const empty = kind === 'empty' || kind === 'all'
      const raw = '{"a":{"n":2},"b":{"n":2},"old":1,"mine":1}'
      const changes = empty ? [] : ['a', 'b'].map((id) => ({ ...pin(id, id, 'n'), blocked: true }))
      const initial = subscribed(raw, { changes, status: 'conflict' })
      const d = await resetDialog(initial, raw.replace('mine":1', 'mine":9'))
      const candidate = '{"a":null,"b":"upstream","new":1,"mine":9}'
      if (kind === 'single') await d.rejected(await d.pick(0, result(candidate, ['a']), 'a'))
      else if (kind === 'empty') await d.rejected(await d.pick(0, result(candidate, []), ['mine']))
      else if (kind === 'all') {
        const before = d.state()
        d.previewConfigReset.mockResolvedValueOnce(result(candidate, []))
        await d.wrapper.get('.subscription-bar button:last-child.text-button').trigger('click')
        expect(d.previewConfigReset).not.toHaveBeenCalled()
        await d.answer(true)
        expect(d.previewConfigReset.mock.calls[0]?.slice(2)).toEqual([before.raw, [], { kind: 'all' }])
        await d.rejected(before)
      } else {
        const ids = ['a', 'b']
        d.previewConfigReset.mockResolvedValueOnce({ ...result(candidate, ids), changes: [leaf('mine')] })
        await d.wrapper
          .findAll('.subscription-bar button')
          .find((button) => button.text() === 'Reset conflicting items')!
          .trigger('click')
        await flushPromises()
        expect(d.previewConfigReset.mock.calls[0]?.[4]).toEqual({ kind: 'items', ids, draft_paths: [] })
        expect(d.state().raw).toBe(candidate)
        await d.area().setValue(candidate.replace('new":1', 'new":7'))
        const after = candidate.replace('mine":9', 'mine":1')
        const reply = result(kind === 'rollback' ? after : after.replace('new":1', 'new":7'), ids)
        reply.changes = [leaf('new')]
        const before = await d.pick(0, reply, ['mine'], ids)
        if (kind === 'rollback') await d.rejected(before)
        else expect(d.state().raw).toBe(reply.raw_text)
      }
      d.wrapper.unmount()
    },
  )

  const firstDraft = '{"x":3,"y":2}'
  const firstResult = '{"x":3,"y":1}'
  const shown = pin('H', 'x')
  const yPin = pin('Y', 'y')

  async function reveal(visibleK = false) {
    const k = visibleK ? pin('K', ...aliasPath) : tomb('K')
    const withK = (raw: string) => (visibleK ? raw.replace('{', `${aliasRaw.slice(0, -1)},`) : raw)
    const initial = subscribed(withK('{"y":2}'), { changes: [tomb('H'), k, yPin] })
    const d = await resetDialog(initial, withK(firstDraft))
    const reply = { ...result(withK(firstResult), ['Y']), changes: [shown, k] }
    await d.pick(2, reply, 'Y')
    expect(d.state().raw).toBe(reply.raw_text)
    expect(d.state().marks).toHaveLength(2)
    return d
  }

  it.each([
    'H',
    'K',
    'H with K',
    'K with H',
    'H with visible K',
    'visible K with H',
    'restore all',
    'move',
    'undo',
    'redo',
    'branch',
    'discard',
    'hide',
    'omit',
  ])('keeps adopted ID path constraints: %s', async (scenario) => {
    const d = await reveal(scenario.includes('visible'))
    if (['undo', 'redo', 'branch'].includes(scenario)) await shortcut('z')
    if (scenario === 'redo') await shortcut('y')
    if (scenario === 'branch') await d.area().setValue('{"x":4,"y":2}')
    if (scenario === 'discard') await d.wrapper.get('.footer-actions button:first-child').trigger('click')
    if (scenario === 'hide' || scenario === 'omit') {
      await d.area().setValue('{"y":3}')
      const changes = scenario === 'hide' ? [tomb('H'), tomb('K')] : [tomb('K')]
      await d.pick(2, { ...result('{"y":1}', ['Y']), changes }, ['y'], ['Y'])
      expect(d.state().raw).toBe('{"y":1}')
    }
    const prior = ['undo', 'branch', 'discard'].includes(scenario) ? [] : ['Y']
    const pickK = ['K', 'K with H', 'visible K with H', 'move', 'hide', 'omit'].includes(scenario)
    const id = pickK ? 'K' : 'H'
    const valid = scenario === id
    const ids = valid || scenario === 'move' ? [...prior, id] : [...prior, 'H', 'K']
    let raw = d.state().raw
    if (!pickK) raw = raw.replace('x":3', 'x":1')
    if (scenario === 'restore all') raw = '{"x":1,"y":1,"z":1}'
    if (scenario === 'K') raw = '{"x":3,"y":1,"z":1}'
    const reply = result(raw, ids)
    if (valid) reply.changes = pickK ? [shown] : [tomb('K')]
    if (scenario === 'move') reply.changes = [pin('H', 'y')]
    const before = await d.pick(pickK && scenario !== 'omit' ? 1 : 0, reply, id, prior)
    if (valid) {
      expect(d.state().raw).toBe(raw)
      expect(d.state().marks).toHaveLength(1)
      expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
    } else await d.rejected(before)
    d.wrapper.unmount()
  })

  // The list intentionally won't send ambiguous added paths. Exercise the
  // response gate separately, without relying on the action being reachable.
  function judge(
    raw: string,
    changes: ConfigChange[],
    ids: string[],
    reply: ConfigResetPreview,
    options: {
      draft?: string
      paths?: string[][]
      known?: Map<string, string[]>
      marks?: ConfigChange[]
      released?: string[]
    } = {},
  ) {
    return reviewPreview(
      reply,
      'ref.json',
      { revision: 'r1', status: 'ready', changes },
      options.released ?? [],
      { kind: 'items', ids, draft_paths: options.paths ?? [] },
      readConfig(raw),
      {
        known: options.known ?? new Map(),
        marks: options.marks ?? changes,
        draft: readConfig(options.draft ?? raw),
      },
    )
  }

  type ResetDialog = Awaited<ReturnType<typeof resetDialog>>

  async function checkRevision(
    d: ResetDialog,
    changes: ConfigChange[],
    released: string[],
    valid: boolean,
    sameBase?: string,
  ) {
    const before = d.state()
    const reply = subscribed(sameBase ?? before.raw, { revision: sameBase ? 'r1' : 'r2', changes })
    d.saveConfigFile.mockResolvedValueOnce(reply)
    await d.wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    await d.wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
    expect(d.getConfigFiles).toHaveBeenCalledTimes(valid ? 2 : 1)
    expect(d.notices.notices).toHaveLength(valid ? 1 : 0)
    if (!valid) {
      expect(d.wrapper.text()).toContain('Copy your draft')
      expect(d.state()).toEqual(before)
      await shortcut('s')
      await d.wrapper.get('.footer-actions button:first-child').trigger('click')
      await d.area().setValue(before.raw + ' ')
      await shortcut('s')
      expect(d.wrapper.get('.footer-actions button:last-child').attributes('disabled')).toBeDefined()
      await d.wrapper.get('.footer-actions button:first-child').trigger('click')
      await d.wrapper.get('button[aria-label="Reload profile from disk"]').trigger('click')
      await flushPromises()
      expect(d.getConfigFiles.mock.calls.slice(1)).toEqual([[undefined, '/work']])
      expect(d.reloadConfig).not.toHaveBeenCalled()
      expect(d.notices.notices).toEqual([])
      await d.area().setValue(before.raw + ' ')
      expect(d.wrapper.get('.footer-actions button:last-child').attributes('disabled')).toBeUndefined()
    }
    expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', before.raw, '/work', 'r1', released]])
    d.wrapper.unmount()
  }

  // Same old-ID evidence on Preview and Save. The only selected root is y;
  // independent k makes even an absent Put a real dirty write.
  type EvidenceCase = {
    scenario: string
    old: ConfigChange
    row?: ConfigChange
    base?: object
    fields?: object
    valid?: boolean
  }
  const absent = tomb('H')
  const nPin = pin('H', 'n')
  const evidenceCases: EvidenceCase[] = [
    { scenario: 'explicit remove', old: absent, row: { ...absent, path: ['x'] } },
    { scenario: 'public remove', old: absent, row: { ...absent, path: ['model'] } },
    { scenario: 'public put', old: absent, row: pin('H', 'model'), fields: { model: 'm' } },
    {
      scenario: 'public leaf',
      old: absent,
      row: pin('H', 'retry', 'max_delay'),
      fields: { retry: { max_delay: 3 } },
    },
    { scenario: 'missing put', old: absent, row: shown },
    { scenario: 'array is not a map', old: absent, row: pin('H', 'x', '0'), fields: { x: [1] } },
    { scenario: 'set', old: absent, row: shown, fields: { x: null }, valid: true },
    { scenario: 'added', old: absent, row: { ...shown, kind: 'added' }, fields: { x: 3 }, valid: true },
    { scenario: 'case', old: absent, row: pin('H', 'Model'), fields: { Model: 0 }, valid: true },
    {
      scenario: 'literal segments',
      old: absent,
      row: pin('H', 'retry.max_delay', 'a/b', '', '0'),
      fields: { 'retry.max_delay': { 'a/b': { '': { '0': false } } } },
      valid: true,
    },
    { scenario: 'unknown', old: absent, row: absent, valid: true },
    { scenario: 'omitted', old: nPin, base: { n: 2 }, fields: { n: 1 }, valid: true },
    { scenario: 'gone', old: nPin, row: absent, base: { n: 2 }, valid: true },
    {
      scenario: 'other spelling only',
      old: pin('H', ...aliasPath),
      base: { agent: { a: { can_spawn: false } } },
      row: absent,
      fields: { agent: { a: { spawn: true } } },
      valid: true,
    },
    ...[2, null, false, 0, '', {}, []].map((n) => ({
      scenario: `still present ${JSON.stringify(n)}`,
      old: nPin,
      base: { n: 2 },
      row: absent,
      fields: { n },
    })),
  ]

  it.each(evidenceCases)('checks explicit evidence for a reused reset ID: $scenario', async (test) => {
    const initial = subscribed(JSON.stringify({ ...test.base, y: 2 }), { changes: [test.old, yPin] })
    const d = await resetDialog(initial, JSON.stringify({ ...test.fields, y: 2 }))
    const reply = result(JSON.stringify({ ...test.fields, y: 1 }), ['Y'])
    if (test.row) reply.changes = [test.row]
    const before = await d.pick(1, reply, 'Y')
    if (test.valid) {
      expect(d.state().raw).toBe(reply.raw_text)
      expect(d.state().marks).toHaveLength(reply.changes.length)
      expect(d.wrapper.text()).toContain('Undo reset')
    } else await d.rejected(before)
    d.wrapper.unmount()
  })

  it.each(evidenceCases)('checks reused removals before changing revision: $scenario', async (test) => {
    const initial = subscribed(JSON.stringify({ ...test.base, k: 1 }), { changes: [test.old] })
    const d = await resetDialog(initial, JSON.stringify({ ...test.fields, k: 3 }))
    const changes = [pin('K', 'k')]
    if (test.row) changes.push(test.row)
    await checkRevision(d, changes, [], !!test.valid)
  })

  it.each(['present', 'null', 'gone', 'omitted'] as const)(
    'checks explicit evidence for a reused reset ID: after reveal %s',
    async (scenario) => {
      const d = await reveal()
      const raw = {
        present: firstResult,
        null: '{"x":null,"y":1}',
        gone: '{"y":1}',
        omitted: '{"x":1,"y":1}',
      }[scenario]
      await d.area().setValue(raw)
      const reply = result(raw.replace('{', '{"z":1,'), ['Y', 'K'])
      if (scenario !== 'omitted') reply.changes = [absent]
      const before = await d.pick(1, reply, 'K', ['Y'])
      if (scenario === 'gone' || scenario === 'omitted') expect(d.state().raw).toBe(reply.raw_text)
      else await d.rejected(before)
      d.wrapper.unmount()
    },
  )

  it.each(['present', 'null', 'original', 'same moved', 'same ledger', 'replacement'])(
    'checks reused removals before changing revision: after reveal %s',
    async (scenario) => {
      const d = await reveal()
      const k = tomb('K')
      if (scenario.startsWith('same')) {
        await d.wrapper.get('.footer-actions button:first-child').trigger('click')
        await d.area().setValue('{ "y":2}')
        const valid = scenario === 'same ledger'
        await checkRevision(d, [valid ? absent : pin('H', 'z'), k, yPin], [], valid, '{"y":2}')
      } else if (scenario === 'replacement') {
        await d.area().setValue(firstDraft)
        await checkRevision(d, [shown, k, pin('fresh', 'y')], ['Y'], true)
      } else {
        if (scenario === 'null') await d.area().setValue('{"x":null,"y":1}')
        const valid = scenario === 'original'
        await checkRevision(d, [valid ? shown : absent, k], ['Y'], valid)
      }
    },
  )

  it.each([
    { scenario: 'occupied', base: '{"x":1}', raw: '{"x":2}', path: ['x'] },
    { scenario: 'new ID', base: '{"x":1}', raw: '{"x":2}', path: ['x'] },
    { scenario: 'occupied null', base: '{"x":null}', raw: '{"x":2}', path: ['x'] },
    { scenario: 'scalar', base: '{"x":1}', raw: '{"x":{"v":2}}', path: ['x', 'v'] },
    { scenario: 'array', base: '{"x":[]}', raw: '{"x":{"0":2}}', path: ['x', '0'] },
    { scenario: 'rule', base: '{"tools":{}}', raw: '{"tools":{"v":true}}', path: ['tools', 'v'] },
    {
      scenario: 'alias',
      base: aliasRaw,
      raw: '{"agent":{"a":{"spawn":true}}}',
      path: ['agent', 'a', 'spawn'],
    },
  ])(
    'checks reused removals before changing revision: first reveal $scenario',
    async ({ scenario, base, raw, path }) => {
      const d = await resetDialog(subscribed(base, { changes: [absent] }), raw)
      const fresh = scenario === 'new ID'
      await checkRevision(d, fresh ? [absent, pin('fresh', ...path)] : [pin('H', ...path)], [], fresh)
    },
  )

  it.each(['equal', 'parent', 'child', 'released'])(
    'checks reused removals before changing revision: omitted literal overlap %s',
    async (scenario) => {
      // No E occupant, duplicate returned row or public path. Only the
      // previously revealed (now omitted or released) H conflicts with K.
      const parent = scenario === 'parent'
      const old = parent ? pin('H', 'x', 'v') : shown
      const raw = '{"x":{"v":2},"y":1}'
      const initial = subscribed('{"y":2}', { changes: [absent, tomb('K'), yPin] })
      const d = await resetDialog(initial, raw.replace('y":1', 'y":2'))
      await d.pick(2, { ...result(raw, ['Y']), changes: [old, tomb('K')] }, 'Y')
      expect(d.state().raw).toBe(raw)
      const released = ['Y']
      if (scenario === 'released') {
        released.push('H')
        await d.pick(0, { ...result(firstResult, released), changes: [tomb('K')] }, 'H', ['Y'])
        expect(d.state().raw).toBe(firstResult)
        await d.area().setValue(raw)
      }
      const path = parent || scenario === 'equal' ? ['x'] : ['x', 'v']
      await checkRevision(d, [pin('K', ...path)], released, false)
    },
  )

  async function confirmGroup(
    d: ResetDialog,
    index: number,
    reply: ConfigResetPreview,
    released: string[],
    count: number,
  ) {
    const requests = d.previewConfigReset.mock.calls.length
    const before = await d.pick(index, reply, 'H', released)
    const prompt = () => d.wrapper.get('.prompt-bar')
    const check = () => {
      expect(prompt().text()).toContain(`0 hidden and ${count} visible`)
      expect(prompt().text()).not.toMatch(/reasoning|thinking|spawn|\b[AHB]\b/)
      expect(d.state()).toEqual(before)
    }
    check()
    const staleAccept = d.wrapper
      .findAllComponents({ name: 'DialogButton' })
      .filter((button) => button.element.closest('.prompt-bar'))[1]!.vm.$.vnode.props!.onClick
    await d.answer(false)
    expect(d.state()).toEqual(before)
    await d.pick(index, reply, 'H', released)
    staleAccept()
    await flushPromises()
    check()
    const accept = prompt().get('button:last-child')
    await Promise.all([accept.trigger('click'), accept.trigger('click')])
    await flushPromises()
    expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
    expect(d.state().raw).toBe(reply.raw_text)
    expect(d.state().marks).toHaveLength(reply.changes.length)
    await shortcut('z')
    expect(d.state().raw).toBe(before.raw)
    expect(d.state().marks).toEqual(before.marks)
    expect(d.state().selection).toEqual(before.selection)
    await shortcut('y')
    expect(d.state().raw).toBe(reply.raw_text)
    expect(d.previewConfigReset).toHaveBeenCalledTimes(requests + 2)
    expect(d.saveConfigFile).not.toHaveBeenCalled()
    await checkRevision(d, reply.changes, reply.release_ids, true)
  }

  const spawnPath = ['agent', 'a', 'spawn']
  const spawnChild = [...aliasPath, 'k']
  const aPin: ConfigChange = { ...pin('A', ...spawnChild), kind: 'added' }
  const agentText = (a: object, y = 2) => JSON.stringify({ agent: { a }, y })

  it.each(['draft', 'A', 'A with H', 'H'])(
    'rejects a retained canonical ancestor before apply or confirm: %s',
    async (scenario) => {
      const draft = scenario === 'draft'
      const other = draft ? tomb('K') : aPin
      const base = agentText(draft ? {} : { can_spawn: { k: 2 } })
      const initial = subscribed(base, { changes: [other, absent, yPin] })
      const d = await resetDialog(initial, agentText({ spawn: false }))
      const first = result(agentText({ spawn: false }, 1), ['Y'])
      first.changes = [pin('H', ...spawnPath)]
      if (draft) first.changes.unshift(other)
      await d.pick(2, first, 'Y')
      expect(d.state().raw).toBe(first.raw_text)
      await d.wrapper.get('.footer-actions button:first-child').trigger('click')
      expect(d.state().raw).toBe(base)
      if (draft) {
        await d.area().setValue(agentText({ can_spawn: { k: 2 } }))
        const before = d.state()
        expect(before.marks).toHaveLength(4)
        await d.wrapper.findAll('[role="listitem"] button')[3]!.trigger('click')
        await flushPromises()
        expect(d.wrapper.text()).toContain('Cannot reset this selection')
        expect(d.area().attributes('disabled')).toBeUndefined()
        expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
        expect(d.state()).toEqual(before)
        expect(d.previewConfigReset).toHaveBeenCalledTimes(1)
        expect(d.saveConfigFile).not.toHaveBeenCalled()
      } else if (scenario === 'A') {
        const reply = { ...result(agentText({}), ['A']), changes: [absent, yPin] }
        await d.rejected(await d.pick(0, reply, 'A'))
      } else {
        const reply = { ...result(agentText({ spawn: true }), ['A', 'H']), changes: [yPin] }
        if (scenario === 'H') return confirmGroup(d, 1, reply, [], 1)
        await d.rejected(await d.pick(0, reply, 'A'))
      }
      d.wrapper.unmount()
    },
  )

  it.each(['retained', 'released'])(
    'rejects a retained canonical ancestor before apply or confirm: literal %s',
    async (scenario) => {
      const changes = [{ ...tomb('U'), path: ['retry'] }, yPin]
      const text = (y: number, delay: number) => JSON.stringify({ retry: { max_delay: delay }, y })
      const released = scenario === 'released'
      const d = await resetDialog(subscribed('{"y":2}', { changes }), text(2, 1))
      const ids = released ? ['U'] : ['Y']
      const y = released ? 2 : 1
      const raw = text(y, 1)
      const reply = { ...result(raw, ids), changes: released ? [yPin] : [] }
      await d.pick(released ? 0 : 1, reply, released ? 'U' : 'Y')
      expect(d.state().raw).toBe(raw)
      await d.area().setValue(text(y, 2))
      const before = await d.pick(released ? 1 : 0, reply, ['retry', 'max_delay'], ids)
      if (released) expect(d.state().raw).toBe(raw)
      else await d.rejected(before)
      d.wrapper.unmount()
    },
  )

  it.each(['draft', 'other parent', 'mode', 'near', 'suffix', 'both', 'also picked'])(
    'rejects a retained canonical ancestor before apply or confirm: judge %s',
    (scenario) => {
      const known = new Map([['H', spawnPath]])
      if (scenario === 'both') {
        const raw = agentText({ can_spawn: { k: 2 } })
        const changes = [aPin, absent, yPin]
        const reply = { ...result(agentText({ spawn: true }), ['A', 'H']), changes: [yPin] }
        expect(judge(raw, changes, ['H', 'A'], reply, { known }).kind).toBe('apply')
        return
      }
      const raw = agentText({})
      const path = [...spawnChild]
      if (scenario === 'other parent') path[1] = 'b'
      if (scenario === 'mode') path[0] = 'mode'
      if (scenario === 'near') path[2] = 'can_spawn_more'
      if (scenario === 'suffix') known.set('H', [...spawnPath, 'k2'])
      const draft = JSON.stringify({
        agent: { a: {} },
        y: 2,
        [path[0]!]: { [path[1]!]: { [path[2]!]: { k: 2 } } },
      })
      const extra = scenario === 'draft'
      const picked = scenario === 'also picked' ? ['H'] : []
      const marks = [absent, yPin]
      if (extra) marks.unshift(tomb('K'))
      const reply = result(extra ? agentText({ permission: { '*': 'ask' } }) : raw, extra ? ['K'] : picked)
      reply.changes = picked.length ? [yPin] : [absent, yPin]
      const decision = judge(raw, marks, picked, reply, { known, marks, draft, paths: [path], released: [] })
      expect(decision.kind).toBe(extra ? 'reject' : 'apply')
    },
  )

  const secondDeep = pin('B', ...modelPath, 'reasoning', 'b')
  const modelPins = [deep, absent, secondDeep]
  const twoLeaves = (a: number, b: number, fields: object = {}) =>
    JSON.stringify({ provider: { p: { models: { m: { reasoning: { a, b } } } } }, ...fields })

  async function releaseA(d: ResetDialog) {
    const first = { ...result(twoLeaves(1, 2), ['A']), changes: [absent, secondDeep] }
    await d.pick(0, first, 'A')
    expect(d.state().raw).toBe(first.raw_text)
    expect(d.state().marks).toHaveLength(2)
  }

  it.each(['extra', 'extra with x', 'only H', 'H first', 'after Y', 'undo redo'])(
    'does not reuse an ancestor slot across releases: %s',
    async (scenario) => {
      const y = scenario === 'after Y'
      const raw = twoLeaves(2, 2, y ? { y: 2 } : {})
      const d = await resetDialog(subscribed(raw, { changes: y ? [...modelPins, yPin] : modelPins }))
      if (y) {
        const first = { ...result(twoLeaves(2, 2, { y: 1 }), ['Y']), changes: modelPins }
        await d.pick(3, first, 'Y')
        expect(d.state().raw).toBe(first.raw_text)
      }
      const prior = y ? ['Y'] : []
      const all = result(twoLeaves(1, 1, y ? { y: 1 } : {}), [...prior, 'A', 'H', 'B'])
      if (y || scenario === 'H first') return confirmGroup(d, 1, all, prior, 2)
      await releaseA(d)
      if (scenario === 'undo redo') {
        await shortcut('z')
        expect(d.state().raw).toBe(raw)
        const before = await d.pick(1, all, 'H')
        expect(d.wrapper.get('.prompt-bar').text()).toContain('0 hidden and 2 visible')
        await d.answer(false)
        expect(d.state()).toEqual(before)
        await shortcut('y')
        expect(d.state().raw).toBe(twoLeaves(1, 2))
      }
      if (scenario === 'only H') {
        const reply = { ...result(twoLeaves(1, 2, { x: 1 }), ['A', 'H']), changes: [secondDeep] }
        await d.pick(0, reply, 'H', ['A'])
        expect(d.state().raw).toBe(reply.raw_text)
        await checkRevision(d, reply.changes, reply.release_ids, true)
        return
      }
      if (scenario === 'extra with x') all.raw_text = twoLeaves(1, 1, { x: 1 })
      await d.rejected(await d.pick(0, all, 'H', ['A']))
      d.wrapper.unmount()
    },
  )

  it.each(['none', 'A'])('checks reused removals before changing revision: prior cut %s', async (cut) => {
    const d = await resetDialog(subscribed(twoLeaves(2, 2), { changes: modelPins }))
    const released = cut === 'A'
    if (released) await releaseA(d)
    await d.area().setValue(modelRaw({ thinking: false }))
    const row: ConfigChange = { ...pin('H', ...modelPath, 'thinking'), kind: 'added' }
    await checkRevision(d, [row], released ? ['A'] : [], !released)
  })

  // Deliberately impossible prior cuts are pure checks, not histories that
  // a current dialog can manufacture or rules for a direct legacy Save.
  const cuts = ['child', 'parent', 'equal'].flatMap((side) => ['prior', 'next'].map((cut) => ({ side, cut })))
  it.each(cuts)('does not reuse an ancestor slot across releases: $side in $cut', ({ side, cut }) => {
    const raw = modelRaw({ reasoning: { a: 2 } })
    const known = new Map([['H', [...modelPath, 'thinking']]])
    const writer = side === 'equal' ? pin('A', ...modelPath, 'reasoning') : deep
    const one = side === 'parent' ? 'H' : 'A'
    const two = side === 'parent' ? 'A' : 'H'
    const prior = cut === 'prior'
    const reply = result(raw, prior ? [one, two] : [one])
    const released = prior ? [one] : []
    const decision = judge(raw, [writer, absent], [prior ? two : one], reply, { known, released })
    expect(decision.kind).toBe('reject')
  })

  it.each(['suffix', 'two suffixes', 'two targets'])(
    'does not reuse an ancestor slot across releases: no writer %s',
    (scenario) => {
      const raw = modelRaw({})
      const known = new Map([
        ['A', deep.path],
        ['B', secondDeep.path],
        ['C', [...modelPath, 'reasoning', 'c']],
      ])
      const ids = scenario === 'two targets' ? ['H', 'K'] : ['H']
      const extra = scenario === 'suffix' ? ['B'] : ['B', 'C']
      const changes = ['A', ...ids, ...extra].map(tomb)
      if (extra.length === 1) known.delete('C')
      const decision = judge(raw, changes, ids, result(raw, ['A', ...ids, ...extra]), {
        known,
        released: ['A'],
        marks: changes.slice(1),
      })
      const confirm = { kind: 'confirm', hidden: extra.length, visible: 0 }
      expect(decision).toEqual(scenario === 'two suffixes' ? { kind: 'reject' } : confirm)
    },
  )

  it.each(['sibling', 'alternate sibling', 'opaque surplus'])(
    'does not reuse an ancestor slot across releases: %s',
    (scenario) => {
      const surplus = scenario === 'opaque surplus'
      const raw = surplus ? twoLeaves(2, 2) : modelRaw({ reasoning: { a: 2 } })
      const spelling = scenario === 'sibling' ? 'reasoning' : 'thinking'
      const draft = surplus ? twoLeaves(1, 2) : modelRaw({ [spelling]: false })
      const changes = surplus ? [...modelPins, tomb('K')] : [deep, absent]
      const ids = surplus ? ['H', 'K'] : []
      const paths = surplus ? [] : [[...modelPath, spelling]]
      const reply = result(raw, surplus ? ['A', 'H', 'B', 'K'] : ['A', 'H'])
      const decision = judge(raw, changes, ids, reply, { paths, draft, released: ['A'], marks: [] })
      expect(decision).toEqual(surplus ? { kind: 'reject' } : { kind: 'confirm', hidden: 1, visible: 0 })
    },
  )

  const conflictSteps = ['same basis', 'undo']
  it.each(conflictSteps)('isolates prior evidence across reload and conflict undo: %s', async (kind) => {
    const changes = [{ ...yPin, blocked: true }]
    const initial = subscribed('{"old":1,"y":2,"mine":1}', { changes, status: 'conflict' })
    const draft = '{"old":1,"y":2,"mine":9}'
    const d = await resetDialog(initial, draft)
    const first = { ...result('{"new":1,"y":1,"mine":9}', ['Y']), changes: [leaf('mine')] }
    await d.pick(0, first, 'Y')
    expect(d.state().raw).toBe(first.raw_text)
    if (kind === 'undo') {
      await shortcut('z')
      expect(d.state().raw).toBe(draft)
      expect(d.wrapper.text()).toContain('Redo reset')
      const next = { ...first, raw_text: '{"remote":2,"y":1,"mine":9}' }
      await d.pick(0, next, 'Y')
      expect(d.state().raw).toBe(next.raw_text)
      expect(d.wrapper.text()).not.toContain('Redo reset')
    } else {
      const wrong = result('{"old":1,"y":1,"mine":1}', ['Y'])
      await d.rejected(await d.pick(0, wrong, ['mine'], ['Y']))
    }
    d.wrapper.unmount()
  })

  const lateSteps = ['waiting', 'late']
  it.each(lateSteps)('isolates prior evidence across reload and conflict undo: %s', async (kind) => {
    const initial = subscribed('{"y":2}', { changes: [absent, yPin] })
    async function hold(d: ResetDialog) {
      let finish!: (value: ConfigResetPreview) => void
      const count = d.previewConfigReset.mock.calls.length
      d.previewConfigReset.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      await d.wrapper.findAll('[role="listitem"] button')[1]!.trigger('click')
      await flushPromises()
      expect(d.previewConfigReset).toHaveBeenCalledTimes(count + 1)
      expect(d.previewConfigReset).toHaveBeenLastCalledWith('ref.json', 'r1', d.state().raw, [], {
        kind: 'items',
        ids: ['Y'],
        draft_paths: [],
      })
      expect(d.area().attributes('disabled')).toBeDefined()
      return finish
    }
    const old = await resetDialog(initial, firstDraft)
    const finish = await hold(old)
    const late = { ...result(firstResult, ['Y']), changes: [shown] }
    if (kind === 'waiting') {
      old.connection.hello = { ...old.connection.hello! }
      finish(late)
      await flushPromises()
      expect(old.state().raw).toBe(firstDraft)
      expect(old.wrapper.text()).not.toContain('Undo reset')
    }
    old.wrapper.unmount()
    const d = await resetDialog(initial, '{"z":3,"y":2}')
    const next = await hold(d)
    const before = d.state()
    if (kind === 'late') {
      finish(late)
      await flushPromises()
      expect(d.area().attributes('disabled')).toBeDefined()
      expect(d.state()).toEqual(before)
    }
    next({ ...result('{"z":3,"y":1}', ['Y']), changes: [pin('H', 'z')] })
    await flushPromises()
    expect(d.state().raw).toBe('{"z":3,"y":1}')
    expect(d.area().attributes('disabled')).toBeUndefined()
    expect(d.saveConfigFile).not.toHaveBeenCalled()
    d.wrapper.unmount()
  })

  it.each([
    { raw: '{"agent":{"a":{}}}', path: aliasPath, possible: true },
    { raw: '{"agent":{"a":{"spawn":null}}}', path: aliasPath, possible: false },
    { raw: '{"agent":{"a":{"spawn":[]}}}', path: aliasPath, possible: false },
    { raw: '{"agent":{"a":{"spawn":true}}}', path: ['agent', 'b', 'can_spawn'], possible: true },
    { raw: '{"agent":{"a":{"spawn":true}}}', path: ['mode', 'a', 'can_spawn'], possible: true },
    { raw: '{"obj":{}}', path: ['obj'], possible: true },
    { raw: '{}', path: ['missing', 'obj'], possible: true },
    { raw: '{"permission":{}}', path: ['permission'], possible: false },
    { raw: '{"obj":null}', path: ['obj', 'sub'], possible: false },
    { raw: '{}', path: Array<string>(64).fill('a'), possible: false },
  ])('checks draft alias occupancy independently of UI #%#', ({ raw, path, possible }) => {
    let draft = path.reduceRight((value, key) => `{${JSON.stringify(key)}:${value}}`, 'false')
    if (path[0] === 'mode') draft = draft.replace('{', `${raw.slice(0, -1)},`)
    const restored = path[0] === 'agent' && path[1] === 'a' ? '{"agent":{"a":{"spawn":true}}}' : raw
    const decision = judge(raw, [hidden], [], result(restored, ['opaque']), { draft, paths: [path] })
    expect(decision).toEqual(possible ? { kind: 'confirm', hidden: 1, visible: 0 } : { kind: 'reject' })
  })

  it('does not borrow a released writer or another parent for a draft alias', () => {
    const raw = '{"agent":{"a":{"can_spawn":true},"b":{"can_spawn":true}}}'
    const changes = [pin('B', 'agent', 'b', 'can_spawn'), hidden]
    const decision = judge(raw, changes, [], result(raw, ['B', 'opaque']), {
      paths: [aliasPath],
      released: ['B'],
      draft: raw.replace('true', 'false'),
    })
    expect(decision.kind).toBe('reject')
  })

  it('rejects a forged canonical parent and excludes already released pins', () => {
    const raw = modelRaw({ reasoning: { a: 2 } })
    const paths = [[...modelPath, 'thinking']]
    const draft = modelRaw({ thinking: {} })
    const reply = result(modelRaw({}), ['A'])
    expect(judge(raw, [deep], [], reply, { paths, draft }).kind).toBe('reject')
    expect(judge(raw, [deep], [], reply, { paths, draft, released: ['A'], marks: [] }).kind).toBe('apply')
    const target = { kind: 'items' as const, ids: [], draft_paths: paths }
    const other = pin('M', 'provider', 'p', 'models', 'm2', 'reasoning', 'a')
    expect(coversUnpickedChild(target, [other])).toBe(false)
    expect(coversUnpickedChild(target, [pin('M', ...modelPath, 'reasoning2', 'a')])).toBe(false)
    expect(coversUnpickedChild({ ...target, ids: ['A'] }, [deep])).toBe(false)
  })

  it.each(['visible', 'hidden', 'omitted', 'selected'])(
    'counts known extra paths by current mark: %s',
    (kind) => {
      const spawn = ['agent', 'a', 'spawn']
      const known = new Map([['opaque', spawn]])
      let marks: ConfigChange[] = [visible, hidden]
      if (kind === 'visible') marks = [visible, pin('opaque', ...spawn)]
      if (kind === 'omitted') marks = [visible]
      const ids = kind === 'selected' ? ['known', 'opaque'] : ['known']
      const reply = result(aliasRaw, ['opaque', 'known'])
      const decision = judge(aliasRaw, [visible, hidden], ids, reply, { known, marks })
      if (kind === 'selected') expect(decision.kind).toBe('apply')
      else if (kind === 'visible') expect(decision).toEqual({ kind: 'confirm', hidden: 0, visible: 1 })
      else expect(decision).toEqual({ kind: 'confirm', hidden: 1, visible: 0 })
    },
  )

  it.each(['prior', 'next', 'both'])('requires retained canonical closure: %s', (kind) => {
    const known = new Map([['opaque', [...modelPath, 'thinking']]])
    const raw = modelRaw({ reasoning: { a: 2 } })
    const released = kind === 'prior' ? ['opaque'] : []
    const ids = kind === 'next' ? ['opaque'] : ['opaque', 'A']
    const target = kind === 'prior' ? ['A'] : ['opaque']
    const decision = judge(raw, [deep, hidden], target, result(raw, ids), { known, released })
    expect(decision.kind).toBe(kind === 'both' ? 'confirm' : 'reject')
  })

  it('does not use a possible reverse sibling to explain a proven unrelated deletion', () => {
    const raw = modelRaw({ reasoning: { a: 2 } })
    const changes = [deep, tomb('H'), tomb('K'), tomb('Z')]
    const reply = result(raw, ['H', 'A', 'K', 'Z'])
    const known = new Map([['Z', ['other']]])
    expect(judge(raw, changes, ['H'], reply, { known }).kind).toBe('reject')
    expect(judge(raw, changes, ['H'], reply)).toEqual({ kind: 'confirm', hidden: 2, visible: 1 })
  })

  it('checks known redacted roots even after the row disappears', () => {
    const raw = '{"other":1}'
    const known = new Map([['opaque', ['']]])
    const proof = { known, marks: [], draft: '{"":2,"other":7}' }
    expect(judge(raw, [hidden], ['opaque'], result(raw, ['opaque']), proof).kind).toBe('reject')
    expect(judge(raw, [hidden], ['opaque'], result('{"other":7}', ['opaque']), proof).kind).toBe('apply')
  })

  it.each(['prefix', 'suffix', 'different suffix', 'sealed'])(
    'bounds reverse targets without a writer: %s',
    (kind) => {
      const known = new Map([
        ['A', [...modelPath, 'reasoning', 'a']],
        ['B', [...modelPath, 'reasoning', 'b']],
        ['C', [...modelPath, 'reasoning', 'c']],
      ])
      const changes = ['A', 'B', 'C', 'H'].map(tomb)
      const raw = modelRaw(kind === 'sealed' ? { reasoning: {} } : {})
      const ids = kind === 'prefix' ? ['H', 'A', 'B', 'C'] : ['H', 'A']
      if (kind === 'different suffix') ids.push('C')
      const decision = judge(raw, changes, ['H'], result(raw, ids), { known })
      expect(decision.kind).toBe(kind === 'suffix' || kind === 'prefix' ? 'confirm' : 'reject')
    },
  )

  it.each(['open', 'sealed', 'atomic'])('checks all-hidden alias capacity: %s', (kind) => {
    const raw = '{"agent":null,"mode":[],"mcp":false,"provider":' + (kind === 'sealed' ? '0}' : '{}}')
    const changes = [tomb('H'), tomb('K')]
    if (kind === 'atomic') changes.push(pin('P', 'provider'))
    const decision = judge(raw, changes, ['H'], result(raw, ['H', 'K']))
    expect(decision.kind).toBe(kind === 'open' ? 'confirm' : 'reject')
  })

  it.each(
    [
      ['y'],
      ['y', 'nested'],
      ['obj'],
      ['obj', 'a'],
      ['obj', 'a', 'child'],
      ['present'],
      ['permission', 'nested'],
      ['agent', 'a', 'spawn', 'child'],
    ].map((path) => ({ path })),
  )('rejects contradictory newly shown literal paths #%#', ({ path }) => {
    const raw = aliasRaw.replace('{', '{"y":2,"obj":{"a":{}},"present":null,"permission":{},')
    const changes = [visible, yPin, tomb('H'), pin('A', 'obj', 'a')]
    const reply = { ...result(raw, ['Y']), changes: [pin('H', ...path)] }
    expect(judge(raw, changes, ['Y'], reply).kind).toBe('reject')
  })

  it('copies only confirmed literal evidence, never interpreting empty segments as redaction', () => {
    const edits = subscribed('{}', { changes: [tomb('H'), tomb('K')] }).subscription_edits!
    const old = new Map([['K', ['a.b/c', '0']]])
    const row = pin('H', '')
    const next = nextKnownPaths(edits, old, [row, leaf('z')])!
    row.path.push('changed')
    expect(next.get('H')).toEqual([''])
    expect(old.has('H')).toBe(false)
    expect(next.get('K')).not.toBe(old.get('K'))
    expect(nextKnownPaths(edits, next, [tomb('H')])).toEqual(next)
    expect(nextKnownPaths(edits, next, [row])).toBeUndefined()
    expect(nextKnownPaths(edits, next, [pin('new', 'z')])).toBeUndefined()
    expect(nextKnownPaths(edits, old, [pin('H', 'a.b/c')])).toBeUndefined()
    expect(nextKnownPaths(edits, old, [pin('H', 'a.b/c', '0')])).toBeUndefined()
    expect(nextKnownPaths(edits, old, [pin('H', 'a.b/c', '0', 'x')])).toBeUndefined()
  })

  it('protects only proved roots and requires a readable, unique sent draft', () => {
    const raw = '{"x":2,"y":2,"z":9}'
    const ids = ['X', 'Y']
    const changes = [pin('X', 'x'), yPin]
    const reply = result('{"x":1,"y":1,"z":9}', ids)
    expect(judge(raw, changes, ids, reply).kind).toBe('apply')
    expect(judge(raw, changes, ids, reply, { draft: '{' }).kind).toBe('reject')
    expect(judge(raw, changes, ids, reply, { draft: '{"z":9,"z":9}' }).kind).toBe('reject')
    expect(judge(raw, changes, ids, result('{}', ids)).kind).toBe('reject')
    expect(judge(raw, [hidden], ['opaque'], result('{}', ['opaque'])).kind).toBe('apply')
  })

  // new: previous gate accepts the synthetic success. old: existing refusal.
  // ok: independent control. Never prime the dialog's evidence or history.
  async function bodyDialog(initial: ConfigFilesInfo, draft = initial.raw_text): Promise<ResetDialog> {
    const d = await resetDialog(initial, draft)
    // A red assertion must not leave a global shortcut handler in the next case.
    const unmount = vi.spyOn(d.wrapper, 'unmount')
    onTestFinished(() => {
      if (!unmount.mock.calls.length) d.wrapper.unmount()
    })
    expect(d.state().raw).toBe(draft)
    return d
  }

  const bodyReply = (raw: string, ids: string[], changes: ConfigChange[]): ConfigResetPreview => ({
    ...result(raw, ids),
    changes,
  })
  const addedRow = (row: ConfigChange): ConfigChange => ({ ...row, kind: 'added' })
  const anonymous = (...path: string[]): ConfigChange => ({ path, kind: 'set', blocked: false })
  const blocker = { ...addedRow(pin('A', 'a', 'n')), blocked: true }
  const conflictBase = '{"a":{"n":2},"old":1}'
  const kTomb = tomb('K')
  const aliasAdded = addedRow(pin('A', ...aliasPath))

  // A conflict status can predate the request. Only the action banner identifies
  // the failure; never dump the dialog or server text on a mismatch.
  function expectBodyError(
    wrapper: ResetDialog['wrapper'],
    reason: 'config_stale' | 'config_commit_unknown' | 'config_conflict' | 'invalid_reset',
  ): void {
    const key = `config.editor.subscription.${reason}`
    const expected = translate(key)
    expect(expected.trim().length > 0 && expected !== key).toBe(true)
    const reasons = ['config_stale', 'config_commit_unknown', 'config_conflict', 'invalid_reset']
    for (const other of reasons) {
      if (other !== reason) expect(expected !== translate(`config.editor.subscription.${other}`)).toBe(true)
    }
    const reconnect = translate('config.editor.reconnect')
    expect(expected !== reconnect && !wrapper.text().includes(reconnect)).toBe(true)
    const rawError = /refused|sensitive-|read-marker|Unconfirmed save|Configuration changed|Incomplete draft/
    expect(rawError.test(wrapper.text())).toBe(false)
    const banner = '.banner.error[role="alert"]'
    expect(wrapper.findAll(banner).length).toBe(1)
    const messages = wrapper.findAll(`${banner} > span:last-child`)
    expect(messages.length).toBe(1)
    expect(messages[0]!.element.textContent === expected).toBe(true)
  }

  function expectBodyRows(wrapper: ResetDialog['wrapper'], kinds: ConfigChange['kind'][]): void {
    const rows = wrapper.findAll('[role="listitem"]')
    expect(rows.length).toBe(kinds.length)
    expect(wrapper.findAll('[role="listitem"] .sub-error').length).toBe(0)
    kinds.forEach((kind, index) => {
      const pills = rows[index]!.findAll('.sub-pill')
      expect(pills.length).toBe(1)
      expect(pills[0]!.text() === translate(`config.editor.subscription.${kind}`)).toBe(true)
    })
  }

  async function bodyPreview(
    d: ResetDialog,
    index: number,
    target: string | string[],
    released: string[],
    reply: ConfigResetPreview,
    accept: boolean,
  ): Promise<void> {
    expect(d.wrapper.find('.banner.error').exists()).toBe(false)
    const before = await d.pick(index, reply, target, released)
    if (accept) {
      expect(d.wrapper.find('.banner.error').exists()).toBe(false)
      expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
      expect(d.state().raw).toBe(reply.raw_text)
      expect(d.state().marks).toHaveLength(reply.changes.length)
      expect(d.wrapper.text()).not.toContain('Copy your draft')
      // Also distinguish equal-text adoption from a silent no-op.
      expect(d.wrapper.text()).toContain('Undo reset')
    } else {
      expectBodyError(d.wrapper, 'config_stale')
      await d.rejected(before)
    }
    expect(d.notices.notices).toEqual([])
    expect(d.getConfigFiles).toHaveBeenCalledTimes(1)
  }

  // ok-rules/ok-integer/ok-payload test scope and token equality, not provenance:
  // with only Y, a new leaf absent in E would be added, not set. ok-segments lacks
  // intermediate parents (a hidden leaf delete would not erase them). ok-semantic
  // does not imply that a real splice rewrites unrelated tokens or formatting.
  it.each([
    'new-missing',
    'new-value',
    'new-visible',
    'new-anonymous',
    'new-remove',
    'new-again',
    'new-conflict',
    'new-unknown',
    'old-outside',
    'old-hidden-add',
    'ok-retained',
    'ok-reveal',
    'ok-conflict',
    'ok-conflict-hidden',
    'ok-unknown',
    'ok-null',
    'ok-false',
    'ok-zero',
    'ok-string',
    'ok-object',
    'ok-array',
    'ok-segments',
    'new-segments',
    'new-array-index',
    'new-array-order',
    'ok-semantic',
    'new-decimal',
    'new-rules',
    'ok-rules',
    'new-integer',
    'ok-integer',
    'new-payload',
    'ok-payload',
  ])('previewBodyUsesSentDraft: %s', async (scenario: string): Promise<void> => {
    const ok = scenario.startsWith('ok-')
    const name = scenario.slice(scenario.indexOf('-') + 1)
    if (name.startsWith('conflict')) {
      const initial = subscribed(conflictBase, { status: 'conflict', changes: [blocker, absent] })
      const draft = scenario === 'ok-conflict' ? '{"a":{"n":2},"old":1,"x":3}' : conflictBase
      const d = await bodyDialog(initial, draft)
      const reply =
        name === 'conflict-hidden'
          ? bodyReply('{"a":null,"new":1}', ['A'], [absent])
          : bodyReply('{"a":null,"new":1,"x":3}', ['A'], [shown])
      await bodyPreview(d, 0, 'A', [], reply, ok)
      return
    }
    if (name === 'again') {
      const d = await bodyDialog(subscribed('{"y":2}', { changes: [absent, kTomb, yPin] }), firstDraft)
      await bodyPreview(d, 2, 'Y', [], bodyReply(firstResult, ['Y'], [shown, kTomb]), true)
      await d.area().setValue('{"x":4,"y":1}')
      await bodyPreview(d, 1, 'K', ['Y'], bodyReply('{"x":3,"y":1,"z":1}', ['Y', 'K'], [shown]), false)
      return
    }
    if (name === 'unknown' || name === 'outside') {
      const outside = name === 'outside'
      const initial = subscribed('{"y":2}', { changes: [absent, outside ? yPin : kTomb] })
      const d = await bodyDialog(initial, ok ? firstDraft : initial.raw_text)
      const id = outside ? 'Y' : 'K'
      const raw = outside ? firstResult : '{"x":3,"y":2,"z":1}'
      await bodyPreview(d, 1, id, [], bodyReply(raw, [id], [shown]), ok)
      return
    }

    // Use the same root as Y so the existing sameOutside check is not the oracle.
    const agent = name === 'rules' || name === 'payload'
    let root = agent ? 'agent' : 'obj'
    let key = name === 'rules' ? 'permission' : 'x'
    if (name === 'integer') {
      root = 'mcp'
      key = 'timeout'
    }
    const parent = root === 'obj' ? [root] : [root, 'a']
    const path = [...parent, key]
    if (name === 'segments') path.push('a.b', '/', '', '0')
    if (name === 'array-index') path.push('0')
    const wrap = (y: number, value: string) => {
      const fields = `{"y":${y}${value ? `,"${key}":${value}` : ''}}`
      return `{"${root}":${root === 'obj' ? fields : `{"a":${fields}}`}}`
    }
    const pair: Record<string, [string, string]> = {
      missing: ['', '3'],
      visible: ['', '3'],
      anonymous: ['', '3'],
      value: ['4', '3'],
      remove: ['3', ''],
      retained: ['', ''],
      null: ['null', 'null'],
      false: ['false', 'false'],
      zero: ['0', '0'],
      string: ['""', '""'],
      object: ['{}', '{}'],
      array: ['[]', '[]'],
      segments: [
        ok ? '{"a.b":{"/":{"":{"0":false}}}}' : '{"a":{"b":{"/":{"":{"0":false}}}}}',
        '{"a.b":{"/":{"":{"0":false}}}}',
      ],
      'array-index': ['[1]', '{"0":1}'],
      'array-order': ['[1,2]', '[2,1]'],
      semantic: ['{"a":1e1,"b":2}', '{"b":2,"a":10}'],
      decimal: ['0.10000000000000001', '0.1'],
      rules: ['{"a":1e1,"b":2}', ok ? '{"a":10,"b":2}' : '{"b":2,"a":10}'],
      integer: ok ? ['1.0', '1e0'] : ['1', '1.0'],
      payload: [ok ? '1.0' : '1', '1.0'],
    }
    const [sent, returned] = pair[name] ?? ['3', '3']
    const disclosed = name === 'visible' || name === 'remove'
    const noId = root !== 'obj' || name === 'anonymous' || name === 'array-index'
    const y = pin('Y', ...parent, 'y')
    const h = pin('H', ...path)
    const changes = noId ? [y] : [disclosed ? h : absent, y]
    const d = await bodyDialog(subscribed(wrap(2, disclosed ? '2' : ''), { changes }), wrap(2, sent))
    if (name === 'hidden-add') {
      expect(d.wrapper.find('.banner.error').exists()).toBe(false)
      await d.wrapper.findAll('[role="listitem"] button')[2]!.trigger('click')
      await flushPromises()
      expectBodyError(d.wrapper, 'invalid_reset')
      expect(d.wrapper.text()).toContain('Cannot reset this selection')
      expect(d.previewConfigReset).not.toHaveBeenCalled()
      expect(d.saveConfigFile).not.toHaveBeenCalled()
      return
    }
    const savedRow = returned ? h : absent
    const row = noId ? anonymous(...path) : savedRow
    await bodyPreview(d, noId ? 0 : 1, 'Y', [], bodyReply(wrap(1, returned), ['Y'], [row]), ok)
  })

  const discardBody = (d: ResetDialog) => d.wrapper.get('.footer-actions button:first-child').trigger('click')
  async function rereadBody(d: ResetDialog, initial: ConfigFilesInfo): Promise<void> {
    await discardBody(d)
    d.getConfigFiles.mockResolvedValueOnce(initial)
    await d.wrapper.get('button[aria-label="Reload profile from disk"]').trigger('click')
    await flushPromises()
    expect(d.getConfigFiles.mock.calls.slice(1)).toEqual([[undefined, '/work']])
    expect(d.reloadConfig).not.toHaveBeenCalled()
    expect(d.state().raw).toBe(initial.raw_text)
  }

  function questionHandler(d: ResetDialog): () => void {
    const buttons = d.wrapper.findAllComponents({ name: 'DialogButton' })
    const accept = buttons.filter((b) => b.element.closest('.prompt-bar'))[1]!.vm.$.vnode.props!.onClick
    expect(typeof accept).toBe('function')
    return accept
  }

  it.each([
    'new-pin-set',
    'new-pin-added',
    'new-pin-set-save',
    'new-pin-added-save',
    'ok-pin-set-null',
    'ok-pin-added-save',
    'ok-pin-set-delete',
    'new-pin-added-delete',
    'new-pin-added-delete-save',
    'ok-pin-added-omit',
    'ok-pin-added-omit-save',
    'old-pin-set-same',
    'new-set',
    'new-added',
    'new-set-save',
    'new-added-save',
    'new-public',
    'new-public-save',
    'ok-added-rehide',
    'ok-added-edit',
    'ok-set-edit-save',
    'new-hide',
    'new-omit',
    'new-undo',
    'new-redo',
    'new-fork',
    'new-trim',
    'new-discard',
    'ok-read',
    'ok-fresh-id',
  ])('resetPutKindEvidence: %s', async (scenario: string): Promise<void> => {
    const ok = scenario.startsWith('ok-')
    const save = scenario.endsWith('-save')
    const added = scenario.includes('-added')
    if (scenario.includes('-pin-')) {
      const x = pin('X', 'n')
      const base = '{"n":2,"y":2}'
      const initial = subscribed(base, { changes: [added ? addedRow(x) : x, yPin] })
      if (scenario === 'old-pin-set-same') {
        const d = await bodyDialog(initial, `${base} `)
        await checkRevision(d, [addedRow(x), yPin], [], false, base)
        return
      }
      const remove = scenario.includes('-delete')
      const omit = scenario.includes('-omit')
      const n = scenario.endsWith('-null') ? null : 3
      const text = (y: number) => JSON.stringify(omit || remove ? { y } : { n, y })
      const d = await bodyDialog(initial, text(2))
      const reportAdded = ok ? added : !added
      const put = reportAdded ? addedRow(x) : x
      const rows = omit ? [] : [remove ? tomb('X') : put]
      if (save) await checkRevision(d, [...rows, yPin], [], ok)
      else await bodyPreview(d, 1, 'Y', [], bodyReply(text(1), ['Y'], rows), ok)
      return
    }

    const disclosed = scenario.includes('-public')
    const key = disclosed ? 'model' : 'x'
    const h = pin('H', key)
    const old = disclosed ? { ...absent, path: [key] } : absent
    const text = (value: number, y: number) => JSON.stringify({ [key]: disclosed ? `p/${value}` : value, y })
    const initial = subscribed('{"y":2}', { changes: [old, kTomb, yPin] })
    const d = await bodyDialog(initial, text(3, 2))
    const first = added ? addedRow(h) : h
    await bodyPreview(d, 2, 'Y', [], bodyReply(text(3, 1), ['Y'], [first, kTomb]), true)
    if (scenario === 'ok-fresh-id') {
      const raw = text(3, 7)
      await d.area().setValue(raw)
      const changes = [h, kTomb, pin('F', 'y')]
      d.saveConfigFile.mockResolvedValueOnce(subscribed(raw, { revision: 'r2', changes }))
      await shortcut('s')
      expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', raw, '/work', 'r1', ['Y']]])
      expect(d.notices.notices).toHaveLength(1)
      const reply = { ...bodyReply(firstResult, ['F'], [h, kTomb]), revision: 'r2' }
      d.previewConfigReset.mockResolvedValueOnce(reply)
      await d.wrapper.findAll('[role="listitem"] button')[2]!.trigger('click')
      await flushPromises()
      expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
      expect(d.previewConfigReset.mock.calls[1]).toEqual([
        'ref.json',
        'r2',
        raw,
        [],
        { kind: 'items', ids: ['F'], draft_paths: [] },
      ])
      expect(d.state().raw).toBe(firstResult)
      return
    }
    const edit = scenario.includes('-edit')
    if (edit) await d.area().setValue(text(4, 1))
    const flipped = added ? h : addedRow(h)
    const row = edit ? first : flipped
    if (save) {
      await checkRevision(d, [row, kTomb], ['Y'], ok)
      return
    }
    if (scenario === 'ok-added-rehide') {
      await d.area().setValue('{"y":1}')
      await bodyPreview(d, 1, 'K', ['Y'], bodyReply('{"y":1,"z":1}', ['Y', 'K'], [absent]), true)
      return
    }
    const omit = scenario === 'new-omit'
    if (omit || scenario === 'new-hide' || scenario === 'new-trim') {
      // Once an ordinary edit separates two resets, each consumes two of twenty steps.
      for (let i = 0; i < (scenario === 'new-trim' ? 11 : 1); i++) {
        await d.area().setValue(omit ? text(1, 3) : '{"y":3}')
        const reply = bodyReply(omit ? text(1, 1) : '{"y":1}', ['Y'], omit ? [kTomb] : [absent, kTomb])
        await bodyPreview(d, 2, ['y'], ['Y'], reply, true)
      }
      await d.area().setValue(text(4, 1))
    }
    const rewind = scenario === 'new-undo' || scenario === 'new-fork'
    if (rewind || scenario === 'new-redo') {
      await shortcut('z')
      expect(d.state().raw).toBe(firstDraft)
      if (scenario === 'new-redo') await shortcut('y')
      if (scenario === 'new-fork') await d.area().setValue(text(4, 2))
    }
    if (scenario === 'new-discard' || scenario === 'ok-read') {
      await discardBody(d)
      if (scenario === 'ok-read') {
        // Keep hello and the editor owner. Only the trusted r3 Get clears K.
        const fresh = subscribed(initial.raw_text, { revision: 'r3', changes: [old, kTomb, yPin] })
        d.getConfigFiles.mockResolvedValueOnce(fresh)
        await d.wrapper.get('button[aria-label="Reload and apply active configuration"]').trigger('click')
        await flushPromises()
        expect(d.reloadConfig).toHaveBeenCalledTimes(1)
        expect(d.getConfigFiles.mock.calls.slice(1)).toEqual([['ref.json', '/work']])
      }
      await d.area().setValue(text(4, 2))
    }
    const reset = rewind || scenario === 'new-discard' || scenario === 'ok-read'
    const raw = d.state().raw.replace('{', '{"z":1,')
    const reply = bodyReply(raw, reset ? ['K'] : ['Y', 'K'], reset ? [row, yPin] : [row])
    if (scenario === 'ok-read') {
      d.previewConfigReset.mockResolvedValueOnce({ ...reply, revision: 'r3' })
      await d.wrapper.findAll('[role="listitem"] button')[1]!.trigger('click')
      await flushPromises()
      expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
      expect(d.previewConfigReset.mock.calls[1]).toEqual([
        'ref.json',
        'r3',
        text(4, 2),
        [],
        { kind: 'items', ids: ['K'], draft_paths: [] },
      ])
      expect(d.saveConfigFile).not.toHaveBeenCalled()
      expect(d.state().raw).toBe(raw)
      expect(d.state().marks).toHaveLength(2)
    } else await bodyPreview(d, omit ? 0 : 1, 'K', reset ? [] : ['Y'], reply, ok)
  })

  // ok-cancel contrasts hypothetical upstreams. old-owner/old-late show no
  // installation and a clean reread, not the contents of evidence before Get.
  it.each([
    'ok-cancel',
    'new-confirm',
    'ok-confirm',
    'old-mutate-kind',
    'old-mutate-path',
    'old-owner',
    'old-late',
  ])('resetPutKindEvidence: question %s', async (scenario: string): Promise<void> => {
    const initial = subscribed('{"agent":{"a":{"can_spawn":false}},"y":2}', {
      changes: [aliasAdded, kTomb, absent, yPin],
    })
    const extra = scenario === 'old-mutate-path' ? ',"w":3' : ''
    const draft = `{"agent":{"a":{"can_spawn":false}},"x":3,"y":2${extra}}`
    const d = await bodyDialog(initial, draft)
    const ids = ['A', 'K']
    const reply = bodyReply(`{"agent":{"a":{"spawn":true}},"x":3,"y":2${extra}}`, ids, [shown, yPin])
    if (scenario === 'old-late') {
      let finish!: (preview: ConfigResetPreview) => void
      d.previewConfigReset.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
      await d.wrapper.get('[role="listitem"] button').trigger('click')
      await flushPromises()
      expect(d.previewConfigReset.mock.calls).toEqual([
        ['ref.json', 'r1', draft, [], { kind: 'items', ids: ['A'], draft_paths: [] }],
      ])
      d.connection.hello = { ...d.connection.hello! }
      finish(reply)
      await flushPromises()
    } else {
      expect(d.wrapper.find('.banner.error').exists()).toBe(false)
      const before = await d.pick(0, reply, 'A')
      expect(d.wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
      expect(d.wrapper.get('.prompt-bar').text()).not.toMatch(/spawn|"x"|"y"/)
      expect(d.state()).toEqual(before)
      const accept = questionHandler(d)
      if (scenario === 'old-owner') {
        d.connection.hello = { ...d.connection.hello! }
        accept()
        await flushPromises()
      } else {
        if (scenario === 'old-mutate-kind') reply.changes[0] = addedRow(shown)
        if (scenario === 'old-mutate-path') reply.changes[0] = pin('H', 'w')
        expect(d.wrapper.find('.banner.error').exists()).toBe(false)
        await d.answer(scenario !== 'ok-cancel')
        if (scenario.startsWith('old-mutate')) expectBodyError(d.wrapper, 'config_stale')
        else expect(d.wrapper.find('.banner.error').exists()).toBe(false)
        accept()
        await flushPromises()
        expect(d.previewConfigReset).toHaveBeenCalledTimes(1)
        if (scenario.startsWith('old-mutate')) {
          expectBodyError(d.wrapper, 'config_stale')
          await d.rejected(before)
          return
        }
        if (scenario === 'ok-cancel') expect(d.state()).toEqual(before)
        else {
          expect(d.state().raw).toBe(reply.raw_text)
          const next = bodyReply(
            '{"agent":{"a":{"spawn":true}},"x":3,"y":1}',
            ['A', 'K', 'Y'],
            [scenario === 'ok-confirm' ? shown : addedRow(shown)],
          )
          await bodyPreview(d, 1, 'Y', ids, next, scenario === 'ok-confirm')
          return
        }
      }
    }
    expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
    expect(d.state().raw).toBe(draft)
    expect(d.saveConfigFile).not.toHaveBeenCalled()
    if (scenario !== 'ok-cancel') {
      await rereadBody(d, initial)
      await d.area().setValue(draft)
    }
    const raw = '{"agent":{"a":{"can_spawn":false}},"x":3,"y":1}'
    await d.pick(3, bodyReply(raw, ['Y'], [aliasAdded, kTomb, addedRow(shown)]), 'Y')
    expect(d.state().raw).toBe(raw)
    expect(d.state().marks).toHaveLength(3)
    expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
  })

  it.each([
    'new-scalar',
    'new-scalar-save',
    'ok-parent',
    'ok-parent-save',
    'new-alone',
    'new-alone-save',
    'ok-public-missing-parent',
    'ok-hidden-missing-parent',
    'new-array',
    'new-empty',
    'new-empty-reverse',
    'new-empty-save',
    'new-empty-reverse-save',
    'ok-empty-only',
    'ok-missing',
    'new-two',
    'new-two-reverse',
    'new-two-save',
    'new-two-reverse-save',
    'new-equal',
    'old-duplicate',
    'new-known-save',
    'ok-unknown-save',
    'ok-releaf-save',
    'ok-atomic-save',
    'ok-alias-save',
    'new-rule',
    'new-rule-save',
    'new-model',
    'new-model-save',
    'ok-model-clear',
    'ok-model-clear-save',
    'new-retry',
    'new-retry-save',
    'ok-retry-clear',
    'ok-retry-clear-save',
    'ok-case',
    'new-case-clear',
    'ok-dot-save',
    'new-dot-clear-save',
    'new-fresh-clear-save',
    'ok-fresh-save',
    'ok-dynamic',
    'new-invisible',
    'ok-unreported',
    'ok-depth-64',
    'old-depth-65',
    'ok-depth-64-save',
    'old-depth-65-save',
    'old-duplicate-save',
    'new-resurrected-save',
  ])('resetResultPatchIsIndependent: %s', async (scenario: string): Promise<void> => {
    if (scenario === 'ok-public-missing-parent') {
      // Delete just max_delay, pin y, then refresh away retry. The saved
      // public tombstone survives the equal-anchor copy with both segments.
      const u = { ...tomb('U'), path: ['retry', 'max_delay'] }
      const d = await bodyDialog(subscribed('{"y":2}', { changes: [u, yPin] }))
      expectBodyRows(d.wrapper, ['removed', 'set'])
      expect(d.wrapper.findAll('.footer-actions button')).toHaveLength(1)
      await bodyPreview(d, 1, 'Y', [], bodyReply('{"y":1}', ['Y'], [u]), true)
      expectBodyRows(d.wrapper, ['removed'])
      expect(d.wrapper.get('[role="listitem"] > span:first-child').text() === 'retry.max_delay').toBe(true)
      expect(d.previewConfigReset).toHaveBeenCalledTimes(1)
      expect(d.wrapper.findAll('.footer-actions button')).toHaveLength(2)
      await checkRevision(d, [u], ['Y'], true)
      return
    }
    if (scenario === 'ok-hidden-missing-parent') {
      // Delete obj.n, pin y/z, refresh away obj. Learn H by adoption, not
      // by preloading its path. The retained anchor still uses the saved Remove.
      const z = pin('Z', 'z')
      const d = await bodyDialog(subscribed('{"y":2,"z":2}', { changes: [absent, yPin, z] }))
      expectBodyRows(d.wrapper, ['removed', 'set', 'set'])
      expect(d.wrapper.findAll('.footer-actions button')).toHaveLength(1)
      const draft = '{"y":2,"z":2,"obj":{"n":3}}'
      await d.area().setValue(draft)
      expect(d.state().raw).toBe(draft)
      expectBodyRows(d.wrapper, ['removed', 'set', 'set', 'added'])
      const first = bodyReply('{"y":1,"z":2,"obj":{"n":3}}', ['Y'], [addedRow(pin('H', 'obj', 'n')), z])
      await bodyPreview(d, 1, 'Y', [], first, true)
      expectBodyRows(d.wrapper, ['added', 'set'])
      await d.area().setValue('{"y":1,"z":2}')
      expect(d.state().raw).toBe('{"y":1,"z":2}')
      // The trailing temporary parent removal is not the target.
      expectBodyRows(d.wrapper, ['added', 'set', 'removed'])
      const ids = ['Y', 'Z']
      await bodyPreview(d, 1, 'Z', ['Y'], bodyReply('{"y":1,"z":1}', ids, [absent]), true)
      expectBodyRows(d.wrapper, ['removed'])
      const label = d.wrapper.get('[role="listitem"] > span:first-child').text()
      expect(label === translate('config.editor.subscription.item', { number: 1 })).toBe(true)
      expect(d.state().marks[0]!.includes('obj')).toBe(false)
      expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
      expect(d.wrapper.findAll('.footer-actions button')).toHaveLength(2)
      await checkRevision(d, [absent], ids, true)
      return
    }
    const ok = scenario.startsWith('ok-')
    const save = scenario.endsWith('-save')
    const name = scenario.split('-')[1]!
    const x = pin('X', 'obj', 'n')
    const parent = save ? pin('F', 'obj') : leaf('obj')
    const removed = tomb('X')
    if (name === 'known') {
      const initial = subscribed('{"obj":{},"y":2}', { changes: [absent, yPin] })
      const d = await bodyDialog(initial, '{"obj":{"n":3},"y":2}')
      const first = bodyReply('{"obj":{"n":3},"y":1}', ['Y'], [pin('H', 'obj', 'n')])
      await bodyPreview(d, 1, 'Y', [], first, true)
      await d.area().setValue('{"obj":{},"y":1}')
      await checkRevision(d, [absent, parent], ['Y'], false)
      return
    }
    // ok-missing only checks a known Remove under an absent parent. Unlike
    // ok-empty-only (obj still {}), dropping obj cannot copy the old child Put X:
    // the diff would remove obj itself without X, not preserve a child tombstone.
    let base: object = { obj: { n: 2 } }
    let body: object = { obj: 3 }
    let prior = [x]
    let rows = [removed, parent]
    if (name === 'depth') {
      const path = Array.from({ length: ok ? 64 : 65 }, () => 'k')
      base = {}
      body = path.slice(1).reduce<object>((node) => ({ k: node }), { k: 1 })
      prior = []
      rows = [addedRow(save ? pin('F', ...path) : anonymous(...path))]
    } else if (name === 'parent' || name === 'unknown') {
      rows = [parent]
      if (name === 'unknown') {
        prior = [absent]
        rows.push(absent)
      }
    } else if (name === 'alone' || name === 'array' || name === 'missing') {
      rows = [removed]
      if (name === 'array') body = { obj: [] }
      if (name === 'missing') body = {}
    } else if (name === 'empty' || name === 'equal') {
      body = { obj: {} }
      if (scenario === 'ok-empty-only') rows = [removed]
      if (name === 'equal') rows = [removed, { ...anonymous('obj', 'n'), kind: 'removed' }]
    } else if (name === 'two' || name === 'duplicate') {
      body = { obj: { n: 3 } }
      const duplicate = save ? pin('F', 'obj', 'n') : anonymous('obj', 'n')
      rows = [x, name === 'two' ? parent : duplicate]
    } else if (name === 'rule' || name === 'releaf' || name === 'resurrected') {
      // new-resurrected-save: U removing a present retry is not a fresh Put
      // missing its leaf. A resurrected retry re-diffs to a new leaf F.
      const key = name === 'rule' ? 'permission' : 'retry'
      base = {}
      prior = [{ ...tomb('U'), path: [key] }]
      body = { [key]: { max_delay: 2 } }
      rows = [save ? pin('F', key, 'max_delay') : anonymous(key, 'max_delay')]
      if (name === 'resurrected') rows = prior
    } else if (name === 'atomic') {
      prior = [parent]
      body = { obj: { n: 3 } }
      rows = [parent]
    } else if (name === 'alias') {
      base = { agent: { a: { spawn: true } } }
      body = { agent: { a: { can_spawn: false } } }
      prior = [pin('X', ...spawnPath)]
      rows = [removed, aliasAdded]
    } else if (['dynamic', 'invisible', 'unreported', 'fresh'].includes(name)) {
      base = name === 'invisible' ? {} : { x: 1 }
      body = {}
      prior = []
      rows = [{ ...(save ? pin('F', 'x') : leaf('x')), kind: 'removed' }]
      if (scenario === 'ok-fresh-save') rows = [tomb('F')]
      if (name === 'unreported') rows = []
    } else if (name !== 'scalar') {
      let key = name
      if (name === 'case') key = 'Model'
      if (name === 'dot') key = 'retry.max_delay'
      const retry = name === 'retry'
      const put = retry ? pin('X', 'retry', 'max_delay') : pin('X', key)
      base = retry ? { retry: { max_delay: 2 } } : { [key]: 'p/a' }
      body = retry ? { retry: {} } : {}
      prior = [put]
      rows = [scenario.includes('-clear') ? { ...put, kind: 'removed' } : removed]
    }
    if (scenario.includes('-reverse')) rows.reverse()
    const initial = subscribed(JSON.stringify({ ...base, y: 2 }), { changes: [...prior, yPin] })
    const d = await bodyDialog(initial, JSON.stringify({ ...body, y: 2 }))
    if (save) await checkRevision(d, [...rows, yPin], [], ok)
    else {
      const reply = bodyReply(JSON.stringify({ ...body, y: 1 }), ['Y'], rows)
      await bodyPreview(d, prior.length, 'Y', [], reply, ok)
    }
  })

  // Existing checkRevision(false) covers draft retention and locking, not cause.
  // Mirror the old shape failures through the store alongside a fresh-ID pair.
  it.each(['ok-fresh-leaf-save', 'new-fresh-missing-save', 'old-duplicate-save', 'old-depth-65-save'])(
    'resetResultPatchIsIndependent: wire %s',
    async (scenario: string): Promise<void> => {
      const valid = scenario === 'ok-fresh-leaf-save'
      let base = '{"obj":{}}'
      let draft = '{"obj":{"n":3}}'
      let prior: ConfigChange[] = []
      let changes = [addedRow(pin('F', 'obj', valid ? 'n' : 'm'))]
      if (scenario === 'old-duplicate-save') {
        const x = pin('X', 'obj', 'n')
        base = '{"obj":{"n":2},"y":2}'
        draft = '{"obj":{"n":3},"y":2}'
        prior = [x, yPin]
        changes = [x, pin('F', 'obj', 'n'), yPin]
      } else if (scenario === 'old-depth-65-save') {
        const path = Array.from({ length: 65 }, () => 'k')
        const body = path.slice(1).reduce<object>((node) => ({ k: node }), { k: 1 })
        base = '{"y":2}'
        draft = JSON.stringify({ ...body, y: 2 })
        prior = [yPin]
        changes = [addedRow(pin('F', ...path)), yPin]
      }
      const w = await openReadWire(subscribed(base, { changes: prior }))
      const hello = w.connection.hello
      const file = 'ref.json'
      const buttons = () => w.wrapper.findAll('.footer-actions button').length
      const marks = () => w.wrapper.findAll('[role="listitem"]').map((row) => row.text())
      const discard = () => w.wrapper.get('.footer-actions button:first-child').trigger('click')
      expect(w.value() === base && w.selected() === file && buttons() === 1).toBe(true)
      await w.area().setValue(draft)
      expect(w.value() === draft && !w.disabled() && buttons() === 2).toBe(true)
      expect(w.wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
      expect(w.notices.notices.length).toBe(0)
      const before = marks()
      w.idle()
      await shortcut('s')
      await w.reply(
        { op: 'save_config_file', file, expected_revision: 'r1', content: draft, release_ids: [] },
        { ok: true, result: subscribed(draft, { revision: 'r2', changes }) },
      )
      expect(w.selected() === file && w.value() === draft && w.connection.hello === hello).toBe(true)
      expect(w.wrapper.find('.prompt-bar').exists()).toBe(false)
      if (valid) {
        expect(w.wrapper.find('.banner.error').exists()).toBe(false)
        expect(buttons()).toBe(1)
        expect(w.notices.notices).toHaveLength(1)
        const notice = w.notices.notices[0]!
        expect(notice.level === 'info' && notice.repeats === 0).toBe(true)
        expect(notice.text === translate('config.editor.saved', { file })).toBe(true)
        expectBodyRows(w.wrapper, ['added'])
        await w.wrapper.get('[role="listitem"] button').trigger('click')
        await flushPromises()
        await w.reply(
          {
            op: 'preview_config_reset',
            file,
            expected_revision: 'r2',
            content: draft,
            release_ids: [],
            target: { kind: 'items', ids: ['F'], draft_paths: [] },
          },
          { ok: true, result: { ...result(base, ['F']), revision: 'r2' } },
        )
        expect(w.value() === base && buttons() === 2).toBe(true)
        expectBodyRows(w.wrapper, [])
        expect(w.wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
        expect(w.notices.notices).toHaveLength(1)
        expect(w.notices.notices[0]?.repeats).toBe(0)
        return
      }
      const reason = scenario === 'new-fresh-missing-save' ? 'config_stale' : 'config_commit_unknown'
      const locked = () => {
        expectBodyError(w.wrapper, reason)
        expect(w.value() === draft && w.selected() === file && isDeepStrictEqual(marks(), before)).toBe(true)
        expect(w.disabled() && buttons() === 2 && !(w.area().element as HTMLTextAreaElement).disabled).toBe(
          true,
        )
        expect(w.notices.notices.length).toBe(0)
        expect(w.wrapper.find('.prompt-bar').exists()).toBe(false)
      }
      locked()
      await shortcut('s')
      w.idle()
      locked()
      await discard()
      expect(w.value() === base && buttons() === 1).toBe(true)
      await w.area().setValue(`${draft} `)
      expect(w.value() === `${draft} ` && w.connection.hello === hello).toBe(true)
      expect(w.disabled() && buttons() === 2).toBe(true)
      await shortcut('s')
      w.idle()
      expect(w.notices.notices.length).toBe(0)
      await discard()
      w.idle()
      await w.reload()
      await w.reply(
        { op: 'get_config_files' },
        { ok: true, result: subscribed(base, { revision: 'r3', changes: prior }) },
      )
      expect(w.connection.hello === hello && w.selected() === file && w.value() === base).toBe(true)
      expect(w.wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
      await w.area().setValue(`${draft} `)
      expect(w.value() === `${draft} `).toBe(true)
      expect(!w.disabled() && buttons() === 2).toBe(true)
      expect(w.notices.notices.length).toBe(0)
      w.idle()
    },
  )

  // Shape-only limits: no rendering thousands of buttons or passing a 4097-row
  // Get through validEdits. The Web refusal predates the body checks.
  // ok-rows-4096 plus Y already needs 4097 pending rows; unlike Qt's direct
  // Save it is neither a UI dispatch nor a real server boundary control.
  it.each(['ok-prior-4096', 'old-prior-4097', 'ok-rows-4096', 'old-rows-4097'])(
    'resetResultPatchIsIndependent: judge %s',
    (scenario: string): void => {
      const prior = scenario.includes('-prior')
      const ok = scenario.startsWith('ok-')
      const keys = Array.from({ length: (ok ? 4096 : 4097) - Number(prior) }, (_, i) => String(i))
      const flat = Object.fromEntries(keys.map((key) => [key, 2]))
      const raw = JSON.stringify({ ...(prior ? flat : {}), y: 2 })
      const changes = prior ? [yPin, ...keys.map((key) => addedRow(pin(key, key)))] : [yPin]
      const draft = JSON.stringify({ ...(prior ? {} : flat), y: 2 })
      const rows = prior ? [] : keys.map((key) => addedRow(leaf(key)))
      const reply = bodyReply(JSON.stringify({ ...(prior ? {} : flat), y: 1 }), ['Y'], rows)
      const decision = judge(raw, changes, ['Y'], reply, {
        draft,
        marks: changes,
        known: new Map(),
        released: [],
        paths: [],
      })
      expect(decision.kind).toBe(ok ? 'apply' : 'reject')
    },
  )

  const liveC = addedRow(anonymous(...modelPath, 'reasoning', 'c'))

  it.each([
    'new-root',
    'new-root-after',
    'ok-root',
    'ok-root-after',
    'ok-root-no-row',
    'ok-suffix',
    'ok-edited-sibling',
    'ok-edited-other-parent',
    'ok-opaque',
    'new-equal',
    'new-ancestor',
    'new-child',
    'new-draft',
    'new-rules',
    'new-alias',
    'new-known',
    'ok-sibling',
    'ok-other-parent',
    'ok-released',
    'old-returned-id',
  ])('resetTargetCannotLeaveOperations: %s', async (scenario: string): Promise<void> => {
    if (scenario === 'ok-edited-sibling' || scenario === 'ok-edited-other-parent') {
      // Upstream caught up with Y. Edit just the other existing leaf.
      const sibling = scenario === 'ok-edited-sibling'
      const base = sibling ? '{"obj":{"y":2,"x":1}}' : '{"obj":{"y":2},"other":{"y":1}}'
      const draft = sibling ? '{"obj":{"y":2,"x":3}}' : '{"obj":{"y":2},"other":{"y":3}}'
      const path = sibling ? ['obj', 'x'] : ['other', 'y']
      const d = await bodyDialog(subscribed(base, { changes: [pin('Y', 'obj', 'y')] }))
      expectBodyRows(d.wrapper, ['set'])
      expect(d.wrapper.findAll('.footer-actions button')).toHaveLength(1)
      await d.area().setValue(draft)
      expect(d.state().raw).toBe(draft)
      expectBodyRows(d.wrapper, ['set', 'set'])
      await bodyPreview(d, 0, 'Y', [], bodyReply(draft, ['Y'], [anonymous(...path)]), true)
      expectBodyRows(d.wrapper, ['set'])
      await bodyPreview(d, 0, path, ['Y'], result(base, ['Y']), true)
      expectBodyRows(d.wrapper, [])
      expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
      expect(d.wrapper.findAll('.footer-actions button')).toHaveLength(2)
      await checkRevision(d, [], ['Y'], true)
      return
    }
    const ok = scenario.startsWith('ok-')
    // C4 preserves the supplied [A,H,B,Y] -> [Y,A,H,B]. A fresh Model diff
    // visits reasoning.a/b together before thinking: [A,B,H,Y] -> [Y,A,B,H].
    // Append hits in actual Get order, not button order or a new sort.
    if (scenario.includes('-root')) {
      const after = scenario.endsWith('-after')
      const initial = subscribed(twoLeaves(2, 2, after ? { y: 2 } : {}), {
        changes: after ? [...modelPins, yPin] : modelPins,
      })
      const d = await bodyDialog(initial)
      const fields = after ? { y: 1 } : {}
      if (after) await bodyPreview(d, 3, 'Y', [], bodyReply(twoLeaves(2, 2, fields), ['Y'], modelPins), true)
      const prior = after ? ['Y'] : []
      const withC = (n: number) => twoLeaves(n, n, fields).replace(`"b":${n}`, `"b":${n},"c":9`)
      if (!ok || scenario === 'ok-root-no-row') await d.area().setValue(withC(2))
      const ids = [...prior, 'A', 'H', 'B']
      const reply = bodyReply(ok ? twoLeaves(1, 1, fields) : withC(1), ids, ok ? [] : [liveC])
      expect(d.wrapper.find('.banner.error').exists()).toBe(false)
      const before = await d.pick(1, reply, 'H', prior)
      if (!ok) {
        expectBodyError(d.wrapper, 'config_stale')
        await d.rejected(before)
        return
      }
      expect(d.wrapper.get('.prompt-bar').text()).toContain('0 hidden and 2 visible')
      expect(d.wrapper.get('.prompt-bar').text()).not.toMatch(/thinking|reasoning/)
      expect(d.state()).toEqual(before)
      await d.answer(true)
      expect(d.wrapper.find('.banner.error').exists()).toBe(false)
      expect(d.state().raw).toBe(reply.raw_text)
      expect(d.previewConfigReset).toHaveBeenCalledTimes(after ? 2 : 1)
      await checkRevision(d, [], ids, true)
      return
    }
    // ok-suffix is a structural reverse-suffix probe only: E lacks provider;
    // thinking.b as H would conflict with the first reasoning.b writer B.
    if (scenario === 'ok-suffix') {
      // Establish B from disclosure rather than seeding a map. c rules out
      // the whole reverse root, but thinking.b can still explain the extra.
      const fields = modelRaw({ reasoning: { b: 2, c: 9 } })
      const base = subscribed('{"y":2}', { changes: [tomb('B'), absent, yPin] })
      const d = await bodyDialog(base, fields.replace('{', '{"y":2,'))
      const first = bodyReply(fields.replace('{', '{"y":1,'), ['Y'], [secondDeep, absent, liveC])
      await bodyPreview(d, 2, 'Y', [], first, true)
      const raw = modelRaw({ reasoning: { c: 9 } }).replace('{', '{"y":1,')
      const before = await d.pick(1, bodyReply(raw, ['Y', 'B', 'H'], [liveC]), 'H', ['Y'])
      expect(d.wrapper.get('.prompt-bar').text()).toContain('0 hidden and 1 visible')
      expect(d.state()).toEqual(before)
      await d.answer(true)
      expect(d.state().raw).toBe(raw)
      expect(d.state().marks).toHaveLength(1)
      return
    }
    if (scenario === 'ok-opaque') {
      const d = await bodyDialog(subscribed('{}', { changes: [absent, kTomb] }))
      await d.pick(1, result('{}', ['H', 'K']), 'K')
      expect(d.wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
      await d.answer(true)
      expect(d.state().marks).toEqual([])
      return
    }
    if (scenario === 'new-known') {
      const d = await bodyDialog(subscribed('{"y":2}', { changes: [absent, kTomb, yPin] }), firstDraft)
      await bodyPreview(d, 2, 'Y', [], bodyReply(firstResult, ['Y'], [shown, kTomb]), true)
      await bodyPreview(d, 0, 'H', ['Y'], bodyReply(firstResult, ['Y', 'H'], [leaf('x'), kTomb]), false)
      return
    }
    if (scenario === 'ok-released') {
      const z = pin('Z', 'z')
      const d = await bodyDialog(subscribed('{"y":2,"z":2}', { changes: [z, yPin] }))
      await bodyPreview(d, 1, 'Y', [], bodyReply('{"y":1,"z":2}', ['Y'], [z]), true)
      await d.area().setValue('{"y":3,"z":2}')
      await bodyPreview(d, 0, 'Z', ['Y'], bodyReply('{"y":3,"z":1}', ['Y', 'Z'], [leaf('y')]), true)
      await checkRevision(d, [pin('F', 'y')], ['Y', 'Z'], true)
      return
    }
    // ok-sibling/ok-other-parent only test incomparable paths: with E=D and
    // only Y, copying the root then filtering Y would leave no anonymous set.
    const path = ['obj', 'y']
    let selected = path
    let live = path
    let draft = '{"obj":{"y":2}}'
    if (scenario === 'new-ancestor') live = ['obj']
    if (scenario === 'new-child') selected = ['obj']
    if (scenario === 'new-alias') {
      selected = spawnPath
      live = aliasPath
      draft = aliasRaw
    }
    if (scenario === 'new-rules') {
      selected = ['tools']
      live = ['tools']
      draft = '{"tools":{"a":true}}'
    }
    if (scenario === 'ok-sibling') {
      live = ['obj', 'x']
      draft = '{"obj":{"y":2,"x":3}}'
    }
    if (scenario === 'ok-other-parent') {
      live = ['other', 'y']
      draft = '{"obj":{"y":2},"other":{"y":3}}'
    }
    const draftOnly = scenario === 'new-draft'
    let base = draft
    if (draftOnly) base = '{"obj":{"y":1}}'
    if (scenario === 'new-alias') base = '{"agent":{"a":{"spawn":true}}}'
    const y = pin('Y', ...selected)
    const d = await bodyDialog(subscribed(base, { changes: draftOnly ? [] : [y] }), draft)
    const rows = [scenario === 'old-returned-id' ? y : anonymous(...live)]
    await bodyPreview(d, 0, draftOnly ? path : 'Y', [], bodyReply(draft, draftOnly ? [] : ['Y'], rows), ok)
  })

  // Real store and encoder, synthetic WebSocket. Keep the older permutation
  // coverage too: it is not a new requirement to reject reordered replies.
  // Both [A,k0,k1,H] and [A,H,B,Y] are supplied ledgers, not inferred build order.
  it.each(['ok-siblings', 'ok-after-y'])(
    'resetTargetCannotLeaveOperations: wire %s',
    async (scenario: string): Promise<void> => {
      const after = scenario === 'ok-after-y'
      const base = after ? twoLeaves(2, 2, { y: 2 }) : modelRaw({ reasoning: { a: 2 } })
      const changes = after ? [...modelPins, yPin] : [deep, tomb('k0'), tomb('k1'), absent]
      const w = await openReadWire(subscribed(base, { changes }))
      const send = async (
        index: number,
        id: string,
        released: string[],
        content: string,
        reply: ConfigResetPreview,
      ) => {
        await w.wrapper.findAll('[role="listitem"] button')[index]!.trigger('click')
        await flushPromises()
        await w.reply(
          {
            op: 'preview_config_reset',
            file: 'ref.json',
            expected_revision: 'r1',
            content,
            release_ids: released,
            target: { kind: 'items', ids: [id], draft_paths: [] },
          },
          { ok: true, result: reply },
        )
      }
      const first = twoLeaves(2, 2, { y: 1 })
      if (after) await send(3, 'Y', [], base, bodyReply(first, ['Y'], modelPins))
      const ids = after ? ['Y', 'A', 'H', 'B'] : ['A', 'k0', 'k1', 'H']
      const raw = after ? twoLeaves(1, 1, { y: 1 }) : modelRaw({ reasoning: { a: 1, k0: 1, k1: 1 } })
      await send(after ? 1 : 3, 'H', after ? ['Y'] : [], after ? first : base, result(raw, ids))
      expect(w.wrapper.get('.prompt-bar').text()).toContain(
        after ? '0 hidden and 2 visible' : '2 hidden and 1 visible',
      )
      await w.wrapper.get('.prompt-bar button:last-child').trigger('click')
      await flushPromises()
      w.idle()
      expect(w.value()).toBe(raw)
      await shortcut('s')
      await w.reply(
        {
          op: 'save_config_file',
          file: 'ref.json',
          expected_revision: 'r1',
          content: raw,
          release_ids: ids,
        },
        { ok: true, result: subscribed(raw, { revision: 'r2', changes: [] }) },
      )
      expect(w.notices.notices).toHaveLength(1)
    },
  )

  // Empty/no-blocker conflicts are synthetic, not refresh histories.
  // ok-refusal injects a protocol rejection; ok-legacy-get starts after Legacy.
  it.each([
    'new-blocked',
    'new-no-blocker',
    'new-empty',
    'new-undo',
    'old-same',
    'old-preview-empty',
    'ok-preview',
    'ok-reedit',
    'ok-ready',
    'ok-equal',
    'ok-legacy-get',
  ])('conflictSaveNeedsReleases: %s', async (scenario: string): Promise<void> => {
    const mine = addedRow(pin('F', 'mine'))
    if (scenario === 'ok-legacy-get') {
      // Structural Get *after* a direct Legacy release of A. Client R starts empty.
      const d = await bodyDialog(subscribed(twoLeaves(1, 2), { changes: [absent, secondDeep] }))
      await d.pick(0, result(twoLeaves(1, 1), ['H', 'B']), 'H')
      expect(d.wrapper.get('.prompt-bar').text()).toContain('0 hidden and 1 visible')
      await d.answer(true)
      expect(d.state().raw).toBe(twoLeaves(1, 1))
      await checkRevision(d, [], ['H', 'B'], true)
      return
    }
    if (scenario === 'new-no-blocker' || scenario === 'ok-equal') {
      const equal = scenario === 'ok-equal'
      const base = subscribed('{"y":2}', { status: 'conflict', changes: [yPin] })
      const d = await bodyDialog(base, equal ? base.raw_text : '{"y":2,"mine":9}')
      if (equal) await bodyPreview(d, 0, 'Y', [], result(base.raw_text, ['Y']), true)
      await checkRevision(d, equal ? [] : [yPin, mine], equal ? ['Y'] : [], equal)
      return
    }
    if (scenario === 'new-empty' || scenario === 'ok-ready' || scenario.startsWith('old-')) {
      const ready = scenario === 'ok-ready'
      const base = subscribed('{}', { status: ready ? 'ready' : 'conflict', changes: [] })
      const d = await bodyDialog(base, scenario === 'old-same' ? '{ }' : '{"mine":9}')
      if (scenario === 'old-same') await checkRevision(d, [], [], false, '{}')
      else if (scenario === 'old-preview-empty')
        await bodyPreview(d, 0, ['mine'], [], result('{}', []), false)
      else await checkRevision(d, [mine], [], ready)
      return
    }
    const base = subscribed(conflictBase, { status: 'conflict', changes: [blocker, absent] })
    const draft = '{"a":{"n":2},"old":1,"mine":9}'
    const d = await bodyDialog(base, draft)
    if (scenario === 'new-blocked') {
      await checkRevision(d, [absent, mine], [], false)
      return
    }
    const raw = '{"a":null,"new":1,"mine":9}'
    await bodyPreview(d, 0, 'A', [], bodyReply(raw, ['A'], [absent, addedRow(leaf('mine'))]), true)
    const undo = scenario === 'new-undo'
    if (undo) {
      await shortcut('z')
      expect(d.state().raw).toBe(draft)
    } else if (scenario === 'ok-reedit') await d.area().setValue(raw.replace('9', '7'))
    await checkRevision(d, [absent, mine], undo ? [] : ['A'], !undo)
  })

  it.each(['ok-refusal', 'new-wrong-success'])(
    'conflictSaveNeedsReleases: wire %s',
    async (scenario: string): Promise<void> => {
      const initial = subscribed(conflictBase, { status: 'conflict', changes: [blocker, absent] })
      const w = await openReadWire(initial)
      const draft = '{"a":{"n":2},"old":1,"mine":9}'
      await w.area().setValue(draft)
      const write = { op: 'save_config_file', file: 'ref.json', expected_revision: 'r1' }
      const rows = [absent, addedRow(pin('F', 'mine'))]
      const success = (raw: string) => ({
        ok: true,
        result: subscribed(raw, { revision: 'r2', changes: rows }),
      })
      const wrong = scenario === 'new-wrong-success'
      const conflict = translate('config.editor.subscription.config_conflict')
      const status = w.wrapper.findAll('.sub-error[role="alert"] > span:last-child')
      expect(status.length === 1 && status[0]!.text() === conflict).toBe(true)
      expect(w.wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
      expect(!w.disabled() && w.value() === draft).toBe(true)
      await shortcut('s')
      await w.reply(
        { ...write, content: draft, release_ids: [] },
        wrong ? success(draft) : { ok: false, code: 'config_conflict', error: 'refused' },
      )
      expectBodyError(w.wrapper, wrong ? 'config_stale' : 'config_conflict')
      expect(w.selected() === 'ref.json' && !(w.area().element as HTMLTextAreaElement).disabled).toBe(true)
      expect(w.wrapper.find('.prompt-bar').exists()).toBe(false)
      expect(w.notices.notices).toEqual([])
      expect(w.value()).toBe(draft)
      expect(w.disabled()).toBe(wrong)
      if (wrong) {
        expect(w.wrapper.text()).toContain('Copy your draft')
        await shortcut('s')
        w.idle()
        return
      }
      await w.wrapper.get('[role="listitem"] button').trigger('click')
      await flushPromises()
      const raw = '{"a":null,"new":1,"mine":9}'
      await w.reply(
        {
          ...write,
          op: 'preview_config_reset',
          content: draft,
          release_ids: [],
          target: { kind: 'items', ids: ['A'], draft_paths: [] },
        },
        { ok: true, result: bodyReply(raw, ['A'], [absent, addedRow(leaf('mine'))]) },
      )
      expect(w.wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
      expect(w.notices.notices.length).toBe(0)
      expect(w.value()).toBe(raw)
      await shortcut('s')
      await w.reply({ ...write, content: raw, release_ids: ['A'] }, success(raw))
      expect(w.wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
      expect(w.notices.notices).toHaveLength(1)
    },
  )

  type BodyState = ReturnType<ResetDialog['state']>
  function atBodyStep(d: ResetDialog, step: BodyState): void {
    const state = d.state()
    expect(state.raw).toBe(step.raw)
    expect(state.marks).toEqual(step.marks)
    expect(state.selection).toEqual(step.selection)
    expect(d.wrapper.findAll('.topbar-right [role="radio"]')[1]!.attributes('aria-checked')).toBe('true')
  }

  // Marks are redacted. ok-zero/one/two probe release IDs by separate writable
  // Saves, not by inspecting hidden identities or a locked history stack.
  it.each(['new-preview', 'new-save', 'ok-zero', 'ok-one', 'ok-two'])(
    'resetBodyKeepsHistory: %s',
    async (scenario: string): Promise<void> => {
      const initial = subscribed('{"y":2}', { changes: [absent, kTomb, yPin] })
      const d = await bodyDialog(initial, firstDraft)
      const second = '{"x":3,"y":1,"z":1}'
      const ids = ['Y', 'K']
      const first = bodyReply(firstResult, ['Y'], [shown, kTomb])
      const next = bodyReply(second, ids, [shown])
      const zero = await d.pick(2, first, 'Y', [], [1, 2])
      const one = d.state()
      expect(one.raw).toBe(firstResult)
      expect(one.selection).toEqual([1, 2])
      expect(one.marks).toHaveLength(2)
      const beforeTwo = await d.pick(1, next, 'K', ['Y'], [3, 4])
      const two = d.state()
      expect(two.raw).toBe(second)
      expect(two.selection).toEqual([3, 4])
      expect(two.marks).toHaveLength(1)
      await shortcut('z')
      atBodyStep(d, beforeTwo)
      expect(d.state().selection).toEqual([3, 4])
      const middle = d.state()
      if (scenario === 'ok-one') {
        await checkRevision(d, [shown, kTomb], ['Y'], true)
        return
      }
      const locked = scenario.startsWith('new-')
      const save = scenario === 'new-save'
      const bad = addedRow(shown)
      const hello = d.connection.hello
      expect(d.wrapper.find('.banner.error').exists()).toBe(false)
      if (save) {
        expect(middle.history.includes(translate('config.editor.subscription.undo'))).toBe(true)
        expect(middle.history.includes(translate('config.editor.subscription.redo'))).toBe(true)
        // Deliberately keep both stacks and the pending switch until dispatch.
        d.saveConfigFile.mockResolvedValueOnce(
          subscribed(firstResult, { revision: 'r2', changes: [bad, kTomb] }),
        )
        await d.wrapper.get('select.profile-select').setValue('ref.json.1.bak')
        await d.wrapper.get('.prompt-bar button:last-child').trigger('click')
        await flushPromises()
        expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', firstResult, '/work', 'r1', ['Y']]])
        expect(d.wrapper.text()).toContain('Copy your draft')
      } else if (locked) {
        const before = await d.pick(1, bodyReply(second, ids, [bad]), 'K', ['Y'], [3, 4])
        expect(before).toEqual(middle)
        expectBodyError(d.wrapper, 'config_stale')
        await d.rejected(before)
      }
      expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
      expect(d.state()).toEqual(middle)
      expect(d.notices.notices).toEqual([])
      expect(d.getConfigFiles).toHaveBeenCalledTimes(1)
      if (save) {
        // Redo clears the action error and pending switch. Probe the lock first.
        const checkFirstFailure = () => {
          expectBodyError(d.wrapper, 'config_stale')
          expect(d.connection.hello === hello).toBe(true)
          expect((d.wrapper.get('select.profile-select').element as HTMLSelectElement).value).toBe('ref.json')
          expect(d.state()).toEqual(middle)
          atBodyStep(d, middle)
          expect(d.wrapper.findAll('.footer-actions button')).toHaveLength(2)
          expect(d.wrapper.get('.footer-actions button:last-child').attributes('disabled')).toBeDefined()
          expect((d.area().element as HTMLTextAreaElement).disabled).toBe(false)
          expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
          expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', firstResult, '/work', 'r1', ['Y']]])
          expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
          expect(d.getConfigFiles).toHaveBeenCalledTimes(1)
          expect(d.reloadConfig).not.toHaveBeenCalled()
          expect(d.selectConfigFile).not.toHaveBeenCalled()
          expect(d.notices.notices.length).toBe(0)
        }
        checkFirstFailure()
        await shortcut('s')
        checkFirstFailure()
      }
      const move = async (key: string, step: BodyState) => {
        await shortcut(key)
        atBodyStep(d, step)
        if (locked) {
          await shortcut('s')
          expect(d.saveConfigFile).toHaveBeenCalledTimes(Number(save))
          expect(d.getConfigFiles).toHaveBeenCalledTimes(1)
        }
      }
      await move('y', two)
      await move('y', two) // no step past the newest boundary
      await move('z', beforeTwo)
      await move('z', zero)
      await move('z', zero) // no step past the original draft
      if (scenario === 'ok-zero') {
        await checkRevision(d, [shown, kTomb, yPin], [], true)
        return
      }
      await move('y', one)
      await move('y', two)
      expect(d.previewConfigReset).toHaveBeenCalledTimes(scenario === 'new-preview' ? 3 : 2)
      if (!locked) {
        await checkRevision(d, [shown], ids, true)
        return
      }
      // Discard alone cannot unlock. After trusted Get a new save must not
      // carry Y/K or resume the earlier profile switch.
      await discardBody(d)
      await d.area().setValue(firstDraft)
      await shortcut('s')
      expect(d.saveConfigFile).toHaveBeenCalledTimes(Number(save))
      await rereadBody(d, subscribed(initial.raw_text, { revision: 'r3', changes: [absent, kTomb, yPin] }))
      await d.area().setValue(firstDraft)
      const fresh = subscribed(firstDraft, { revision: 'r4', changes: [shown, kTomb, yPin] })
      d.saveConfigFile.mockResolvedValueOnce(fresh)
      await shortcut('s')
      expect(d.saveConfigFile).toHaveBeenCalledTimes(Number(save) + 1)
      expect(d.saveConfigFile).toHaveBeenLastCalledWith('ref.json', firstDraft, '/work', 'r3', [])
      expect(d.getConfigFiles).toHaveBeenCalledTimes(2)
      expect(d.notices.notices).toHaveLength(1)
      expect(d.wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
    },
  )

  it.each(['ok-cancel', 'ok-confirm', 'ok-stale-ticket'])(
    'resetBodyKeepsHistory: question %s',
    async (scenario: string): Promise<void> => {
      const p = pin('P', 'p')
      const q = pin('Q', 'q')
      const initial = subscribed('{"agent":{"a":{"can_spawn":false}},"y":2,"p":2,"q":2}', {
        changes: [aliasAdded, kTomb, absent, yPin, p, q],
      })
      const raw = (left: number, right: number) =>
        `{"agent":{"a":{"can_spawn":false}},"x":3,"y":2,"p":${left},"q":${right}}`
      const d = await bodyDialog(initial, raw(2, 2))
      const rows = [aliasAdded, kTomb, shown, yPin]
      await d.pick(4, bodyReply(raw(1, 2), ['P'], [...rows, q]), 'P', [], [1, 2])
      expect(d.state().raw).toBe(raw(1, 2))
      const two = bodyReply(raw(1, 1), ['P', 'Q'], rows)
      const middle = await d.pick(4, two, 'Q', ['P'], [3, 4])
      const after = d.state()
      expect(after.raw).toBe(raw(1, 1))
      await shortcut('z')
      atBodyStep(d, middle)
      const branch = bodyReply(
        '{"agent":{"a":{"spawn":true}},"x":3,"y":2,"p":1,"q":2}',
        ['P', 'A', 'K'],
        [shown, yPin, q],
      )
      const ask = async () => {
        const before = await d.pick(0, branch, 'A', ['P'], [3, 4])
        expect(d.wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
        expect(d.state()).toEqual(before)
      }
      await ask()
      if (scenario === 'ok-stale-ticket') {
        const old = questionHandler(d)
        await d.answer(false)
        await ask()
        old()
        await flushPromises()
        expect(d.wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
        atBodyStep(d, middle)
      }
      if (scenario === 'ok-confirm') {
        const accept = d.wrapper.get('.prompt-bar button:last-child')
        await Promise.all([accept.trigger('click'), accept.trigger('click')])
        await flushPromises()
        expect(d.wrapper.find('.prompt-bar').exists()).toBe(false)
        const adopted = d.state()
        expect(adopted.raw).toBe(branch.raw_text)
        expect(adopted.marks).toHaveLength(3)
        await shortcut('y')
        atBodyStep(d, adopted)
        await shortcut('z')
        atBodyStep(d, middle)
        await shortcut('y')
        atBodyStep(d, adopted)
        expect(d.previewConfigReset).toHaveBeenCalledTimes(3)
        await checkRevision(d, [shown, yPin, q], ['P', 'A', 'K'], true)
      } else {
        await d.answer(false)
        atBodyStep(d, middle)
        await shortcut('y')
        atBodyStep(d, after)
        expect(d.previewConfigReset).toHaveBeenCalledTimes(scenario === 'ok-stale-ticket' ? 4 : 3)
        await checkRevision(d, rows, ['P', 'Q'], true)
      }
    },
  )

  // Here new means accepted (or offered for confirmation) even after the body gates.
  it.each([
    'new-d-scalar',
    'new-d-array',
    'new-d-null',
    'ok-d-parent',
    'ok-d-object',
    'new-opaque-sealed',
    'ok-opaque-open',
    'ok-opaque-descendant',
    'new-revive-whole',
    'new-revive-whole-save',
    'ok-revive-leaf',
    'ok-revive-leaf-save',
    'ok-revive-empty',
    'ok-revive-rules',
    'ok-revive-put',
    'ok-revive-set',
    'new-owner-set',
    'new-owner-set-save',
    'new-owner-added',
    'new-owner-added-save',
    'ok-owner',
    'ok-owner-save',
    'new-owner-known',
    'new-owner-known-save',
  ])('resetProjectionDelta: %s', async (scenario: string): Promise<void> => {
    const ok = scenario.startsWith('ok-')
    const save = scenario.endsWith('-save')
    const group = scenario.split('-')[1]
    const known = scenario.startsWith('new-owner-known')
    const fresh = (...path: string[]) => (save ? pin('F', ...path) : anonymous(...path))
    const z = pin('Z', 'z')
    let base: string
    let draft: string
    let after: string
    let initial: ConfigChange[]
    let rows: ConfigChange[]
    let target = 'Y'
    let released = ['Y']

    if (group === 'd') {
      // Replacing p with a scalar yields an anonymous Put at p, not a child op.
      base = '{"obj":{"p":{"n":2},"y":2}}'
      initial = [pin('X', 'obj', 'p', 'n'), pin('Y', 'obj', 'y')]
      let value = '3'
      if (scenario === 'new-d-array') value = '[]'
      if (scenario === 'new-d-null') value = 'null'
      if (scenario === 'ok-d-object') value = '{}'
      draft = `{"obj":{"p":${value},"y":2}}`
      const parent = scenario === 'ok-d-parent'
      after = parent ? '{"obj":{"p":3,"y":1}}' : '{"obj":{"p":{},"y":1}}'
      rows = [parent ? anonymous('obj', 'p') : tomb('X')]
    } else if (group === 'opaque') {
      // Capacity controls only: agent.b.hidden does not seal its siblings.
      base = '{}'
      initial = [absent, kTomb]
      target = 'K'
      released = ['H', 'K']
      rows = []
      if (scenario === 'ok-opaque-open') {
        draft = '{"mode":{},"provider":{},"mcp":{}}'
      } else if (scenario === 'ok-opaque-descendant') {
        draft = '{"agent":{"b":{"hidden":true}},"mode":{},"provider":{},"mcp":{}}'
        rows.push(addedRow(anonymous('agent', 'b', 'hidden')))
      } else {
        draft = '{"agent":{},"mode":{},"provider":{},"mcp":{}}'
        rows.push(addedRow(anonymous('agent')))
      }
      for (const key of ['mcp', 'mode', 'provider']) rows.push(addedRow(anonymous(key)))
      after = draft
    } else if (group === 'revive') {
      // Delete x, then refresh away x upstream. A nonempty plain object
      // splits into fresh leaves. Without refresh, scalar x:1 permits set.
      const rules = scenario === 'ok-revive-rules'
      const put = scenario === 'ok-revive-put'
      const whole = rules ? pin('U', 'tools') : shown
      let old = absent
      if (rules) old = { ...whole, kind: 'removed' }
      if (put) old = addedRow(whole)
      base = put ? '{"x":2,"y":2}' : '{"y":2}'
      initial = [old, yPin]
      let field = '"x":{"a":3}'
      if (rules) field = '"tools":{"t":true}'
      if (scenario === 'ok-revive-empty') field = '"x":{}'
      draft = `{${field},"y":2}`
      after = `{${field},"y":1}`
      const row = scenario.startsWith('ok-revive-leaf') ? fresh('x', 'a') : whole
      rows = [scenario === 'ok-revive-set' ? row : addedRow(row)]
    } else if (known) {
      base = '{"y":2,"z":2}'
      initial = [absent, yPin, z]
      draft = '{"x":4,"y":1,"z":2}'
      target = 'Z'
      released = ['Y', 'Z']
      after = '{"x":4,"y":1,"z":1}'
      rows = [fresh('x')]
    } else {
      // X need not survive, but a surviving operation at n must keep X.
      const x = pin('X', 'n')
      base = '{"n":2,"y":2}'
      initial = [x, yPin]
      draft = '{"n":3,"y":2}'
      after = '{"n":3,"y":1}'
      const row = ok ? x : fresh('n')
      rows = [scenario.startsWith('new-owner-added') ? addedRow(row) : row]
    }

    const d = await bodyDialog(subscribed(base, { changes: initial }))
    const { wrapper } = d
    const hello = d.connection.hello
    const prior = known ? ['Y'] : []
    expectBodyRows(
      wrapper,
      initial.map((row) => row.kind),
    )
    if (known) {
      // Learn H only by selecting Y and installing its response.
      const first = '{"x":3,"y":2,"z":2}'
      await d.area().setValue(first)
      expect(d.state().raw).toBe(first)
      const reply = bodyReply('{"x":3,"y":1,"z":2}', ['Y'], [shown, z])
      await bodyPreview(d, 1, 'Y', [], reply, true)
      expectBodyRows(wrapper, ['set', 'set'])
    }
    await d.area().setValue(draft)
    expect(d.state().raw).toBe(draft)
    expect(wrapper.find('.banner.error, .prompt-bar').exists()).toBe(false)
    expect(wrapper.findAll('.footer-actions button')).toHaveLength(2)
    expect(d.previewConfigReset).toHaveBeenCalledTimes(Number(known))
    expect(d.saveConfigFile).not.toHaveBeenCalled()
    const checkOwner = (reads = 1) => {
      expect(d.connection.hello === hello).toBe(true)
      expect((wrapper.get('select.profile-select').element as HTMLSelectElement).value).toBe('ref.json')
      expect(d.getConfigFiles).toHaveBeenCalledTimes(reads)
      expect(d.selectConfigFile).not.toHaveBeenCalled()
      expect(d.reloadConfig).not.toHaveBeenCalled()
      expect(wrapper.find('.prompt-bar').exists()).toBe(false)
    }
    if (save) {
      const before = d.state()
      const changes = [...rows, known ? z : yPin]
      const checkWrite = (reads = 1) => {
        checkOwner(reads)
        expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', draft, '/work', 'r1', prior]])
        expect(d.previewConfigReset).toHaveBeenCalledTimes(Number(known))
      }
      const disabled = () => wrapper.get('.footer-actions button:last-child').attributes('disabled')
      expect(disabled()).toBeUndefined()
      d.saveConfigFile.mockResolvedValueOnce(subscribed(draft, { revision: 'r2', changes }))
      await shortcut('s')
      checkWrite()
      if (ok) {
        expect(wrapper.find('.banner.error').exists()).toBe(false)
        expect(wrapper.findAll('.footer-actions button')).toHaveLength(1)
        expect(d.state().raw).toBe(draft)
        expectBodyRows(
          wrapper,
          changes.map((row) => row.kind),
        )
        expect(d.notices.notices).toHaveLength(1)
        const notice = d.notices.notices[0]!
        expect(notice.level === 'info' && notice.repeats === 0).toBe(true)
        expect(notice.text === translate('config.editor.saved', { file: 'ref.json' })).toBe(true)
        return
      }
      const locked = () => {
        expectBodyError(wrapper, 'config_stale')
        expect(d.state()).toEqual(before)
        expect(wrapper.findAll('.footer-actions button')).toHaveLength(2)
        expect(disabled()).toBeDefined()
        expect((d.area().element as HTMLTextAreaElement).disabled).toBe(false)
        expect(d.notices.notices).toEqual([])
      }
      locked()
      await shortcut('s')
      checkWrite()
      locked()
      await discardBody(d)
      expect(d.state().raw).toBe(base)
      await d.area().setValue(draft)
      expect(disabled()).toBeDefined()
      await shortcut('s')
      checkWrite()
      await rereadBody(d, subscribed(base, { revision: 'r3', changes: initial }))
      expectBodyRows(
        wrapper,
        initial.map((row) => row.kind),
      )
      await d.area().setValue(draft)
      expect(disabled()).toBeUndefined()
      expect(wrapper.find('.banner.error').exists()).toBe(false)
      expect(d.notices.notices).toEqual([])
      checkWrite(2)
      return
    }

    const reply = bodyReply(after, released, rows)
    if (group === 'opaque') {
      // Click only K, never the ambiguous draft additions. Even asking is
      // wrong when all four possible alias roots have surviving whole Puts.
      const before = await d.pick(1, reply, 'K')
      if (!ok) {
        expect(wrapper.find('.prompt-bar').exists()).toBe(false)
        expectBodyError(wrapper, 'config_stale')
        await d.rejected(before)
      } else {
        const pending = () => {
          expect(wrapper.findAll('.prompt-bar')).toHaveLength(1)
          expect(wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
          expect(wrapper.find('.banner.error').exists()).toBe(false)
          expect(d.state()).toEqual(before)
        }
        pending()
        const stale = questionHandler(d)
        await d.answer(false)
        expect(d.state()).toEqual(before)
        expect(wrapper.find('.banner.error').exists()).toBe(false)
        expect(await d.pick(1, reply, 'K')).toEqual(before)
        pending()
        stale()
        await flushPromises()
        pending()
        await d.answer(true)
        expect(d.state().raw).toBe(draft)
        expect(wrapper.text()).toContain('Undo reset')
      }
    } else {
      await bodyPreview(d, 1, target, prior, reply, ok)
    }
    checkOwner()
    expect(d.previewConfigReset).toHaveBeenCalledTimes(Number(known) + (group === 'opaque' && ok ? 2 : 1))
    expect(d.saveConfigFile).not.toHaveBeenCalled()
    expect(d.notices.notices).toEqual([])
    if (ok) {
      expect(wrapper.find('.banner.error').exists()).toBe(false)
      expectBodyRows(
        wrapper,
        rows.map((row) => row.kind),
      )
    }
  })

  it('keeps adopted ID path constraints beyond the history limit', async () => {
    const d = await reveal()
    for (let i = 0; i < 11; i++) {
      await d.area().setValue('{"y":3}')
      const reply = { ...result('{"y":1}', ['Y']), changes: [tomb('H'), tomb('K')] }
      await d.pick(2, reply, ['y'], ['Y'])
      expect(d.state().raw).toBe(reply.raw_text)
    }
    await d.rejected(await d.pick(1, result('{"y":1}', ['Y', 'H', 'K']), 'K', ['Y']))
    d.wrapper.unmount()
  })

  it('does not learn paths from a cancelled proposal', async () => {
    const initial = subscribed(aliasRaw.replace('{', '{"y":2,'), {
      changes: [visible, hidden, tomb('H'), yPin],
    })
    const raw = initial.raw_text.replace('{', '{"x":3,')
    const d = await resetDialog(initial, raw)
    const reply = { ...result(raw, ['known', 'opaque']), changes: [shown, yPin] }
    const before = await d.pick(0, reply, 'known')
    expect(d.wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
    await d.answer(false)
    expect(d.state()).toEqual(before)
    const other = raw.replace('"x"', '"z"')
    await d.area().setValue(other)
    const reset = result(other.replace('y":2', 'y":1'), ['Y'])
    reset.changes = [visible, hidden, pin('H', 'z')]
    await d.pick(3, reset, 'Y')
    expect(d.state().raw).toBe(reset.raw_text)
    d.wrapper.unmount()
  })

  it.each(['late', 'saved', 'rejected'])(
    'starts with fresh evidence after a new baseline: %s',
    async (kind) => {
      const initial = subscribed('{"y":2}', { changes: [tomb('H'), tomb('K'), yPin] })
      const d = kind === 'late' ? await resetDialog(initial, firstDraft) : await reveal()
      if (kind === 'late') {
        let finish!: (value: ConfigResetPreview) => void
        d.previewConfigReset.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
        await d.wrapper.findAll('[role="listitem"] button')[2]!.trigger('click')
        await flushPromises()
        expect(d.previewConfigReset.mock.calls[0]?.[4]).toEqual({
          kind: 'items',
          ids: ['Y'],
          draft_paths: [],
        })
        d.connection.hello = { ...d.connection.hello! }
        finish({ ...result(firstResult, ['Y']), changes: [shown, tomb('K')] })
        await flushPromises()
        expect(d.state().raw).toBe(firstDraft)
        expect(d.wrapper.text()).not.toContain('Undo reset')
      } else if (kind === 'rejected') {
        const reply = { ...result(firstResult, ['Y', 'K']), changes: [pin('H', 'z')] }
        await d.rejected(await d.pick(1, reply, 'K', ['Y']))
      } else {
        await d.wrapper.get('.footer-actions button:first-child').trigger('click')
        await d.area().setValue('{"y":2.0}')
        d.saveConfigFile.mockResolvedValueOnce(initial)
        await shortcut('s')
        expect(d.notices.notices[0]?.text).toContain('Only structural changes')
        d.saveConfigFile.mockClear()
      }
      if (kind !== 'saved') {
        d.getConfigFiles.mockResolvedValueOnce(initial)
        await d.wrapper.get('.footer-actions button:first-child').trigger('click')
        await d.wrapper.get('button[aria-label="Reload profile from disk"]').trigger('click')
        await flushPromises()
        expect(d.getConfigFiles).toHaveBeenCalledTimes(2)
        expect(d.reloadConfig).not.toHaveBeenCalled()
      }
      await d.area().setValue('{"z":3,"y":2}')
      const next = { ...result('{"z":3,"y":1}', ['Y']), changes: [pin('H', 'z'), tomb('K')] }
      await d.pick(2, next, 'Y')
      expect(d.state().raw).toBe(next.raw_text)
      d.wrapper.unmount()
    },
  )

  it.each(['valid', 'missing', 'move'])('keeps adopted ID path constraints: alias %s', async (kind) => {
    const initial = subscribed(aliasRaw.replace('{', '{"y":2,'), { changes: [visible, hidden, yPin] })
    const raw = '{"y":1,"agent":{"a":{"spawn":false}}}'
    const d = await resetDialog(initial, raw.replace('y":1', 'y":2'))
    const spawn = pin('opaque', 'agent', 'a', 'spawn')
    await d.pick(2, { ...result(raw, ['Y']), changes: [spawn] }, 'Y')
    expect(d.state().raw).toBe(raw)
    if (kind === 'move') {
      await d.area().setValue(raw.replace('y":1', 'y":3'))
      const reply = { ...result(raw, ['Y']), changes: [pin('opaque', ...aliasPath)] }
      await d.rejected(await d.pick(1, reply, ['y'], ['Y']))
    } else {
      const ids = kind === 'valid' ? ['Y', 'known', 'opaque'] : ['Y', 'opaque']
      const base = raw.replace('false', 'true')
      const before = await d.pick(0, result(base, ids), 'opaque', ['Y'])
      if (kind === 'missing') await d.rejected(before)
      else {
        expect(d.wrapper.get('.prompt-bar').text()).toContain('0 hidden and 1 visible')
        expect(d.state()).toEqual(before)
        await d.answer(true)
        expect(d.state().raw).toBe(base)
      }
    }
    d.wrapper.unmount()
  })

  it.each([
    ['"x":9', '"x":1', false],
    ['"x":9', '"x":9', true],
    ['', '"x":null', false],
    ['"x":null', '', false],
    ['"x":[1,2]', '"x":[2,1]', false],
    ['"permission":{"a":1,"b":2}', '"permission":{"b":2,"a":1}', false],
    ['"x":0.10000000000000001', '"x":0.1', false],
    ['"mcp":{"s":{"timeout":1}}', '"mcp":{"s":{"timeout":1.0}}', false],
    ['"agent":{"a":{"extra":1}}', '"agent":{"a":{"extra":1.0}}', false],
    ['"x":{"a":1.00e3,"b":2}', '"x":{ "b":2, "a":1000 }', true],
  ] as const)('protects unselected roots on the same basis #%#', async (left, right, valid) => {
    const draft = left ? `{"n":2,${left}}` : '{"n":2}'
    const raw = right ? `{"n":1,${right}}` : '{"n":1}'
    const d = await resetDialog(subscribed('{"n":2,"x":1}', { changes: [pin('N', 'n')] }), draft)
    const reply = result(raw, ['N'])
    if (valid) reply.changes = [leaf('x')]
    const before = await d.pick(0, reply, 'N')
    if (valid) {
      expect(d.state().raw).toBe(raw)
      expect(d.wrapper.text()).toContain('Undo reset')
    } else await d.rejected(before)
    d.wrapper.unmount()
  })

  it('protects unselected roots on the same basis before offering an alias release', async () => {
    const raw = aliasRaw.replace('{', '{"x":9,')
    const d = await resetDialog(subscribed(raw, { changes: [visible, hidden] }))
    await d.rejected(await d.pick(0, result(aliasRaw, ['known', 'opaque']), 'known'))
    d.wrapper.unmount()
  })

  it.each(['move', 'same', 'retained', 'omitted', 'hidden'])(
    'checks binding and retained paths before accepting a revision: revealed %s',
    async (kind) => {
      const d = await reveal()
      const valid = !['move', 'same'].includes(kind)
      if (kind === 'hidden') await d.area().setValue('{"y":1}')
      if (kind === 'omitted') await d.area().setValue('{"x":1,"y":1}')
      const raw = d.state().raw
      const changes = [tomb('K')]
      if (kind !== 'omitted') changes.push(kind === 'hidden' ? tomb('H') : pin('H', valid ? 'x' : 'y'))
      const reply = subscribed(raw, { revision: kind === 'same' ? 'r1' : 'r2', changes })
      d.saveConfigFile.mockResolvedValueOnce(reply)
      await d.wrapper.get('select.profile-select').setValue('ref.json.1.bak')
      await d.wrapper.get('.prompt-bar button:last-child').trigger('click')
      await flushPromises()
      if (!valid) {
        expect(d.wrapper.text()).toContain('Copy your draft')
        expect(d.wrapper.text()).toContain('Undo reset')
        expect(d.state().raw).toBe(raw)
        await shortcut('s')
      }
      expect(d.saveConfigFile.mock.calls).toEqual([['ref.json', raw, '/work', 'r1', ['Y']]])
      expect(d.getConfigFiles).toHaveBeenCalledTimes(valid ? 2 : 1)
      expect(d.notices.notices).toHaveLength(valid ? 1 : 0)
      if (!valid) {
        await d.wrapper.get('.footer-actions button:first-child').trigger('click')
        await d.wrapper.get('button[aria-label="Reload profile from disk"]').trigger('click')
        await flushPromises()
        expect(d.getConfigFiles.mock.calls.slice(1)).toEqual([[undefined, '/work']])
        expect(d.saveConfigFile).toHaveBeenCalledTimes(1)
        expect(d.notices.notices).toEqual([])
      }
      d.wrapper.unmount()
    },
  )

  it.each([
    'move',
    'same',
    'url',
    'name',
    'auto',
    'interval',
    'startup',
    'subscribe',
    'unlink',
    'timestamps',
  ])('checks binding and retained paths before accepting a revision: %s', async (kind) => {
    const base = '{"n":2,"m":1,"k":1}'
    const draft = base.replace('k":1', 'k":3')
    const local = (raw: string) => makeInfo({ raw_text: raw, parsed: JSON.parse(raw) })
    const initial = kind === 'subscribe' ? local(base) : subscribed(base, { changes: [pin('X', 'n')] })
    const d = await resetDialog(initial, draft)
    const moved = kind === 'move' || kind === 'same'
    const changes = [pin('X', moved ? 'm' : 'n'), pin('K', 'k')]
    const reply = subscribed(draft, { revision: kind === 'same' ? 'r1' : 'r2', changes })
    const sub = reply.files[0]!.subscription!
    if (kind === 'url') sub.url += '/'
    if (kind === 'name') sub.name = ''
    if (kind === 'auto') sub.auto_update = false
    if (kind === 'interval') sub.interval_minutes++
    if (kind === 'startup') sub.update_on_startup = false
    if (kind === 'timestamps') Object.assign(sub, { last_checked_at: 1, last_updated_at: 2, last_error: 'x' })
    d.saveConfigFile.mockResolvedValueOnce(kind === 'unlink' ? local(draft) : reply)
    await shortcut('s')
    if (kind === 'timestamps') expect(d.notices.notices).toHaveLength(1)
    else {
      expect(d.state().raw).toBe(draft)
      expect(d.wrapper.text()).toContain('Copy your draft')
      expect(d.notices.notices).toEqual([])
      await shortcut('s')
    }
    expect(d.saveConfigFile).toHaveBeenCalledTimes(1)
    expect(d.saveConfigFile.mock.calls[0]?.slice(3)).toEqual(kind === 'subscribe' ? [] : ['r1', []])
    d.wrapper.unmount()
  })

  it.each([0, 1])('cannot settle a new prompt with old callbacks #%#', async (index) => {
    const d = await resetDialog(subscribed(aliasRaw, { changes: [visible, hidden] }))
    const reply = result('{"agent":{"a":{"spawn":true}}}', ['known', 'opaque'])
    await d.pick(0, reply, 'known')
    // Retain the handler value, not an element whose listener can be patched.
    const buttons = d.wrapper.findAllComponents({ name: 'DialogButton' })
    const old = buttons.filter((b) => b.element.closest('.prompt-bar'))[index]!.vm.$.vnode.props!.onClick
    expect(typeof old).toBe('function')
    await d.answer(false)
    const before = await d.pick(0, reply, 'known')
    old()
    await flushPromises()
    expect(d.wrapper.get('.prompt-bar').text()).toContain('1 hidden and 0 visible')
    expect(d.state()).toEqual(before)
    await d.answer(true)
    expect(d.state().raw).toBe(reply.raw_text)
    expect(d.previewConfigReset).toHaveBeenCalledTimes(2)
    d.wrapper.unmount()
  })

  it.each(
    [
      ['n'],
      ['model'],
      ['permission'],
      ['agent', 'a', 'tools'],
      ['agent', 'a', 'can_spawn', 'child'],
      ['x', 'a', 'can_spawn'],
      ['provider', 'p.options', 'baseURL'],
      ['mcp', 's', 'env', 'key'],
    ].map((path) => ({ path })),
  )('rejects unrelated hidden releases #%#', async ({ path }) => {
    const raw = path.reduceRight((value, key) => `{${JSON.stringify(key)}:${value}}`, 'false')
    const initial = subscribed(raw, { changes: [{ ...visible, path }, hidden] })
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

  it.each(['possible', 'occupied', 'excess'])(
    'counts only available baseURL aliases #%#',
    async (scenario) => {
      const options = scenario === 'occupied' ? { baseURL: 'a', base_url: 'b' } : { baseURL: 'a' }
      const raw = JSON.stringify({ provider: { 'p.q': { options } } })
      const path = ['provider', 'p.q', 'options', 'baseURL']
      const changes = [{ ...visible, path }, hidden, { ...hidden, id: 'third' }]
      if (scenario === 'excess') changes.push({ ...hidden, id: 'fourth' })
      const { wrapper, previewConfigReset } = await setup(subscribed(raw, { changes }))
      previewConfigReset.mockResolvedValueOnce(
        result(
          '{}',
          changes.map((item) => item.id),
        ),
      )
      await wrapper.get('[role="listitem"] button').trigger('click')
      await flushPromises()
      expect(previewConfigReset).toHaveBeenCalledTimes(1)
      if (scenario === 'possible') {
        expect(wrapper.get('.prompt-bar').text()).toContain('2 hidden and 0 visible')
        await wrapper.get('.prompt-bar button:first-child').trigger('click')
      } else expect(wrapper.text()).toContain('Copy your draft')
      expect(wrapper.text()).not.toContain('Undo reset')
      wrapper.unmount()
    },
  )

  it.each(['unrelated', 'multiple', 'valid', 'child'])('checks reverse aliases #%#', async (scenario) => {
    let path = aliasPath
    if (scenario === 'unrelated') path = ['n']
    if (scenario === 'child') path = [...aliasPath, 'x']
    const changes = [hidden, { ...visible, path }]
    if (scenario === 'multiple') changes.push({ ...visible, id: 'third', path: ['mcp', 'a', 'env'] })
    let raw = scenario === 'child' ? aliasRaw.replace('false', '{"x":false}') : aliasRaw
    if (scenario === 'unrelated') raw = '{"n":1}'
    if (scenario === 'multiple') raw = raw.replace('{', '{"mcp":{"a":{"env":{}}},')
    const { wrapper, previewConfigReset, saveConfigFile } = await setup(subscribed(raw, { changes }))
    previewConfigReset.mockResolvedValueOnce(
      result(
        '{}',
        changes.map((item) => item.id),
      ),
    )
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
    const reply = result('{"agent":{"sensitive-data":true}}', ['known', 'opaque'])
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
    previewConfigReset.mockResolvedValueOnce(result('{"delay":9}', ['pin', 'wait']))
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
