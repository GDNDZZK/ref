import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createAppI18n } from '../../i18n/index.ts'
import { RefError } from '../../net/connection.ts'
import type { ConfigFilesInfo } from '../../proto/generated'
import { useConnectionStore } from '../../stores/connection.ts'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useWorkspaceStore } from '../../stores/workspace.ts'
import { useNoticesStore } from '../../stores/notices.ts'
import { useUpdateStore } from '../../stores/update.ts'
import ConfigDialog from './ConfigDialog.vue'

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
      },
      {
        file: 'ref.json.1.bak',
        active: false,
        exists: true,
        label: 'Personal',
        summary: '1 provider · openai/gpt-5',
        modified_at: 900,
        size: 120,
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

describe('ConfigDialog', () => {
  let pinia = createPinia()

  beforeEach(() => {
    pinia = createPinia()
    setActivePinia(pinia)
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  })

  afterEach(() => {
    document.body.innerHTML = ''
    vi.unstubAllGlobals()
  })

  async function setup(initial = makeInfo(), section?: 'providers' | 'agents' | 'mcp') {
    const connection = useConnectionStore()
    const dialogs = useDialogsStore()
    const notices = useNoticesStore()
    const workspace = useWorkspaceStore()
    workspace.cwd = '/work'

    const getConfigFiles = vi.spyOn(connection, 'getConfigFiles').mockImplementation(async (file) => {
      if (!file || file === initial.selected_file) return initial
      return makeInfo({
        selected_file: file,
        raw_text: '{\n  "$name": "Personal"\n}\n',
        parsed: { $name: 'Personal' },
      })
    })
    const saveConfigFile = vi
      .spyOn(connection, 'saveConfigFile')
      .mockImplementation(async (file, content) =>
        makeInfo({ selected_file: file, raw_text: content, parsed: JSON.parse(content) }),
      )
    const createConfigFile = vi
      .spyOn(connection, 'createConfigFile')
      .mockResolvedValue(makeInfo({ raw_text: '{\n  "$name": "Lab"\n}\n', parsed: { $name: 'Lab' } }))
    const selectConfigFile = vi.spyOn(connection, 'selectConfigFile').mockResolvedValue(initial)
    const deleteConfigFile = vi.spyOn(connection, 'deleteConfigFile').mockResolvedValue(initial)
    const reloadConfig = vi.spyOn(connection, 'reloadConfig').mockResolvedValue({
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

    dialogs.open({ kind: 'config', section })
    const wrapper = mount(ConfigDialog, {
      props: { section },
      attachTo: document.body,
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    await flushPromises()
    return {
      wrapper,
      dialogs,
      notices,
      getConfigFiles,
      saveConfigFile,
      createConfigFile,
      selectConfigFile,
      deleteConfigFile,
      reloadConfig,
    }
  }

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
    expect(wrapper.text()).toContain('newest backup will become active')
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
      'Created backup profile ref.json.2.bak (active config unchanged)',
    )

    // Saving the backup profile shows backup-specific toast
    notices.clear()
    await wrapper.get('input[placeholder="e.g. Work, Local"]').setValue('Lab Edited')
    await wrapper
      .findAll('.footer-actions button')
      .find((b) => b.text() === 'Save')!
      .trigger('click')
    await flushPromises()
    expect(notices.notices.map((n) => n.text)).toEqual(['Saved backup profile ref.json.2.bak'])

    // Reload button refreshes current backup view (or falls back to active ref.json if backup disappeared)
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
    expect(getConfigFiles).toHaveBeenCalledWith('ref.json.2.bak', '/work')
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.releasesIncludePrerelease).toBeNull()
    expect(notices.notices.map((n) => n.text)).toEqual(['Configuration reloaded'])

    notices.clear()
    getConfigFiles.mockRejectedValueOnce(
      new RefError('Config profile not found: ref.json.2.bak', 'not_found'),
    )
    getConfigFiles.mockResolvedValueOnce(makeInfo())
    await reloadBtn.trigger('click')
    await flushPromises()
    expect(getConfigFiles).toHaveBeenLastCalledWith(undefined, '/work')
    expect(wrapper.get('.file-path').text()).toBe('/home/user/.config/ref/ref.json')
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
})
