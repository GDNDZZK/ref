import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { describe, expect, it, vi } from 'vitest'
import { reactive } from 'vue'
import type { SlashCommand } from '../composer/completion.ts'
import { PromptHistory } from '../composer/history.ts'
import { SessionComposer } from '../composer/sessionComposer.ts'
import type { ComposerApi, ComposerHost } from '../composer/sessionComposer.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { info, userMessage } from '../model/testMessages.ts'
import type { Message, SessionInfo } from '../proto/generated'
import { useConnectionStore } from '../stores/connection.ts'
import { useDialogsStore } from '../stores/dialogs.ts'
import Composer from './Composer.vue'
import { useWorkspaceStore } from '../stores/workspace.ts'

const COMMANDS: SlashCommand[] = [
  { name: 'undo', aliases: [], title: 'Undo the last prompt', requiresArgs: false, custom: false },
  { name: 'rename', aliases: [], title: 'Rename the session', requiresArgs: true, custom: false },
]

function setup(
  options: {
    busy?: boolean
    queued?: Message[]
    history?: string[]
    attached?: boolean
    extraCommands?: SlashCommand[]
    model?: SessionInfo['model']
  } = {},
) {
  const api = {
    prompt: vi.fn<ComposerApi['prompt']>(async () => ({ queued: false, message_id: 'm1' })),
    shell: vi.fn<ComposerApi['shell']>(async () => {}),
    removeQueued: vi.fn<ComposerApi['removeQueued']>(async () => ({ removed: false, text: '', images: [] })),
    listFiles: vi.fn<ComposerApi['listFiles']>(async () => []),
    listDirs: vi.fn<NonNullable<ComposerApi['listDirs']>>(async (path) => ({
      path,
      dirs: ['src', 'docs'],
      files: [],
    })),
    listBinaries: vi.fn<NonNullable<ComposerApi['listBinaries']>>(async () => ['cargo', 'cargo-fmt']),
    completeShell: vi.fn<NonNullable<ComposerApi['completeShell']>>(async () => []),
    expandCommand: vi.fn<ComposerApi['expandCommand']>(async () => ''),
  }
  const host: ComposerHost = {
    sessionId: 's1',
    api: () => api,
    history: { history: new PromptHistory(options.history ?? []), push: () => {} },
    cwd: () => '/work',
    isBusy: () => options.busy ?? false,
    hasDelayedTool: () => false,
    slashCommands: () => [...COMMANDS, ...(options.extraCommands ?? [])],
    runSlash: vi.fn(async () => {}),
    abort: vi.fn(async () => {}),
    attachIfDeferred: vi.fn(async () => {}),
    toast: () => {},
    reportError: () => {},
  }
  const composer = new SessionComposer(host)
  // The parts of a ChatSession the box reads.
  const session = reactive({
    id: 's1',
    busy: options.busy ?? false,
    queued: options.queued ?? [],
    info: info({ id: 's1', ...(options.model ? { model: options.model } : {}) }),
  }) as unknown as ChatSession
  const pinia = createPinia()
  const wrapper = mount(Composer, {
    props: { session, composer },
    global: { plugins: [pinia, createAppI18n(['en'])] },
    attachTo: options.attached ? document.body : undefined, // focus needs the box in the document
  })
  return { wrapper, api, host, composer, pinia }
}

type Wrapper = ReturnType<typeof setup>['wrapper']

async function type(wrapper: Wrapper, text: string) {
  const area = wrapper.get('textarea')
  await area.setValue(text)
  ;(area.element as HTMLTextAreaElement).setSelectionRange(text.length, text.length)
}

async function press(wrapper: Wrapper, key: string, init: KeyboardEventInit = {}) {
  await wrapper.get('textarea').trigger('keydown', { key, ...init })
  await flushPromises()
}

function value(wrapper: Wrapper): string {
  return (wrapper.get('textarea').element as HTMLTextAreaElement).value
}

describe('Composer', () => {
  it('takes the focus when the composer is asked to', async () => {
    const { wrapper, composer } = setup({ attached: true })
    expect(document.activeElement).not.toBe(wrapper.get('textarea').element)
    composer.requestFocus()
    await flushPromises()
    expect(document.activeElement).toBe(wrapper.get('textarea').element)
    wrapper.unmount()
  })

  it('sends on Enter and clears the input', async () => {
    const { wrapper, api } = setup()
    await type(wrapper, 'hello')
    await press(wrapper, 'Enter')
    expect(api.prompt).toHaveBeenCalledWith('s1', 'hello', [])
    expect(wrapper.emitted('submitted')).toHaveLength(1)
    expect(value(wrapper)).toBe('')
  })

  it('keeps the line break on Shift+Enter', async () => {
    const { wrapper, api } = setup()
    await type(wrapper, 'hello')
    await press(wrapper, 'Enter', { shiftKey: true })
    expect(api.prompt).not.toHaveBeenCalled()
  })

  it('does not send while an input method is composing', async () => {
    const { wrapper, api } = setup()
    await type(wrapper, 'ni')
    await press(wrapper, 'Enter', { isComposing: true })
    expect(api.prompt).not.toHaveBeenCalled()
  })

  it('prevents Enter from inserting a newline while an IME is composing without preventing Process', async () => {
    const { wrapper, api } = setup()
    await type(wrapper, 'ni')
    const area = wrapper.get('textarea').element

    const composingEnter = new KeyboardEvent('keydown', {
      key: 'Enter',
      isComposing: true,
      bubbles: true,
      cancelable: true,
    })
    area.dispatchEvent(composingEnter)
    await flushPromises()
    expect(composingEnter.defaultPrevented).toBe(true)
    expect(api.prompt).not.toHaveBeenCalled()

    const ime229Enter = new KeyboardEvent('keydown', {
      key: 'Enter',
      keyCode: 229,
      bubbles: true,
      cancelable: true,
    })
    area.dispatchEvent(ime229Enter)
    await flushPromises()
    expect(ime229Enter.defaultPrevented).toBe(true)
    expect(api.prompt).not.toHaveBeenCalled()

    const imeProcess = new KeyboardEvent('keydown', {
      key: 'Process',
      keyCode: 229,
      bubbles: true,
      cancelable: true,
    })
    area.dispatchEvent(imeProcess)
    await flushPromises()
    expect(imeProcess.defaultPrevented).toBe(false)
    expect(api.prompt).not.toHaveBeenCalled()
  })

  it('does not send blank text', async () => {
    const { wrapper, api } = setup()
    await type(wrapper, '  \n ')
    await press(wrapper, 'Enter')
    expect(api.prompt).not.toHaveBeenCalled()
    expect(wrapper.emitted('submitted')).toBeUndefined()
  })

  it('stops, not sends, from the button while busy', async () => {
    const { wrapper, api, host } = setup({ busy: true })
    await wrapper.get('button.send').trigger('click')
    expect(host.abort).toHaveBeenCalledTimes(1)
    expect(api.prompt).not.toHaveBeenCalled()
  })

  it('still queues a prompt on Enter while busy', async () => {
    const { wrapper, api } = setup({ busy: true })
    await type(wrapper, 'next')
    await press(wrapper, 'Enter')
    expect(api.prompt).toHaveBeenCalledWith('s1', 'next', [])
  })

  it('starts shell mode with `!` and sends the line as a command', async () => {
    const { wrapper, api } = setup()
    await press(wrapper, '!')
    expect(wrapper.get('.box').classes()).toContain('shell')
    expect(wrapper.get('.composer').attributes('data-shell-mode')).toBe('true')
    await type(wrapper, 'ls')
    await press(wrapper, 'Enter')
    expect(api.shell).toHaveBeenCalledWith('s1', 'ls')
    expect(wrapper.get('.box').classes()).not.toContain('shell')
    expect(wrapper.get('.composer').attributes('data-shell-mode')).toBeUndefined()
  })

  it('leaves shell mode with Backspace on the empty box and with Esc', async () => {
    const { wrapper } = setup()
    await press(wrapper, '!')
    await press(wrapper, 'Backspace')
    expect(wrapper.get('.box').classes()).not.toContain('shell')
    await press(wrapper, '!')
    await press(wrapper, 'Escape')
    expect(wrapper.get('.box').classes()).not.toContain('shell')
  })

  it('walks through the history with the arrow keys', async () => {
    const { wrapper } = setup({ history: ['first', 'second'] })
    await press(wrapper, 'ArrowUp')
    expect(value(wrapper)).toBe('second')
    await press(wrapper, 'ArrowUp')
    expect(value(wrapper)).toBe('first')
    await press(wrapper, 'ArrowDown')
    await press(wrapper, 'ArrowDown')
    expect(value(wrapper)).toBe('')
  })

  it('leaves the arrows to the text in the middle of a draft', async () => {
    const { wrapper } = setup({ history: ['first'] })
    await type(wrapper, 'a draft')
    await press(wrapper, 'ArrowUp')
    expect(value(wrapper)).toBe('a draft')
  })

  it('lists commands for `/` and runs the chosen one with Enter', async () => {
    const { wrapper, host } = setup()
    const run = vi.spyOn(host, 'runSlash')
    await type(wrapper, '/')
    await wrapper.get('textarea').trigger('input')
    expect(wrapper.findAll('[role=option]').map((row) => row.text())).toEqual([
      '/undoUndo the last prompt',
      '/renameRename the session',
    ])
    await press(wrapper, 'Enter')
    expect(run).toHaveBeenCalledWith('/undo')
  })

  it('keeps arrow-key selection across keyup when a non-empty slash query is typed', async () => {
    const { wrapper, host } = setup()
    const run = vi.spyOn(host, 'runSlash')
    await type(wrapper, '/n')
    await wrapper.get('textarea').trigger('input')
    expect(wrapper.findAll('[role=option]').map((row) => row.text())).toEqual([
      '/undoUndo the last prompt',
      '/renameRename the session',
    ])
    await press(wrapper, 'ArrowDown')
    await wrapper.get('textarea').trigger('keyup', { key: 'ArrowDown' })
    await flushPromises()
    expect(wrapper.findAll('[role=option]')[1]?.attributes('aria-selected')).toBe('true')
    await press(wrapper, 'Tab')
    expect(value(wrapper)).toBe('/rename ')
    expect(run).not.toHaveBeenCalled()
  })
  it('closes the list with Esc without leaving shell mode or interrupting', async () => {
    const { wrapper, host } = setup({ busy: true })
    await type(wrapper, '/')
    await wrapper.get('textarea').trigger('input')
    await press(wrapper, 'Escape')
    expect(wrapper.find('[role=option]').exists()).toBe(false)
    expect(host.abort).not.toHaveBeenCalled()
  })

  it('attaches a pasted image and shows its thumbnail', async () => {
    const { wrapper, api } = setup()
    const png = new File([new Uint8Array([1, 2, 3])], 'shot.png', { type: 'image/png' })
    await wrapper.get('textarea').trigger('paste', {
      clipboardData: { files: [png], getData: () => '' },
    })
    await vi.waitFor(() => expect(wrapper.findAll('.thumb')).toHaveLength(1))
    expect(value(wrapper)).toBe('[Image 1] ')

    await press(wrapper, 'Enter')
    expect(api.prompt).toHaveBeenCalledWith('s1', '[Image 1] ', [{ mime: 'image/png', data: 'AQID' }])
  })

  it('drops unsupported files and pastes file:// URLs as paths at the caret', async () => {
    const { wrapper } = setup()
    const doc = new File(['hello'], 'readme.md', { type: 'text/markdown' })
    await wrapper.get('.box').trigger('drop', {
      dataTransfer: {
        types: ['Files', 'text/uri-list'],
        files: [doc],
        getData: (kind: string) => (kind === 'text/uri-list' ? 'file:///work/readme.md' : ''),
      },
    })
    await vi.waitFor(() => expect(value(wrapper)).toBe('/work/readme.md '))

    await wrapper.get('textarea').trigger('paste', {
      clipboardData: {
        files: [],
        getData: (kind: string) => (kind === 'text/plain' ? 'file:///work/main.rs' : ''),
      },
    })
    await vi.waitFor(() => expect(value(wrapper)).toBe('/work/readme.md /work/main.rs '))
  })
  it('lists the queued prompts; only yours can be taken back', async () => {
    const queued = [
      userMessage('m1', 'mine'),
      userMessage('m2', 'from afar', { kind: 'peer', from_id: 'x', from_name: 'helper', msg_id: 'q' }),
    ]
    const { wrapper, api } = setup({ busy: true, queued })
    const rows = wrapper.findAll('.queue .row')
    expect(rows.map((row) => row.text())).toEqual(['mineRemove', 'from afarfrom helper'])

    await rows[0]!.get('button.recall').trigger('click')
    expect(api.removeQueued).toHaveBeenCalledWith('s1', 'm1')
    expect(rows[1]!.find('button.recall').exists()).toBe(false)
  })

  it('opens VariantsDialog when clicking the variant pill', async () => {
    const { wrapper, pinia } = setup()
    const connection = useConnectionStore(pinia)
    const dialogs = useDialogsStore(pinia)
    connection.config = {
      agents: [],
      models: [
        {
          provider: 'anthropic',
          provider_name: 'Anthropic',
          id: 'claude-sonnet-4-5',
          name: 'Claude Sonnet 4.5',
          context: 200000,
          images: true,
          reasoning: true,
          variants: ['low', 'high'],
        },
      ],
      commands: [],
    } as never
    await flushPromises()
    const pills = wrapper.findAll('.tags button')
    await pills[2]!.trigger('click')
    expect(dialogs.current).toEqual({ kind: 'variants', sessionId: 's1' })
  })

  it('formats the model pill label with a provider prefix when present', async () => {
    const defaultMount = setup()
    expect(defaultMount.wrapper.findAll('.tags button')[1]!.get('.text').text()).toBe('p/m')
    defaultMount.wrapper.unmount()

    const configuredMount = setup({ model: { provider: 'anthropic', model: 'claude-sonnet-4-5' } })
    const connection = useConnectionStore(configuredMount.pinia)
    connection.config = {
      agents: [],
      models: [
        {
          provider: 'anthropic',
          provider_name: 'Anthropic',
          id: 'claude-sonnet-4-5',
          name: 'Claude Sonnet 4.5',
          context: 200000,
          images: true,
          reasoning: true,
          variants: [],
        },
      ],
      commands: [],
    } as never
    await flushPromises()
    expect(configuredMount.wrapper.findAll('.tags button')[1]!.get('.text').text()).toBe(
      'anthropic/Claude Sonnet 4.5',
    )
    configuredMount.wrapper.unmount()

    const slashMount = setup({ model: { provider: 'openrouter', model: 'anthropic/claude-sonnet-4' } })
    expect(slashMount.wrapper.findAll('.tags button')[1]!.get('.text').text()).toBe(
      'openrouter/anthropic/claude-sonnet-4',
    )
    slashMount.wrapper.unmount()

    const noProviderMount = setup({ model: { provider: '', model: 'local-model' } })
    expect(noProviderMount.wrapper.findAll('.tags button')[1]!.get('.text').text()).toBe('local-model')
    noProviderMount.wrapper.unmount()

    const emptyModelMount = setup({ model: { provider: 'p', model: '' } })
    expect(emptyModelMount.wrapper.findAll('.tags button')[1]!.get('.text').text()).toBe('')
    emptyModelMount.wrapper.unmount()
  })

  it('never cycles agent on Tab in shell mode and enforces free-form Enter on shell and /cd completions', async () => {
    vi.useFakeTimers()
    const { wrapper, api, host, pinia } = setup({
      extraCommands: [
        { name: 'cd', aliases: [], title: 'Change directory', requiresArgs: false, custom: false },
      ],
    })
    const workspace = useWorkspaceStore(pinia)
    const cycleSpy = vi.spyOn(workspace, 'cycleAgent').mockResolvedValue(undefined)
    const runSlash = vi.spyOn(host, 'runSlash')

    // Enter shell mode: Tab never cycles agent.
    await press(wrapper, '!')
    await press(wrapper, 'Tab')
    await press(wrapper, 'Tab', { shiftKey: true })
    expect(cycleSpy).not.toHaveBeenCalled()

    // Typing in shell mode opens binary completions; plain Enter without ↑/↓ submits typed command directly!
    await type(wrapper, 'car')
    await wrapper.get('textarea').trigger('input')
    await vi.advanceTimersByTimeAsync(100)
    expect(wrapper.findAll('[role=option]').length).toBeGreaterThan(0)
    await press(wrapper, 'Enter')
    expect(api.shell).toHaveBeenCalledWith('s1', 'car')

    // With ↑/↓ (explicitlySelected === true), Enter accepts the selected completion instead of submitting.
    await press(wrapper, '!')
    await type(wrapper, 'car')
    await wrapper.get('textarea').trigger('input')
    await vi.advanceTimersByTimeAsync(100)
    await press(wrapper, 'ArrowDown')
    await press(wrapper, 'Enter')
    expect(value(wrapper)).toBe('cargo-fmt ')
    expect(api.shell).toHaveBeenCalledTimes(1)
    await press(wrapper, 'Escape')
    await press(wrapper, 'Escape')

    // In `/cd `, Tab drills down directories while plain Enter without ↑/↓ submits `/cd s` directly.
    await type(wrapper, '/cd s')
    await wrapper.get('textarea').trigger('input')
    await vi.advanceTimersByTimeAsync(100)
    expect(wrapper.findAll('[role=option]').map((r) => r.text())).toEqual(['src/'])
    await press(wrapper, 'Enter')
    expect(runSlash).toHaveBeenCalledWith('/cd s')
    vi.useRealTimers()
  })

  it('handles standalone-capable slash completion on Tab vs Enter and mid-text slash completion', async () => {
    const { wrapper, host, api } = setup({
      extraCommands: [
        { name: 'sessions', aliases: [], title: 'Sessions', requiresArgs: false, custom: false },
      ],
    })
    const runSlash = vi.spyOn(host, 'runSlash')

    await type(wrapper, '/ses')
    await wrapper.get('textarea').trigger('input')
    await press(wrapper, 'Tab')
    await wrapper.get('textarea').trigger('keyup', { key: 'Tab' })
    expect(value(wrapper)).toBe('/sessions')
    expect(wrapper.find('[role=option]').exists()).toBe(false)
    expect(runSlash).not.toHaveBeenCalled()

    await type(wrapper, '/ses')
    await wrapper.get('textarea').trigger('input')
    await press(wrapper, 'Enter')
    expect(runSlash).toHaveBeenCalledWith('/sessions')
    expect(value(wrapper)).toBe('')

    // Mid-text `/un` completes in place on Enter without submitting, then the next Enter sends.
    await type(wrapper, 'explain /un')
    await wrapper.get('textarea').trigger('input')
    expect(wrapper.findAll('[role=option]').map((r) => r.text())).toEqual(['/undoUndo the last prompt'])
    await press(wrapper, 'Enter')
    expect(value(wrapper)).toBe('explain /undo')
    expect(api.prompt).not.toHaveBeenCalled()
    await press(wrapper, 'Enter')
    expect(api.prompt).toHaveBeenCalledWith('s1', 'explain /undo', [])
  })

  it('completes binaries after shell wrappers without matching full-line history', async () => {
    vi.useFakeTimers()
    const { wrapper, api } = setup({ history: ['!cargo test'] })
    await press(wrapper, '!')
    await type(wrapper, 'sudo car')
    await wrapper.get('textarea').trigger('input')
    await vi.advanceTimersByTimeAsync(100)
    expect(api.listBinaries).toHaveBeenCalledWith('car', 50)
    expect(wrapper.findAll('[role=option]').map((r) => r.text())).toEqual(['cargo', 'cargo-fmt'])
    await press(wrapper, 'Tab')
    expect(value(wrapper)).toBe('sudo cargo ')
    vi.useRealTimers()
  })
  it('triggers immediate 0ms shell completion on Tab, renders descriptions, and applies fallback rules', async () => {
    vi.useFakeTimers()
    const { wrapper, api, pinia } = setup()
    const workspace = useWorkspaceStore(pinia)
    const cycleSpy = vi.spyOn(workspace, 'cycleAgent').mockResolvedValue(undefined)
    api.completeShell.mockImplementation(async (_cwd, line) => {
      if (line === 'docker ') {
        return [
          { value: 'compose', description: 'Compose apps' },
          { value: '--format=', description: 'Format' },
        ]
      }
      return []
    })

    // Empty `!` + Tab opens binaries immediately at 0ms without cycling agent.
    await press(wrapper, '!')
    await press(wrapper, 'Tab')
    expect(cycleSpy).not.toHaveBeenCalled()
    expect(api.listBinaries).toHaveBeenCalledWith('', 50)
    expect(wrapper.findAll('[role=option]').map((r) => r.text())).toEqual(['cargo', 'cargo-fmt'])
    await press(wrapper, 'Escape')

    // `docker ` + Tab opens completeShell items at 0ms with descriptions.
    await type(wrapper, 'docker ')
    await press(wrapper, 'Tab')
    expect(api.completeShell).toHaveBeenCalledWith('/work', 'docker ', { cursor: 7, limit: 50 })
    expect(wrapper.findAll('[role=option]').map((r) => r.text())).toEqual([
      'composeCompose apps',
      '--format=Format',
    ])

    // Plain Enter without ↑/↓ submits free-form instead of inserting completion.
    await press(wrapper, 'Enter')
    expect(api.shell).toHaveBeenCalledWith('s1', 'docker')

    // Re-enter shell mode: `=` completion omits trailing space on Tab.
    await press(wrapper, '!')
    await type(wrapper, 'docker ')
    await press(wrapper, 'Tab')
    await press(wrapper, 'ArrowDown')
    await press(wrapper, 'Tab')
    expect(value(wrapper)).toBe('docker --format=')

    // Empty completeShell on `-`-prefixed arg closes without calling listDirs.
    await type(wrapper, 'docker --nope')
    await wrapper.get('textarea').trigger('input')
    await vi.advanceTimersByTimeAsync(100)
    expect(wrapper.find('[role=option]').exists()).toBe(false)
    expect(api.listDirs).not.toHaveBeenCalled()

    // Empty completeShell on non-`-` arg falls back to listDirs.
    await type(wrapper, 'cat s')
    await wrapper.get('textarea').trigger('input')
    await vi.advanceTimersByTimeAsync(100)
    expect(api.listDirs).toHaveBeenCalledWith('.', { cwd: '/work', includeFiles: true })
    expect(wrapper.findAll('[role=option]').map((r) => r.text())).toEqual(['src/'])
    vi.useRealTimers()
  })

  it('renders synchronized font-color-only backdrop for [Image N] tokens and omits it when absent', async () => {
    const { wrapper } = setup()
    const area = wrapper.get('textarea')
    expect(wrapper.find('.input-backdrop').exists()).toBe(false)
    expect(area.classes()).not.toContain('has-image-tokens')

    await type(wrapper, 'plain text without tokens')
    expect(wrapper.find('.input-backdrop').exists()).toBe(false)
    expect(area.classes()).not.toContain('has-image-tokens')

    await type(wrapper, 'Look at [Image 1] and [Image 2]\n')
    await flushPromises()
    const backdrop = wrapper.get('.input-backdrop')
    expect(backdrop.attributes('aria-hidden')).toBe('true')
    expect(area.classes()).toContain('has-image-tokens')
    expect(backdrop.findAll('span.image-token').map((el) => el.text())).toEqual(['[Image 1]', '[Image 2]'])
    expect(backdrop.text()).toContain('Look at [Image 1] and [Image 2]')

    ;(area.element as HTMLTextAreaElement).scrollTop = 42
    await area.trigger('scroll')
    expect((backdrop.element as HTMLElement).scrollTop).toBe(42)

    await type(wrapper, 'cleared')
    await flushPromises()
    expect(wrapper.find('.input-backdrop').exists()).toBe(false)
    expect(area.classes()).not.toContain('has-image-tokens')
    const source = readFileSync(resolve(process.cwd(), 'src/components/Composer.vue'), 'utf8')
    expect(source).toMatch(/\.input-backdrop\s+\.image-token\s*\{\s*color:\s*var\(--accent-text\);\s*\}/)
  })

  it('opens the image picker, attaches picked files, and resets the file input value', async () => {
    const { wrapper, composer } = setup()
    const attachSpy = vi.spyOn(composer, 'attachFiles')
    const fileInput = wrapper.get('input[type="file"]')
    const fileInputEl = fileInput.element as HTMLInputElement
    const clickSpy = vi.spyOn(fileInputEl, 'click').mockImplementation(() => {})
    const png = new File([new Uint8Array([1, 2, 3])], 'picked.png', { type: 'image/png' })
    let inputValue = 'C:\\fakepath\\picked.png'
    Object.defineProperty(fileInputEl, 'files', {
      value: [png],
      configurable: true,
    })
    Object.defineProperty(fileInputEl, 'value', {
      get: () => inputValue,
      set: (next: string) => {
        inputValue = next
      },
      configurable: true,
    })

    const tags = wrapper.get('.tags')
    const attachButton = tags.get('button.attach-button')
    const tagChildren = [...tags.element.children]
    const lastPillSlot = tags.findAll('.pill-slot').at(-1)
    expect(lastPillSlot).toBeDefined()
    expect(tagChildren.indexOf(attachButton.element)).toBeGreaterThan(
      tagChildren.indexOf(lastPillSlot!.element),
    )
    expect(attachButton.element.parentElement).toBe(tags.element)
    expect(wrapper.find('.tag-row > button.attach-button').exists()).toBe(false)

    await attachButton.trigger('click')
    expect(clickSpy).toHaveBeenCalledTimes(1)

    await fileInput.trigger('change')
    await vi.waitFor(() => expect(wrapper.findAll('.thumb')).toHaveLength(1))
    expect(attachSpy).toHaveBeenCalledWith([png], '')
    expect(inputValue).toBe('')
    wrapper.unmount()
  })

  it('uses minmax(0, 1fr) on .box-slot and horizontal scroll on ComposerTags for portrait layouts', () => {
    const composerSource = readFileSync(resolve(process.cwd(), 'src/components/Composer.vue'), 'utf8')
    const tagsSource = readFileSync(resolve(process.cwd(), 'src/components/ComposerTags.vue'), 'utf8')
    const paneSource = readFileSync(resolve(process.cwd(), 'src/components/SessionPane.vue'), 'utf8')
    expect(composerSource).toMatch(/\.box-slot\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\);/s)
    expect(tagsSource).toMatch(/\.tags\s*\{[^}]*overflow-x:\s*auto;[^}]*overflow-y:\s*hidden;/s)
    expect(paneSource).toMatch(/\.column\s*\{[^}]*width:\s*100%;[^}]*min-width:\s*0;/s)
  })

  it('highlights only bound custom commands in backdrop and supports cursor snap and atomic deletion', async () => {
    const { wrapper, composer, api } = setup({
      attached: true,
      extraCommands: [
        { name: 'review', aliases: [], title: 'Review changes', requiresArgs: false, custom: true },
      ],
    })
    const area = wrapper.get('textarea')
    const areaEl = area.element as HTMLTextAreaElement

    // Typing literal /review and closing with Esc does not bind a commandSpan or render command-token highlight.
    await type(wrapper, '/review')
    await area.trigger('input')
    await press(wrapper, 'Escape')
    expect(composer.draft.commandSpans).toEqual([])
    expect(wrapper.find('.input-backdrop').exists()).toBe(false)
    await press(wrapper, 'Enter')
    expect(api.expandCommand).not.toHaveBeenCalled()
    expect(api.prompt).toHaveBeenCalledWith('s1', '/review', [])

    // Selecting /review from completion binds it and highlights only the bound token, not trailing literal /review.
    await type(wrapper, 'please /rev and /review')
    areaEl.setSelectionRange(11, 11)
    await area.trigger('input')
    await press(wrapper, 'Tab')
    await flushPromises()
    expect(value(wrapper)).toBe('please /review and /review')
    expect(composer.draft.commandSpans).toEqual([{ start: 7, end: 14, name: 'review' }])
    expect(wrapper.findAll('.input-backdrop span.command-token').map((el) => el.text())).toEqual(['/review'])

    // ArrowLeft from token end snaps to token start; ArrowRight from token start snaps to token end.
    areaEl.setSelectionRange(14, 14)
    await press(wrapper, 'ArrowLeft')
    expect(areaEl.selectionStart).toBe(7)
    await press(wrapper, 'ArrowRight')
    expect(areaEl.selectionStart).toBe(14)

    // Clicking inside the token snaps to nearest edge.
    areaEl.setSelectionRange(8, 8)
    await area.trigger('click')
    expect(areaEl.selectionStart).toBe(7)
    areaEl.setSelectionRange(12, 12)
    await area.trigger('click')
    expect(areaEl.selectionStart).toBe(14)

    // Backspace at token end atomically deletes the token + adjacent space.
    await press(wrapper, 'Backspace')
    expect(value(wrapper)).toBe('please and /review')
    expect(composer.draft.commandSpans).toEqual([])
    expect(wrapper.find('.input-backdrop').exists()).toBe(false)
    wrapper.unmount()
  })

  it('opens ImageLightbox when clicking an attachment thumbnail, keeps remove separate, and clamps/closes on removal', async () => {
    const { wrapper, composer } = setup({ attached: true })
    try {
      const png1 = new File([new Uint8Array([1, 2, 3])], 'first.png', { type: 'image/png' })
      const png2 = new File([new Uint8Array([4, 5, 6])], 'second.png', { type: 'image/png' })
      await composer.attachFiles([png1, png2])
      await vi.waitFor(() => expect(wrapper.findAll('.thumb')).toHaveLength(2))

      expect(document.body.querySelector('.scrim')).toBeNull()

      // Clicking remove deletes an attachment without opening the lightbox.
      await wrapper.findAll('.thumb .remove')[0]!.trigger('click')
      await flushPromises()
      expect(wrapper.findAll('.thumb')).toHaveLength(1)
      expect(document.body.querySelector('.scrim')).toBeNull()

      // Re-attach so we have two images, then click the second thumbnail to preview at index 1.
      await composer.attachFiles([png1])
      await vi.waitFor(() => expect(wrapper.findAll('.thumb')).toHaveLength(2))
      await wrapper.findAll('.thumb .preview-btn')[1]!.trigger('click')
      await flushPromises()

      const scrim = document.body.querySelector('.scrim')
      expect(scrim).not.toBeNull()
      expect(scrim!.querySelector('.counter')?.textContent?.trim()).toBe('2 / 2')
      expect(scrim!.querySelector('.caption')?.textContent?.trim()).toBe('first.png')

      // Removing the second attachment clamps the open lightbox back to index 0.
      await wrapper.findAll('.thumb .remove')[1]!.trigger('click')
      await flushPromises()
      expect(wrapper.findAll('.thumb')).toHaveLength(1)
      expect(document.body.querySelector('.scrim')).not.toBeNull()
      expect(document.body.querySelector('.scrim .counter')).toBeNull()
      expect(document.body.querySelector('.scrim .caption')?.textContent?.trim()).toBe('second.png')

      // Removing the final attachment closes the lightbox.
      await wrapper.findAll('.thumb .remove')[0]!.trigger('click')
      await flushPromises()
      expect(wrapper.findAll('.thumb')).toHaveLength(0)
      expect(document.body.querySelector('.scrim')).toBeNull()
    } finally {
      wrapper.unmount()
      document.body.innerHTML = ''
    }
  })
})
