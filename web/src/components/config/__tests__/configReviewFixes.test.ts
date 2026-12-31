import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, h, nextTick, shallowRef, type VNode } from 'vue'
import { readConfig, updateVisual } from '../../../config/configPreview.ts'
import { provideConfigSubEditorHost, type ConfigSubEditorHost } from '../../../config/subEditorState.ts'
import { provideEditHost, resetTarget } from '../../../config/subscriptionEdits.ts'
import { LOCALES, createAppI18n } from '../../../i18n/index.ts'
import { BUILTIN_AGENTS, type JsonObject } from '../../../config/jsonPatch.ts'
import {
  configuredVariantOptions,
  extractExtraProviderOptions,
  mergeExtraProviderOptions,
} from '../../../config/sectionHelpers.ts'
import {
  PROTOCOL_VERSION,
  type ConfigChange,
  type ConfigFilesInfo,
  type ModelInfo,
} from '../../../proto/generated'
import { useConnectionStore } from '../../../stores/connection.ts'
import { useDialogsStore } from '../../../stores/dialogs.ts'
import { useWorkspaceStore } from '../../../stores/workspace.ts'
import ConfigDialog from '../../dialogs/ConfigDialog.vue'
import {
  KeyValueEditor,
  NumberField,
  PermissionRulesEditor,
  StringListEditor,
  ToolDelaysEditor,
} from '../index.ts'
import AgentsSection from '../sections/AgentsSection.vue'
import CommandsSection from '../sections/CommandsSection.vue'
import GeneralSection from '../sections/GeneralSection.vue'
import McpSection from '../sections/McpSection.vue'
import ProviderModelsEditor from '../sections/ProviderModelsEditor.vue'
import ProvidersSection from '../sections/ProvidersSection.vue'

function i18nGlobal(locale = 'en') {
  return { plugins: [createAppI18n([locale])] }
}

function makeConfigInfo(parsed: JsonObject): ConfigFilesInfo {
  const raw = `${JSON.stringify(parsed, null, 2)}\n`
  return {
    config_dir: '/home/user/.config/ref',
    files: [
      {
        file: 'ref.json',
        active: true,
        exists: true,
        label: typeof parsed.$name === 'string' ? parsed.$name : 'Work',
        summary: '',
        modified_at: 1000,
        size: raw.length,
        is_external: false,
      },
      {
        file: 'ref.json.1.bak',
        active: false,
        exists: true,
        label: 'Backup',
        summary: '',
        modified_at: 900,
        size: 32,
        is_external: false,
      },
    ],
    selected_file: 'ref.json',
    raw_text: raw,
    parsed: JSON.parse(raw),
    env_status: { ANTHROPIC_API_KEY: true },
    has_jsonc_override: false,
    env_config_override: null,
    project_overrides: [],
    warnings: [],
  }
}

describe('Prose config fields preserve trailing spaces during @input and trim on @blur', () => {
  it('preserves trailing spaces while typing $name in GeneralSection and trims on blur', async () => {
    let doc: JsonObject = { $name: 'Work' }
    const wrapper = mount(GeneralSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })

    const input = wrapper.get('input[placeholder="e.g. Work, Local"]')
    await input.setValue('Work ')
    expect((input.element as HTMLInputElement).value).toBe('Work ')
    expect(doc.$name).toBe('Work ')

    await input.setValue('Work Profile ')
    expect((input.element as HTMLInputElement).value).toBe('Work Profile ')
    expect(doc.$name).toBe('Work Profile ')

    await input.trigger('blur')
    expect(doc.$name).toBe('Work Profile')
  })

  it('preserves trailing spaces while typing provider name, model name, agent description, and command description', async () => {
    let doc: JsonObject = {
      provider: { openai: { models: { 'gpt-5': {} } } },
      agent: { reviewer: { description: 'Initial' } },
      command: { review: { description: 'Initial', template: '$ARGUMENTS' } },
    }

    const providersWrapper = mount(ProvidersSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void providersWrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })
    await providersWrapper.get('.expand-btn').trigger('click')
    const providerNameInput = providersWrapper.get('input[placeholder="openai"]')
    await providerNameInput.setValue('OpenAI ')
    expect((providerNameInput.element as HTMLInputElement).value).toBe('OpenAI ')
    expect(((doc.provider as JsonObject).openai as JsonObject).name).toBe('OpenAI ')
    await providerNameInput.trigger('blur')
    expect(((doc.provider as JsonObject).openai as JsonObject).name).toBe('OpenAI')

    await providersWrapper.get('.model-card .expand-btn').trigger('click')
    const modelNameInput = providersWrapper.get('.model-card input[placeholder="gpt-5"]')
    await modelNameInput.setValue('GPT Five ')
    expect((modelNameInput.element as HTMLInputElement).value).toBe('GPT Five ')
    expect((((doc.provider as JsonObject).openai as JsonObject).models as JsonObject)['gpt-5']).toEqual({
      name: 'GPT Five ',
    })
    await modelNameInput.trigger('blur')
    expect((((doc.provider as JsonObject).openai as JsonObject).models as JsonObject)['gpt-5']).toEqual({
      name: 'GPT Five',
    })

    const agentsWrapper = mount(AgentsSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void agentsWrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })
    // Expand build (index 0) and custom reviewer (last card).
    const agentCards = agentsWrapper.findAll('.card')
    await agentCards[0]!.get('.expand-btn').trigger('click')
    const buildDescInput = agentCards[0]!.get('input.text-input')
    await buildDescInput.setValue('Primary builder ')
    expect((buildDescInput.element as HTMLInputElement).value).toBe('Primary builder ')
    expect(((doc.agent as JsonObject).build as JsonObject).description).toBe('Primary builder ')
    await buildDescInput.trigger('blur')
    expect(((doc.agent as JsonObject).build as JsonObject).description).toBe('Primary builder')

    const commandsWrapper = mount(CommandsSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void commandsWrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })
    await commandsWrapper.get('.expand-btn').trigger('click')
    const cmdInputs = commandsWrapper.findAll('.card-body input.text-input')
    const cmdDescInput = cmdInputs[1]!
    await cmdDescInput.setValue('Run code ')
    expect((cmdDescInput.element as HTMLInputElement).value).toBe('Run code ')
    expect(((doc.command as JsonObject).review as JsonObject).description).toBe('Run code ')
    await cmdDescInput.trigger('blur')
    expect(((doc.command as JsonObject).review as JsonObject).description).toBe('Run code')
  })
})

describe('Agent display_description', () => {
  it('edits display_description separately and shows it in the custom card header', async () => {
    let doc: JsonObject = { agent: { reviewer: { description: 'For model' } } }
    const wrapper = mount(AgentsSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })
    const selector = 'input[aria-label="Display description"]'
    const agents = () => doc.agent as JsonObject

    // Built-in: trailing space kept while typing, trimmed on blur, description untouched.
    const buildCard = wrapper.findAll('.card')[0]!
    await buildCard.get('.expand-btn').trigger('click')
    await buildCard.get(selector).setValue('Builder UI ')
    expect(agents().build).toEqual({ display_description: 'Builder UI ' })
    await buildCard.get(selector).trigger('blur')
    expect(agents().build).toEqual({ display_description: 'Builder UI' })
    // Blank removes the key and prunes the empty override.
    await buildCard.get(selector).setValue('   ')
    expect(agents().build).toBeUndefined()

    // Custom: header falls back to description, then shows display_description.
    const customCard = () => wrapper.findAll('.card')[BUILTIN_AGENTS.length]!
    expect(customCard().get('.card-sub').text()).toBe('For model')
    await customCard().get('.expand-btn').trigger('click')
    await customCard().get(selector).setValue('For users')
    expect(agents().reviewer).toEqual({ description: 'For model', display_description: 'For users' })
    expect(customCard().get('.card-sub').text()).toBe('For users')
  })
})

describe('Opencode alias keys (thinking, modalities.input, spawn)', () => {
  it('clears thinking when toggling or resetting model reasoning, and removes image modality when toggling attachment off', async () => {
    let doc: JsonObject = {
      provider: {
        anthropic: {
          models: {
            sonnet: {
              thinking: true,
              modalities: { input: ['text', 'image'], output: ['text'] },
            },
            visionOnly: {
              modalities: { input: ['image'] },
            },
          },
        },
      },
    }

    const wrapper = mount(ProvidersSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })

    await wrapper.get('.expand-btn').trigger('click')
    const modelCards = wrapper.findAll('.model-card')
    await modelCards[0]!.get('.expand-btn').trigger('click')

    const attachmentSwitch = modelCards[0]!.get('button[aria-label="Image input (attachment)"]')
    const reasoningSwitch = modelCards[0]!.get('button[aria-label="Reasoning / thinking"]')
    expect(attachmentSwitch.attributes('aria-checked')).toBe('true')
    expect(reasoningSwitch.attributes('aria-checked')).toBe('true')

    // Toggle reasoning OFF -> removes `thinking` and writes `reasoning: false`.
    await reasoningSwitch.trigger('click')
    const sonnetAfterReasoning = (((doc.provider as JsonObject).anthropic as JsonObject).models as JsonObject)
      .sonnet as JsonObject
    expect(sonnetAfterReasoning.thinking).toBeUndefined()
    expect(sonnetAfterReasoning.reasoning).toBe(false)
    expect(modelCards[0]!.get('button[aria-label="Reasoning / thinking"]').attributes('aria-checked')).toBe(
      'false',
    )

    // Toggle attachment OFF -> writes `attachment: false`, removes `'image'`, preserves `'text'` & `output`.
    await attachmentSwitch.trigger('click')
    const sonnetAfterAttachment = (
      ((doc.provider as JsonObject).anthropic as JsonObject).models as JsonObject
    ).sonnet as JsonObject
    expect(sonnetAfterAttachment.attachment).toBe(false)
    expect(sonnetAfterAttachment.modalities).toEqual({ input: ['text'], output: ['text'] })
    expect(
      modelCards[0]!.get('button[aria-label="Image input (attachment)"]').attributes('aria-checked'),
    ).toBe('false')

    // When `'image'` was the sole modality, toggling attachment OFF prunes empty `modalities.input` and `modalities`.
    await modelCards[1]!.get('.expand-btn').trigger('click')
    await modelCards[1]!.get('button[aria-label="Image input (attachment)"]').trigger('click')
    const visionAfter = (((doc.provider as JsonObject).anthropic as JsonObject).models as JsonObject)
      .visionOnly as JsonObject
    expect(visionAfter).toEqual({ attachment: false })
  })

  it('reads spawn alias, clears spawn on toggle or reset, and exposes reset controls on custom agent cards', async () => {
    let doc: JsonObject = {
      agent: {
        plan: { spawn: true },
        helper: { description: 'Custom helper', spawn: true, creatable: false, hidden: true },
      },
    }

    const wrapper = mount(AgentsSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })

    const cards = wrapper.findAll('.card')
    const planCard = cards[1]! // build=0, plan=1
    const helperCard = cards[cards.length - 1]!

    await planCard.get('.expand-btn').trigger('click')
    const planSpawnSwitch = planCard.get('button[aria-label="Can spawn sub-sessions"]')
    expect(planSpawnSwitch.attributes('aria-checked')).toBe('true')
    await planSpawnSwitch.trigger('click')
    expect((doc.agent as JsonObject).plan).toEqual({ can_spawn: false })
    expect(planCard.get('button[aria-label="Can spawn sub-sessions"]').attributes('aria-checked')).toBe(
      'false',
    )

    // Custom agent card supports spawn alias + `:can-reset` on creatable, can_spawn, and hidden.
    await helperCard.get('.expand-btn').trigger('click')
    const helperSpawnSwitch = helperCard.get('button[aria-label="Can spawn sub-sessions"]')
    expect(helperSpawnSwitch.attributes('aria-checked')).toBe('true')

    const resetButtons = helperCard.findAll('.form-row .text-button')
    expect(resetButtons).toHaveLength(3) // creatable, can_spawn (via spawn), hidden
    await resetButtons[1]!.trigger('click') // reset can_spawn/spawn
    expect((doc.agent as JsonObject).helper).toEqual({
      description: 'Custom helper',
      creatable: false,
      hidden: true,
    })
  })
})

describe('StringListEditor stable row identity when clearing items', () => {
  it('keeps row 0 focused and empty when cleared instead of shifting row 1 into row 0', async () => {
    let filteredItems = ['docs/A.md', 'docs/B.md']
    const wrapper = mount(StringListEditor, {
      props: {
        modelValue: filteredItems,
        monospace: true,
        'onUpdate:modelValue': (next: string[]) => {
          filteredItems = next.filter((entry) => entry.trim() !== '')
          void wrapper.setProps({ modelValue: filteredItems })
        },
      },
      global: i18nGlobal(),
    })

    const initialInputs = wrapper.findAll('.item-row input')
    expect(initialInputs).toHaveLength(2)
    const firstInputEl = initialInputs[0]!.element as HTMLInputElement

    // Select-all + Backspace on row 0.
    await initialInputs[0]!.setValue('')
    await wrapper.vm.$nextTick()

    const afterClearInputs = wrapper.findAll('.item-row input')
    expect(afterClearInputs).toHaveLength(2)
    expect(afterClearInputs[0]!.element).toBe(firstInputEl)
    expect((afterClearInputs[0]!.element as HTMLInputElement).value).toBe('')
    expect((afterClearInputs[1]!.element as HTMLInputElement).value).toBe('docs/B.md')
    expect(filteredItems).toEqual(['docs/B.md'])

    // Typing replacement text into row 0 restores its position before row 1.
    await afterClearInputs[0]!.setValue('docs/C.md')
    await wrapper.vm.$nextTick()
    expect(filteredItems).toEqual(['docs/C.md', 'docs/B.md'])
  })
})

describe('subscription form reset host', () => {
  it.each([true, false])('clears retry.max_delay (subscribed=%s)', async (subscribed) => {
    const update = vi.fn()
    const wrapper = mount(
      defineComponent({
        setup() {
          provideEditHost({ subscribed: () => subscribed, target: () => undefined, request: vi.fn() })
          return () => h(GeneralSection, { doc: { retry: { max_delay: 2 } }, 'onUpdate:doc': update })
        },
      }),
      { global: i18nGlobal() },
    )
    await wrapper.get('input[placeholder="600"]').setValue('')
    expect(update).toHaveBeenCalledTimes(1)
    expect(update).toHaveBeenCalledWith(subscribed ? { retry: {} } : {})
    wrapper.unmount()
  })

  it('retains subscribed alias spellings across clear and retype and blocks ambiguous controls', async () => {
    const doc = shallowRef<JsonObject>({
      provider: {
        p: { options: { api_key: 'old', base_url: 'https://example.test' } },
        q: { options: { apiKey: 'first', api_key: 'last', baseURL: 'a', baseUrl: 'b' } },
        r: {},
      },
    })
    const update = vi.fn((next: JsonObject) => {
      doc.value = next
    })
    const wrapper = mount(
      defineComponent({
        setup() {
          provideEditHost({ subscribed: () => true, target: () => undefined, request: vi.fn() })
          return () => h(ProvidersSection, { doc: doc.value, 'onUpdate:doc': update })
        },
      }),
      { global: i18nGlobal() },
    )
    const cards = wrapper.findAll('.card')
    for (const card of cards) await card.get('.expand-btn').trigger('click')
    const key = 'input[aria-label="API key"]'
    const url = 'input[aria-label="Base URL"]'
    await cards[0]!.get(key).setValue('')
    await cards[0]!.get(key).setValue('next')
    await cards[0]!.get(url).setValue('https://new.test')
    expect((doc.value.provider as JsonObject).p).toEqual({
      options: { api_key: 'next', base_url: 'https://new.test' },
    })
    for (const selector of [key, url]) {
      const input = cards[1]!.get(selector)
      expect(input.attributes('disabled')).toBeDefined()
      expect((input.element as HTMLInputElement).value).toBe('')
    }
    expect(update).toHaveBeenCalledTimes(3)
    await cards[2]!.get(key).setValue('next')
    await cards[2]!.get(url).setValue('https://new.test')
    expect((doc.value.provider as JsonObject).r).toEqual({
      options: { apiKey: 'next', baseURL: 'https://new.test' },
    })
    wrapper.unmount()
  })

  it('uses literal segments and routes provider aliases separately from extra options', async () => {
    const id = 'a.b/c'
    const changes: ConfigChange[] = ['api_key', 'apiKey', 'baseUrl', 'extra'].map((key) => ({
      id: key,
      path: ['provider', id, 'options', key],
      kind: 'set',
      blocked: false,
    }))
    changes.push({ path: ['provider', id, 'options', '__proto__'], kind: 'added', blocked: false })
    const request = vi.fn()
    const update = vi.fn()
    const wrapper = mount(
      defineComponent({
        setup() {
          provideEditHost({
            subscribed: () => true,
            target: (paths) => resetTarget(changes, paths),
            request,
          })
          return () => h(ProvidersSection, { doc: { provider: { [id]: {} } }, 'onUpdate:doc': update })
        },
      }),
      { global: i18nGlobal() },
    )
    await wrapper.get('.expand-btn').trigger('click')
    const buttons = wrapper.findAll('.form-row .actions .text-button')
    expect(buttons).toHaveLength(3)
    await buttons[0]!.trigger('click')
    expect(request).toHaveBeenLastCalledWith({ kind: 'items', ids: ['baseUrl'], draft_paths: [] })
    await buttons[1]!.trigger('click')
    // One group target; the server expands it to every saved ID in release_ids.
    expect(request).toHaveBeenLastCalledWith({ kind: 'items', ids: ['api_key'], draft_paths: [] })
    await buttons[2]!.trigger('click')
    expect(request).toHaveBeenLastCalledWith({
      kind: 'items',
      ids: ['extra'],
      draft_paths: [['provider', id, 'options', '__proto__']],
    })
    expect(update).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('does not offer child resets for an atomic ancestor or unrelated fields', () => {
    const changes: ConfigChange[] = [
      { id: 'block', path: ['agent', 'build', 'permission'], kind: 'set', blocked: false },
      { id: 'old', path: ['agent', 'build', 'spawn'], kind: 'removed', blocked: false },
      { path: ['agent', 'build', 'can_spawn'], kind: 'added', blocked: false },
    ]
    expect(resetTarget(changes, [['agent', 'build', 'permission', 'bash']])).toBeUndefined()
    expect(resetTarget(changes, [['agent', 'build', 'mode']])).toBeUndefined()
    expect(
      resetTarget(changes, [
        ['agent', 'build', 'can_spawn'],
        ['agent', 'build', 'spawn'],
      ]),
    ).toEqual({ kind: 'items', ids: ['old'], draft_paths: [] })
  })
})

describe('Visual sub-editor validation', () => {
  function mountFields(render: () => VNode) {
    let host!: ConfigSubEditorHost
    const wrapper = mount(
      defineComponent({
        setup() {
          host = provideConfigSubEditorHost()
          return render
        },
      }),
      { global: i18nGlobal() },
    )
    return { host, wrapper }
  }

  it('blocks sibling flushes until duplicate or incomplete rows are fixed', async () => {
    const entries = shallowRef({ A: '1', B: '2' })
    const update = vi.fn()
    const add = vi.fn()
    const { wrapper, host } = mountFields(() =>
      h('div', [
        h(KeyValueEditor, { modelValue: entries.value, 'onUpdate:modelValue': update }),
        h(StringListEditor, { modelValue: ['first'], 'onUpdate:modelValue': add }),
      ]),
    )
    await wrapper.get('.add-row input').setValue('second')
    expect(host.hasCommittableDraft.value).toBe(true)
    await wrapper.findAll('.key-input')[1]!.setValue('A')
    expect(update).not.toHaveBeenCalled()
    expect(host.hasUncommittedDraft.value).toBe(true)
    expect(host.hasValidationError.value).toBe(true)
    expect(host.hasCommittableDraft.value).toBe(false)
    host.flushPendingDrafts()
    expect(add).not.toHaveBeenCalled()
    entries.value = { ...entries.value }
    await nextTick()
    const input = wrapper.findAll('.key-input')[1]!
    expect((input.element as HTMLInputElement).value).toBe('A')
    await input.setValue('')
    expect(update).not.toHaveBeenCalled()
    await input.setValue('C')
    expect(update).toHaveBeenCalledExactlyOnceWith({ A: '1', C: '2' })
    host.flushPendingDrafts()
    expect(add).toHaveBeenCalledExactlyOnceWith(['first', 'second'])
    await wrapper.get('.kv-editor .footer button').trigger('click')
    await wrapper.findAll('.kv-row .secret-field input')[2]!.setValue('pending')
    expect(host.hasValidationError.value).toBe(true)
    expect(update).toHaveBeenCalledTimes(1)
    host.notifyExternalReset()
    await nextTick()
    expect(wrapper.findAll('.kv-row')).toHaveLength(2)
    expect(host.hasUncommittedDraft.value).toBe(false)
    wrapper.unmount()
  })

  it('keeps lossy numeric text on blur and distinguishes badInput from a clear', async () => {
    const update = vi.fn()
    const { wrapper, host } = mountFields(() =>
      h(NumberField, { modelValue: 9, 'onUpdate:modelValue': update }),
    )
    const input = wrapper.get('input')
    const element = input.element as HTMLInputElement
    for (const raw of ['0.10000000000000001', '9007199254740993']) {
      await input.setValue(raw)
      await input.trigger('blur')
      expect(element.value).toBe(raw)
      expect(host.hasValidationError.value).toBe(true)
    }
    element.value = ''
    const bad = vi.spyOn(element, 'validity', 'get').mockReturnValue({ badInput: true } as ValidityState)
    await input.trigger('input')
    await input.trigger('blur')
    expect(update).not.toHaveBeenCalled()
    expect(host.hasUncommittedDraft.value).toBe(true)
    bad.mockRestore()
    await input.setValue('0.1234567')
    expect(update).toHaveBeenCalledExactlyOnceWith(0.1234567)
    expect(host.hasValidationError.value).toBe(false)
    await input.setValue('')
    expect(update).toHaveBeenLastCalledWith(undefined)
    wrapper.unmount()
  })

  it('rejects duplicate and numeric keys that would reorder rules, including delay moves', async () => {
    const permission = vi.fn()
    const delay = vi.fn()
    const { wrapper, host } = mountFields(() =>
      h('div', [
        h(PermissionRulesEditor, {
          modelValue: { bash: { foo: 'DENY', bar: 'ask' } },
          'onUpdate:modelValue': permission,
        }),
        h(ToolDelaysEditor, { modelValue: { '1': 1, '*': 3 }, 'onUpdate:modelValue': delay }),
      ]),
    )
    const pattern = wrapper.findAll('.rule-row .pattern-input')[1]!
    for (const key of ['foo', '1', '']) {
      await pattern.setValue(key)
      expect(host.hasValidationError.value).toBe(true)
      expect(permission).not.toHaveBeenCalled()
    }
    await pattern.setValue('next')
    expect(permission).toHaveBeenCalledExactlyOnceWith({ bash: { foo: 'deny', next: 'ask' } })
    const first = wrapper.findAll('.delay-row')[0]!
    await first.findAll('button')[1]!.trigger('click')
    expect(host.hasValidationError.value).toBe(true)
    await first.get('.number-field').setValue('2')
    await first.get('.pattern-input').setValue('*')
    expect(delay).not.toHaveBeenCalled()
    await first.get('.pattern-input').setValue('bash')
    expect(host.hasValidationError.value).toBe(false)
    expect(delay).toHaveBeenCalledExactlyOnceWith({ '*': 3, bash: 2 })
    expect(Object.keys(delay.mock.calls[0]![0])).toEqual(['*', 'bash'])
    wrapper.unmount()
  })
})

describe('Visual options JSON editors, inline renames, and ConfigDialog validation / Discard', () => {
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

  async function mountConfigDialog(
    parsed: JsonObject,
    section?: 'providers' | 'agents' | 'mcp' | 'commands' | 'permissions',
    pin?: string[],
    locale = 'en',
  ) {
    const connection = useConnectionStore()
    connection.state = 'open'
    connection.hello = { cwd: '/work', protocol: PROTOCOL_VERSION, server_version: '0.2.8' }
    const dialogs = useDialogsStore()
    const workspace = useWorkspaceStore()
    workspace.cwd = '/work'

    const initial = makeConfigInfo(parsed)
    if (pin) {
      initial.files[0]!.subscription = {
        url: 'https://example.test/config',
        auto_update: true,
        interval_minutes: 60,
        update_on_startup: true,
      }
      initial.subscription_edits = {
        revision: 'r1',
        status: 'ready',
        changes: [{ id: 'pin', path: pin, kind: 'set', blocked: false }],
      }
    }
    const previewConfigReset = vi.spyOn(connection, 'previewConfigReset').mockRejectedValue(new Error())
    const getConfigFiles = vi.spyOn(connection, 'getConfigFiles').mockImplementation(async (file) => {
      if (!file || file === initial.selected_file) return initial
      return { ...initial, selected_file: file }
    })
    const saveConfigFile = vi
      .spyOn(connection, 'saveConfigFile')
      .mockImplementation(async (_file, content) => {
        const info = makeConfigInfo(JSON.parse(content) as JsonObject)
        info.raw_text = content
        if (initial.subscription_edits) {
          info.files = initial.files
          info.subscription_edits = { ...initial.subscription_edits, revision: 'r2' }
        }
        return info
      })
    const selectConfigFile = vi
      .spyOn(connection, 'selectConfigFile')
      .mockResolvedValue(makeConfigInfo(parsed))

    dialogs.open({ kind: 'config', section })
    const wrapper = mount(ConfigDialog, {
      props: { section },
      attachTo: document.body,
      global: { plugins: [pinia, createAppI18n([locale])] },
    })
    await flushPromises()
    return { wrapper, dialogs, getConfigFiles, saveConfigFile, selectConfigFile, previewConfigReset }
  }

  it('does not carry a revealed secret or unfinished header to another file', async () => {
    const profile = (apiKey: string) => ({ provider: { p: { options: { apiKey } } } })
    const { wrapper, getConfigFiles, saveConfigFile } = await mountConfigDialog(profile('first'), 'providers')
    const other = 'ref.json.1.bak'
    getConfigFiles.mockResolvedValueOnce({ ...makeConfigInfo(profile('second')), selected_file: other })
    await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.get('.secret-field .toggle').trigger('click')
    const key = 'input[aria-label="API key"]'
    expect(wrapper.get(key).attributes('type')).toBe('text')
    await wrapper.get('.kv-editor .footer button').trigger('click')
    await wrapper.get('.kv-row .secret-field input').setValue('pending')
    await wrapper.get('select.profile-select').setValue(other)
    await flushPromises()
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === 'Discard')!
      .trigger('click')
    await flushPromises()
    expect(getConfigFiles).toHaveBeenLastCalledWith(other, '/work')
    expect(saveConfigFile).not.toHaveBeenCalled()
    await wrapper.get('.card .expand-btn').trigger('click')
    expect(wrapper.get(key).attributes('type')).toBe('password')
    expect((wrapper.get(key).element as HTMLInputElement).value).toBe('second')
    expect(wrapper.find('.kv-row').exists()).toBe(false)
    wrapper.unmount()
  })

  it.each([{ v: null }, { v: 1 }, { v: [] }, { v: {} }])('variant snapshot survives #%#', async ({ v }) => {
    const models = { 'm::1': { variants: { '变:v': v } } }
    const { wrapper, previewConfigReset, saveConfigFile } = await mountConfigDialog(
      { provider: { a: { models }, b: {} } },
      'providers',
      ['provider', 'a'],
    )
    for (const toggle of wrapper.findAll('.card .expand-btn')) await toggle.trigger('click')
    await wrapper.get('.model-card .expand-btn').trigger('click')
    const variant = wrapper.get('.variant-card textarea')
    await variant.setValue('{bad')
    await variant.trigger('blur')
    const [first, second] = wrapper.findAll('.rename-row input')
    await second!.setValue('c')
    await second!.trigger('blur')
    expect(wrapper.findAll('.card-id')[1]!.text()).toBe('c')
    await first!.setValue('d')
    await first!.trigger('blur')
    expect(wrapper.get('.card-id').text()).toBe('a')
    await first!.setValue('a')
    for (let i = 0; i < 2; i++) await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    expect(wrapper.find('.json-pane').exists()).toBe(false)
    await wrapper.get('[role="listitem"] button').trigger('click')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect((wrapper.get('.variant-card textarea').element as HTMLTextAreaElement).value).toBe('{bad')
    expect(wrapper.get('.variant-card .error').text()).not.toBe('')
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(previewConfigReset).not.toHaveBeenCalled()
    await variant.setValue('{"ok":true}')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledExactlyOnceWith('ref.json', expect.any(String), '/work', 'r1', [])
    expect(JSON.parse(saveConfigFile.mock.calls[0]![1]).provider.a.models['m::1'].variants['变:v']).toEqual({
      ok: true,
    })
    wrapper.unmount()
  })

  it('does not normalize untouched null variants on rename', async () => {
    const models = { m: { variants: { v: null } } }
    const { wrapper, saveConfigFile } = await mountConfigDialog({ provider: { a: { models } } }, 'providers')
    await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.get('.model-card .expand-btn').trigger('click')
    await wrapper.get('.rename-row input').setValue('c')
    await wrapper.get('.rename-row input').trigger('blur')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(JSON.parse(saveConfigFile.mock.calls[0]![1]).provider.c.models).toEqual(models)
    wrapper.unmount()
  })

  it.each([
    ['agents', '.add-inline input', 'build', 'agent'],
    ['commands', '.add-inline input', '/', 'command'],
    ['providers', '.add-panel input.text-input', 'anthropic', 'provider'],
    ['mcp', '.add-panel input', '', 'mcp'],
    ['providers', '.models-editor > .add-inline input', 'm', 'models'],
    ['providers', '.variants-block input', '  ', 'variants'],
  ] as const)('explicit add drafts survive remount guards #%#', async (section, selector, invalid, field) => {
    const doc = { provider: { anthropic: { models: { m: {} } } } }
    const zh = section === 'commands'
    const { wrapper, dialogs, saveConfigFile, getConfigFiles } = await mountConfigDialog(
      doc,
      section,
      undefined,
      zh ? 'zh-CN' : 'en',
    )
    const nested = field === 'models' || field === 'variants'
    if (nested) {
      await wrapper.get('.card .expand-btn').trigger('click')
      await wrapper.get('.model-card .expand-btn').trigger('click')
    } else if (selector.includes('panel')) {
      await wrapper.get('.top-actions button').trigger('click')
    }
    const input = wrapper.get(selector)
    await input.setValue(invalid)
    await input.trigger('keydown.enter')
    expect((input.element as HTMLInputElement).value).toBe(invalid)
    expect(wrapper.text()).toContain(zh ? '请先添加此项' : 'Add this item first')
    const name = zh ? '/next' : '__proto__'
    await input.setValue(name)
    await input.trigger('keydown', { key: 'Enter', isComposing: true })
    if (nested) {
      const rename = wrapper.get('.rename-row input')
      await rename.setValue('q')
      await rename.trigger('blur')
      await rename.trigger('keydown.enter')
      await wrapper.get('.rename-row button').trigger('click')
      expect(wrapper.get('.card-id').text()).toBe('anthropic')
      await rename.setValue('anthropic')
      await wrapper.get('.models-editor .chip-btn').trigger('click')
    }
    if (field === 'mcp') await wrapper.findAll('.top-actions button')[1]!.trigger('click')
    if (field === 'provider') {
      wrapper.getComponent({ name: 'SelectField' }).vm.$emit('update:modelValue', 'openai')
      await flushPromises()
    }
    for (const key of ['s', 'z', 'y']) {
      window.dispatchEvent(new KeyboardEvent('keydown', { key, metaKey: true }))
    }
    dialogs.requestClose()
    await flushPromises()
    expect(dialogs.current?.kind).toBe('config')
    expect(wrapper.find('.prompt-bar').exists()).toBe(true)
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    expect((wrapper.get(selector).element as HTMLInputElement).value).toBe(name)
    await wrapper
      .findAll('.prompt-bar button')
      .find((b) => b.text() === (zh ? '取消' : 'Cancel'))!
      .trigger('click')
    await input.trigger('keydown.enter')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledExactlyOnceWith('ref.json', expect.any(String), '/work')
    const saved = JSON.parse(saveConfigFile.mock.calls[0]![1])
    const models = saved.provider.anthropic.models
    let map = saved[field]
    if (field === 'models') map = models
    if (field === 'variants') map = models.m.variants
    expect(Object.hasOwn(map, zh ? 'next' : name)).toBe(true)
    wrapper.unmount()
  })

  it('does not auto-create an inline addition on preview, mode change or save and continue', async () => {
    const { wrapper, previewConfigReset, saveConfigFile, dialogs } = await mountConfigDialog(
      { model: 'm' },
      'commands',
      ['model'],
    )
    const input = wrapper.get('.add-inline input')
    await input.setValue('/next')
    await wrapper.get('[role="listitem"] button').trigger('click')
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.nav-item').trigger('click')
    dialogs.requestClose()
    await flushPromises()
    await wrapper.get('.prompt-bar button:last-child').trigger('click')
    await flushPromises()
    expect((wrapper.get('.add-inline input').element as HTMLInputElement).value).toBe('/next')
    expect(previewConfigReset).not.toHaveBeenCalled()
    expect(saveConfigFile).not.toHaveBeenCalled()
    await wrapper.get('.prompt-bar button').trigger('click')
    await input.setValue('')
    dialogs.requestClose()
    expect(dialogs.current).toBeUndefined()
    wrapper.unmount()
  })

  it.each(['providers', 'mcp'] as const)(
    'opening and cancelling add leaves no draft #%#',
    async (section) => {
      const { wrapper, saveConfigFile, dialogs } = await mountConfigDialog({}, section)
      await wrapper.get('.top-actions button').trigger('click')
      expect(wrapper.text()).not.toContain('Add this item first')
      await wrapper.get('.add-panel input.text-input').setValue('')
      expect(wrapper.text()).toContain('Add this item first')
      await wrapper.get('.add-panel-footer button').trigger('click')
      dialogs.requestClose()
      expect(dialogs.current).toBeUndefined()
      expect(saveConfigFile).not.toHaveBeenCalled()
      wrapper.unmount()
    },
  )

  const panelId = '.add-panel input.text-input'
  const presetSelect = '.add-panel select'
  const createProvider = '.add-panel-footer button:last-child'

  it('typed id survives a matching suggestion', async (): Promise<void> => {
    const host = await mountConfigDialog({}, 'providers')
    const { wrapper } = host
    try {
      const section = wrapper.getComponent(ProvidersSection)
      await wrapper.get('.top-actions button').trigger('click')
      const input = wrapper.get(panelId).element as HTMLInputElement
      await wrapper.get(panelId).setValue('openai')
      await wrapper.get(presetSelect).setValue('openai')
      await wrapper.get(presetSelect).setValue('anthropic')
      await shortcut()
      expect(wrapper.get(panelId).element).toBe(input)
      expect({
        id: input.value,
        pending: wrapper.find('.add-panel [role="status"]').exists(),
        cards: wrapper.findAll('.card').length,
        updates: section.emitted('update:doc')?.length ?? 0,
        saves: host.saveConfigFile.mock.calls.length,
      }).toEqual({ id: 'openai', pending: true, cards: 0, updates: 0, saves: 0 })
      await checkBlocked(host)
      expect((wrapper.get(presetSelect).element as HTMLSelectElement).value).toBe('anthropic')
      await wrapper.get(createProvider).trigger('click')
      expect(wrapper.findAll('.card-id').map((node) => node.text())).toEqual(['openai'])
      await shortcut()
      const options = { apiKey: '{env:ANTHROPIC_API_KEY}' }
      await expectSaved(host, { provider: { openai: { options } } })
    } finally {
      wrapper.unmount()
    }
  })

  it.each(['automatic', 'empty', 'duplicate', 'restored', 'same', 'cancel', 'created', 'ime', 'sibling'])(
    'automatic suggestions are scoped to one panel #%#',
    async (scenario: string): Promise<void> => {
      const provider: JsonObject = { p: {} }
      if (scenario === 'automatic') provider.openai = {}
      const host = await mountConfigDialog({ provider }, 'providers')
      const { wrapper } = host
      try {
        const section = wrapper.getComponent(ProvidersSection)
        const open = () => wrapper.get('.top-actions button').trigger('click')
        const readId = () => (wrapper.get(panelId).element as HTMLInputElement).value
        await open()
        expect(readId()).toBe('anthropic')
        const input = wrapper.get(panelId)
        let expected = 'openai'
        if (scenario === 'automatic') {
          expected = 'openai-2'
        } else if (scenario === 'empty' || scenario === 'duplicate') {
          expected = scenario === 'empty' ? '' : 'p'
          await input.setValue(expected)
          await input.trigger('keydown.enter')
          expect(wrapper.get(createProvider).attributes('disabled')).toBeDefined()
          expect(section.emitted('update:doc')).toBeUndefined()
        } else if (scenario === 'restored' || scenario === 'same') {
          if (scenario === 'restored') await input.setValue('other')
          inputEvent(input.element as HTMLInputElement, 'anthropic')
          await nextTick()
          expect(wrapper.find('.add-panel [role="status"]').exists()).toBe(false)
          expect(wrapper.findAll('.footer-actions button')).toHaveLength(1)
          expected = 'anthropic'
        } else if (scenario === 'cancel' || scenario === 'created') {
          await input.setValue(' custom-id ')
          if (scenario === 'cancel') await wrapper.get('.add-panel-footer button').trigger('click')
          else await input.trigger('keydown.enter')
          expect(wrapper.find('.add-panel').exists()).toBe(false)
          if (scenario === 'created') expect(cardOf(host, 'custom-id').exists()).toBe(true)
          await open()
          expect(readId()).toBe('anthropic')
        } else if (scenario === 'ime') {
          await input.trigger('compositionstart')
          inputEvent(input.element as HTMLInputElement, 'anthropic')
          await input.trigger('keydown', { key: 'Enter', isComposing: true })
          expect(section.emitted('update:doc')).toBeUndefined()
          await input.trigger('compositionend')
          expected = 'anthropic'
        } else {
          await input.setValue('openai')
          await expandCard(host, 'p')
          await cardOf(host, 'p').get('input[placeholder="p"]').setValue('changed')
        }
        await wrapper.get(presetSelect).setValue('openai')
        expect(readId()).toBe(expected)
        if (scenario === 'sibling') {
          await wrapper.get(presetSelect).setValue('anthropic')
          expect(readId()).toBe('openai')
        }
        await shortcut()
        expectNoRequest(host)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it('keeps two variant additions independent across edits and discard', async () => {
    const { wrapper, getConfigFiles, saveConfigFile } = await mountConfigDialog(
      { provider: { p: { models: { a: {}, b: {} } } } },
      'providers',
    )
    await wrapper.get('.card .expand-btn').trigger('click')
    for (const button of wrapper.findAll('.model-card .expand-btn')) await button.trigger('click')
    const [a, b] = wrapper.findAll('.variants-block input')
    await a!.setValue('one')
    await b!.setValue('two')
    await a!.trigger('keydown.enter')
    await wrapper.get('select.profile-select').setValue('ref.json.1.bak')
    expect((b!.element as HTMLInputElement).value).toBe('two')
    expect(getConfigFiles).toHaveBeenCalledTimes(1)
    await wrapper
      .findAll('.prompt-bar button')
      .find((btn) => btn.text() === 'Discard')!
      .trigger('click')
    await flushPromises()
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(getConfigFiles).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })

  it('keeps invalid model and variant drafts mounted and blocks rename, save and preview', async () => {
    const { wrapper, previewConfigReset, saveConfigFile } = await mountConfigDialog(
      { provider: { p: { name: 'P', models: { 'm::1': { variants: { v: {} } } } } } },
      'providers',
      ['provider', 'p', 'name'],
    )
    const toggle = wrapper.get('.card .expand-btn')
    await toggle.trigger('click')
    await wrapper.get('.model-card .expand-btn').trigger('click')
    const model = 'textarea[aria-label="Model options (JSON object)"]'
    const variant = '.variant-card textarea'
    await wrapper.get(model).setValue('{ bad model')
    await wrapper.get(variant).setValue('{ bad variant')
    await wrapper.get('.rename-row input').setValue('q')
    await wrapper.get('.rename-row input').trigger('blur')
    expect(wrapper.get('.card-id').text()).toBe('p')
    expect(wrapper.get('.rename-row button').attributes('disabled')).toBeDefined()
    await toggle.trigger('click')
    await wrapper.get('[role="listitem"] button').trigger('click')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await wrapper.findAll('.nav-item')[2]!.trigger('click')
    await flushPromises()
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(previewConfigReset).not.toHaveBeenCalled()
    await toggle.trigger('click')
    expect((wrapper.get(model).element as HTMLTextAreaElement).value).toBe('{ bad model')
    expect((wrapper.get(variant).element as HTMLTextAreaElement).value).toBe('{ bad variant')
    wrapper.unmount()
  })

  it('allows renaming another provider without clearing invalid options or model drafts', async () => {
    const { wrapper, saveConfigFile } = await mountConfigDialog(
      { provider: { a: { models: { m: {} } }, b: {} } },
      'providers',
    )
    for (const toggle of wrapper.findAll('.card .expand-btn')) await toggle.trigger('click')
    await wrapper.get('.model-card .expand-btn').trigger('click')
    const extra = 'textarea[aria-label="Extra SDK options (JSON object)"]'
    const model = 'textarea[aria-label="Model options (JSON object)"]'
    await wrapper.get(extra).setValue('{ bad provider')
    await wrapper.get(model).setValue('{ bad model')
    const second = wrapper.findAll('.rename-row')[1]!
    await second.get('input').setValue('c')
    expect(second.get('button').attributes('disabled')).toBeUndefined()
    await second.get('input').trigger('blur')
    expect(wrapper.findAll('.card-id')[1]!.text()).toBe('c')
    expect((wrapper.get(extra).element as HTMLTextAreaElement).value).toBe('{ bad provider')
    expect((wrapper.get(model).element as HTMLTextAreaElement).value).toBe('{ bad model')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  type DraftDialog = Awaited<ReturnType<typeof mountConfigDialog>>

  function cardOf({ wrapper }: DraftDialog, id: string) {
    return wrapper.findAll('.card').find((card) => card.get('.card-id').text() === id)!
  }

  async function expandCard(host: DraftDialog, id: string): Promise<void> {
    await cardOf(host, id).get('.expand-btn').trigger('click')
  }

  function inputEvent(input: HTMLInputElement, value: string): void {
    input.value = value
    input.dispatchEvent(new Event('input', { bubbles: true }))
  }

  async function shortcut(): Promise<void> {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
  }

  function expectNoRequest(host: DraftDialog): void {
    expect(host.saveConfigFile).not.toHaveBeenCalled()
    expect(host.previewConfigReset).not.toHaveBeenCalled()
    expect(host.selectConfigFile).not.toHaveBeenCalled()
    expect(host.getConfigFiles).toHaveBeenCalledTimes(1)
    expect(host.dialogs.current?.kind).toBe('config')
  }

  async function checkBlocked(host: DraftDialog, pinned = false): Promise<void> {
    const { wrapper, dialogs } = host
    const section = wrapper.get('.nav-item.active').element
    await shortcut()
    await wrapper.get('.footer-actions button:last-child').trigger('click')
    if (pinned) await wrapper.get('[role="listitem"] button').trigger('click')
    await wrapper.findAll('.topbar-right [role="radio"]')[1]!.trigger('click')
    await wrapper.get('.nav-item').trigger('click')
    await flushPromises()
    expect(wrapper.find('.json-pane').exists()).toBe(false)
    expect(wrapper.get('.nav-item.active').element).toBe(section)
    dialogs.requestClose()
    await flushPromises()
    await wrapper.get('.prompt-actions button:last-child').trigger('click')
    await flushPromises()
    expectNoRequest(host)
    await wrapper.get('.prompt-actions button').trigger('click')
    expect(wrapper.find('.prompt-bar').exists()).toBe(false)
  }

  async function expectSaved(host: DraftDialog, expected: JsonObject, pinned = false): Promise<void> {
    const { saveConfigFile } = host
    if (pinned) {
      expect(saveConfigFile).toHaveBeenCalledExactlyOnceWith(
        'ref.json',
        expect.any(String),
        '/work',
        'r1',
        [],
      )
    } else {
      expect(saveConfigFile).toHaveBeenCalledExactlyOnceWith('ref.json', expect.any(String), '/work')
    }
    const saved = JSON.parse(saveConfigFile.mock.calls[0]![1])
    expect(saved).toEqual(expected)
    expect(JSON.stringify(saved)).toBe(JSON.stringify(expected))
    await shortcut()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    expect(host.wrapper.findAll('.footer-actions button')).toHaveLength(1)
  }

  const modelDraft = '.models-editor > .add-inline input'
  const modelDelete = '.model-card-head .delete-btn'
  const providerEnv = 'input[placeholder="OPENAI_API_KEY"]'

  const expandModel = '.model-card-head .expand-btn'
  const modelName = '.model-card-body input.text-input:not(.mono)'
  const variantDelete = '.variant-head .delete-btn'
  const variantDraft = '.variants-block .add-inline input'

  it.each(['provider', 'child', 'base', 'key', 'extra', 'blur', 'options', 'variant-name', 'variant'])(
    'provider and model writes share the current root after deletion #%#',
    async (scenario: string): Promise<void> => {
      const p = { name: 'P', models: { m: { variants: { v: {} } } } }
      const host = await mountConfigDialog({ provider: { p } }, 'providers')
      const { wrapper } = host
      try {
        await expandCard(host, 'p')
        await wrapper.get(expandModel).trigger('click')
        const section = wrapper.getComponent(ProvidersSection)
        const models = wrapper.getComponent(ProviderModelsEditor)
        const variant = scenario === 'variant'
        const model = ['blur', 'options', 'variant-name'].includes(scenario)
        const parentDelete = model ? modelDelete : cardDelete
        const target = variant ? variantDelete : parentDelete
        const remove = wrapper.get(target).element as HTMLButtonElement
        const selectors: Record<string, string> = {
          provider: 'input[placeholder="p"]',
          child: modelName,
          base: 'input[placeholder="https://api.example.com/v1"]',
          key: 'input[aria-label="API key"]',
          extra: 'textarea[aria-label="Extra SDK options (JSON object)"]',
          blur: modelName,
          options: '.model-card-body textarea',
          'variant-name': variantDraft,
          variant: '.variant-card textarea',
        }
        const old = wrapper.get(selectors[scenario]!).element
        let final: JsonObject = {}
        if (variant) final = { provider: { p: { name: 'P', models: { m: {} } } } }
        if (model) final = { provider: { p: { name: 'P' } } }
        remove.click()
        expect(section.emitted('update:doc')).toEqual([[final]])
        if (old instanceof HTMLTextAreaElement) {
          old.value = variant ? '{"edit":true}' : '{bad'
          old.dispatchEvent(new Event('input', { bubbles: true }))
        } else if (scenario === 'blur') old.dispatchEvent(new Event('blur'))
        else inputEvent(old as HTMLInputElement, 'late')
        expect(section.emitted('update:doc')).toEqual([[final]])
        expect(models.emitted('update:doc')).toEqual(model || variant ? [[final]] : undefined)
        await nextTick()
        expect(wrapper.find(target).exists()).toBe(false)
        expect(wrapper.find('.card [role="alert"]').exists()).toBe(false)
        expect(section.props('doc')).toEqual(final)
        await shortcut()
        await expectSaved(host, final)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['parent', 'sibling', 'alias', 'variant'])(
    'provider and model writes share the current root for live targets #%#',
    async (scenario: string): Promise<void> => {
      const p = { name: 'P', models: { m: { variants: { v: {} } } }, other: {} }
      const q = { models: { 'm::1': { variants: { ['__proto__']: null }, other: {} } } }
      const host = await mountConfigDialog({ provider: { p, q } }, 'providers')
      const { wrapper } = host
      try {
        await expandCard(host, 'p')
        await expandCard(host, 'q')
        await cardOf(host, 'q').get(expandModel).trigger('click')
        const section = wrapper.getComponent(ProvidersSection)
        const parent = scenario === 'parent' || scenario === 'alias'
        const remove = cardOf(host, 'p').get(parent ? modelDelete : cardDelete).element as HTMLButtonElement
        const remaining = { name: 'P', other: {} }
        const first = { provider: parent ? { p: remaining, q } : { q } }
        let final: JsonObject
        if (scenario === 'variant') {
          const text = cardOf(host, 'q').get('.variant-card textarea').element as HTMLTextAreaElement
          remove.click()
          text.value = '{"edit":true}'
          text.dispatchEvent(new Event('input', { bubbles: true }))
          const variants = { ['__proto__']: { edit: true } }
          final = { provider: { q: { models: { 'm::1': { variants, other: {} } } } } }
        } else if (parent) {
          const alias = scenario === 'alias'
          const selector = alias
            ? 'input[placeholder="https://api.example.com/v1"]'
            : 'input[placeholder="p"]'
          const input = cardOf(host, 'p').get(selector).element as HTMLInputElement
          remove.click()
          inputEvent(input, alias ? remoteUrl : 'edit')
          const edit = alias ? { options: { baseURL: remoteUrl } } : { name: 'edit' }
          final = { provider: { p: { ...remaining, ...edit }, q } }
        } else {
          const input = cardOf(host, 'q').get(modelName).element as HTMLInputElement
          remove.click()
          inputEvent(input, 'edit')
          const models = { 'm::1': { ...q.models['m::1'], name: 'edit' } }
          final = { provider: { q: { models } } }
        }
        expect(section.emitted('update:doc')).toEqual([[first], [final]])
        await nextTick()
        expect(section.props('doc')).toEqual(final)
        await shortcut()
        await expectSaved(host, final)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['model', 'variant'])(
    'deleted names become available only after removal feedback #%#',
    async (scenario: string): Promise<void> => {
      const p = { name: 'P', models: { m: { variants: { v: { old: true } } } } }
      const host = await mountConfigDialog({ provider: { p } }, 'providers')
      const { wrapper } = host
      try {
        const variant = scenario === 'variant'
        const selector = variant ? variantDraft : modelDraft
        const name = variant ? 'v' : 'm'
        await expandCard(host, 'p')
        await wrapper.get(expandModel).trigger('click')
        await wrapper.get(selector).setValue(name)
        const input = wrapper.get(selector).element as HTMLInputElement
        const remove = wrapper.get(variant ? variantDelete : modelDelete).element as HTMLButtonElement
        const section = wrapper.getComponent(ProvidersSection)
        remove.click()
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }))
        await nextTick()
        expect(section.emitted('update:doc')).toHaveLength(1)
        expect((wrapper.get(selector).element as HTMLInputElement).value).toBe(name)
        await wrapper.get(selector).trigger('keydown.enter')
        expect(section.emitted('update:doc')).toHaveLength(2)
        await shortcut()
        const m = variant ? { variants: { v: {} } } : {}
        await expectSaved(host, { provider: { p: { name: 'P', models: { m } } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  const proxyMode = 'select[aria-label="Proxy"]'
  const proxyInput = 'input[aria-label="Proxy URL"]'
  const proxyA = 'http://a.example.test:8080'
  const proxyC = 'http://c.example.test:8080'

  function expectProxy(host: DraftDialog, id: string, mode: string, url?: string): void {
    const card = cardOf(host, id)
    expect((card.get(proxyMode).element as HTMLSelectElement).value).toBe(mode)
    if (url === undefined) expect(card.find(proxyInput).exists()).toBe(false)
    else expect((card.get(proxyInput).element as HTMLInputElement).value).toBe(url)
  }

  // Check synchronous publication separately from Vue's feedback and the later Save receipt.
  function proxyTrace(host: DraftDialog, initial: JsonObject) {
    const section = host.wrapper.getComponent(ProvidersSection)
    const events: [JsonObject][] = []
    function published(next?: JsonObject): void {
      if (next) events.push([next])
      const actual = section.emitted('update:doc') ?? []
      expect(actual).toEqual(events)
      expect(JSON.stringify(actual)).toBe(JSON.stringify(events))
    }
    function feedback(next?: JsonObject): void {
      published(next)
      const expected = events.at(-1)?.[0] ?? initial
      expect(section.props('doc')).toEqual(expected)
      expect(JSON.stringify(section.props('doc'))).toBe(JSON.stringify(expected))
      expect(host.wrapper.find('.banner.error, .card .error').exists()).toBe(false)
    }
    return { published, feedback }
  }

  async function expectProxySaved(
    host: DraftDialog,
    expected: JsonObject,
    controls: Record<string, [string, string?]>,
  ): Promise<void> {
    const { wrapper } = host
    const old = wrapper.getComponent(ProvidersSection).element
    expectNoRequest(host)
    expect(wrapper.get(footerSave).attributes('disabled')).toBeUndefined()
    await shortcut()
    await expectSaved(host, expected)
    const section = wrapper.getComponent(ProvidersSection)
    expect(section.element).not.toBe(old)
    expect(section.props('doc')).toEqual(expected)
    expect(JSON.stringify(section.props('doc'))).toBe(JSON.stringify(expected))
    expect(section.findAll('.card-id').map((id) => id.text())).toEqual(Object.keys(controls))
    for (const [id, [mode, url]] of Object.entries(controls)) {
      await expandCard(host, id)
      expectProxy(host, id, mode, url)
    }
    expect(wrapper.find('.banner.error, .card .error').exists()).toBe(false)
    expect(host.getConfigFiles.mock.calls).toEqual([[undefined, '/work']])
    expect(host.previewConfigReset).not.toHaveBeenCalled()
    expect(host.selectConfigFile).not.toHaveBeenCalled()
  }

  it.each(['prune-url', 'prune-mode', 'explicit', 'survives', 'sibling-rename'])(
    'provider proxy state follows the live card #%#',
    async (scenario: string): Promise<void> => {
      const modeOnly = scenario === 'prune-mode'
      const explicit = scenario === 'explicit'
      const survives = scenario === 'survives'
      const siblings = scenario === 'sibling-rename'
      const models = { m: {} }
      const remaining = survives ? { name: 'P', models } : { models }
      const p = modeOnly ? remaining : { ...remaining, options: { proxy: proxyA } }
      const q = { name: 'Q' }
      const r = { name: 'R', options: { proxy: proxyC } }
      const off = { name: 'R', options: { proxy: 'none' } }
      const parsed = { provider: siblings ? { p, q, r } : { p } }
      const host = await mountConfigDialog(parsed, 'providers')
      const { wrapper } = host
      try {
        const { feedback } = proxyTrace(host, parsed)
        await expandCard(host, 'p')
        const old = cardOf(host, 'p').element
        if (siblings) {
          await expandCard(host, 'q')
          await expandCard(host, 'r')
          await cardOf(host, 'r').get(proxyMode).setValue('none')
          feedback({ provider: { p, q, r: off } })
          expectProxy(host, 'r', 'none')
        }
        if (modeOnly) {
          await cardOf(host, 'p').get(proxyMode).setValue('custom')
          feedback()
          expectProxy(host, 'p', 'custom', '')
        } else {
          expectProxy(host, 'p', 'custom', proxyA)
          await cardOf(host, 'p').get(proxyMode).setValue('inherit')
          feedback({ provider: siblings ? { p: remaining, q, r: off } : { p: remaining } })
          expectProxy(host, 'p', 'inherit')
        }

        const editor = wrapper.getComponent(ProviderModelsEditor)
        expect(editor.props('providerId')).toBe('p')
        const target = explicit ? cardDelete : modelDelete
        const remove = cardOf(host, 'p').get(target).element as HTMLButtonElement
        expect(remove.disabled).toBe(false)
        let after: JsonObject = {}
        if (siblings) after = { provider: { q, r: off } }
        if (survives) after = { provider: { p: { name: 'P' } } }
        remove.click()
        expect(editor.emitted('update:doc')).toEqual(explicit ? undefined : [[after]])
        await nextTick()
        feedback(after)
        expect(old.isConnected).toBe(survives)
        expect(wrapper.find(modelDelete).exists()).toBe(false)
        if (survives) {
          await expandCard(host, 'p')
          await expandCard(host, 'p')
          feedback()
          await cardOf(host, 'p').get(proxyMode).setValue('custom')
          const expected = { provider: { p: { name: 'P', options: { proxy: proxyA } } } }
          feedback(expected)
          expectProxy(host, 'p', 'custom', proxyA)
          await expectProxySaved(host, expected, { p: ['custom', proxyA] })
          return
        }

        const rename = async (id: string, target: string): Promise<void> => {
          await cardOf(host, id).get('.rename-row input').setValue(target)
          feedback()
          await cardOf(host, id).get('.rename-row input').trigger('keydown.enter')
        }
        const preset = { options: { apiKey: '{env:ANTHROPIC_API_KEY}' } }
        if (siblings) {
          await rename('q', 'p')
          feedback({ provider: { p: q, r: off } })
        } else {
          expect(wrapper.find('.card').exists()).toBe(false)
          await wrapper.get('.top-actions button').trigger('click')
          await wrapper.get(panelId).setValue('p')
          feedback()
          await wrapper.get(createProvider).trigger('click')
          feedback({ provider: { p: preset } })
        }
        expect(cardOf(host, 'p').element).not.toBe(old)
        expectProxy(host, 'p', 'inherit')
        await cardOf(host, 'p').get(proxyMode).setValue('custom')
        feedback()
        expectProxy(host, 'p', 'custom', '')
        if (siblings) {
          await rename('r', 's')
          feedback({ provider: { p: q, s: off } })
          await cardOf(host, 's').get(proxyMode).setValue('custom')
          const expected = { provider: { p: q, s: r } }
          feedback(expected)
          expectProxy(host, 's', 'custom', proxyC)
          await expectProxySaved(host, expected, { p: ['inherit'], s: ['custom', proxyC] })
        } else {
          await expectProxySaved(host, { provider: { p: preset } }, { p: ['inherit'] })
        }
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['none', 'system', 'inherit', 'reset', 'remember', 'late-blur', 'sibling', 'deleted'])(
    'provider proxy input belongs to the current branch #%#',
    async (scenario: string): Promise<void> => {
      const sibling = scenario === 'sibling'
      const deleted = scenario === 'deleted'
      const blur = scenario === 'late-blur'
      const proxyB = 'http://b.example.test:8080'
      const spaced = `  ${proxyC}  `
      const withProxy = (proxy: string) => ({ name: 'P', options: { proxy } })
      const p = withProxy(proxyA)
      const q = { options: { proxy: proxyC } }
      const parsed = { provider: sibling ? { p, q } : { p } }
      const host = await mountConfigDialog(parsed, 'providers')
      const { wrapper } = host
      try {
        const { published, feedback } = proxyTrace(host, parsed)
        await expandCard(host, 'p')
        if (sibling) await expandCard(host, 'q')
        const input = (id: string) => cardOf(host, id).get(proxyInput).element as HTMLInputElement
        const edited = { provider: { p: withProxy(proxyC) } }
        expectProxy(host, 'p', 'custom', proxyA)
        if (blur) {
          inputEvent(input('p'), spaced)
          await nextTick()
          feedback(edited)
          expectProxy(host, 'p', 'custom', spaced)
        }
        const card = cardOf(host, 'p')
        const select = card.get(proxyMode).element as HTMLSelectElement
        const old = input(sibling ? 'q' : 'p')
        expect(select.disabled).toBe(false)
        expect(old.disabled).toBe(false)
        const inherit = scenario === 'inherit' || scenario === 'reset'
        const explicitMode = scenario === 'system' ? 'system' : 'none'
        const mode = inherit ? 'inherit' : explicitMode
        const switched = inherit ? { name: 'P' } : withProxy(mode)
        const first = deleted ? {} : { provider: sibling ? { p: switched, q } : { p: switched } }
        const both = { provider: { p: switched, q: { options: { proxy: proxyB } } } }

        // Synthetic same-stack events: the old branch is still mounted until Vue renders.
        if (deleted) (card.get(cardDelete).element as HTMLButtonElement).click()
        else if (scenario === 'reset') {
          const reset = select.closest('.form-row')!.querySelector<HTMLButtonElement>('.text-button')!
          reset.click()
        } else {
          select.value = mode
          select.dispatchEvent(new Event('change', { bubbles: true }))
        }
        published(first)
        expect(old.isConnected).toBe(true)
        if (blur) old.dispatchEvent(new Event('blur'))
        else inputEvent(old, proxyB)
        published(sibling ? both : undefined)
        await nextTick()
        feedback()

        if (deleted) {
          expect(wrapper.find('.card').exists()).toBe(false)
          await expectProxySaved(host, {}, {})
          return
        }
        expectProxy(host, 'p', mode)
        if (sibling) {
          expectProxy(host, 'q', 'custom', proxyB)
          await expectProxySaved(host, both, { p: ['none'], q: ['custom', proxyB] })
        } else if (scenario === 'remember' || blur) {
          await cardOf(host, 'p').get(proxyMode).setValue('custom')
          feedback(blur ? edited : parsed)
          expectProxy(host, 'p', 'custom', blur ? spaced : proxyA)
          if (blur) input('p').dispatchEvent(new Event('blur'))
          else inputEvent(input('p'), proxyC)
          await nextTick()
          feedback(blur ? undefined : edited)
          expectProxy(host, 'p', 'custom', proxyC)
          await expectProxySaved(host, edited, { p: ['custom', proxyC] })
        } else {
          await expectProxySaved(host, first, { p: [mode] })
        }
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['name', 'env', 'both'])(
    'last model keeps its provider draft #%#',
    async (scenario: string): Promise<void> => {
      const host = await mountConfigDialog({ provider: { p: { models: { m: {} } } } }, 'providers')
      const { wrapper } = host
      try {
        const section = wrapper.getComponent(ProvidersSection)
        const name = scenario !== 'env'
        const env = scenario !== 'name'
        await expandCard(host, 'p')
        if (name) await wrapper.get(modelDraft).setValue('n')
        if (env) await wrapper.get(providerEnv).setValue('ENV_ONE')
        const card = cardOf(host, 'p').element
        const model = wrapper.get('.model-key').element
        const before = section.emitted('update:doc')?.length ?? 0
        await wrapper.get(modelDelete).trigger('click')
        await nextTick()
        const root: Element = wrapper.element
        const retained = {
          card: root.querySelector('.card') === card,
          model: root.querySelector('.model-key') === model,
          name: root.querySelector<HTMLInputElement>(modelDraft)?.value,
          env: root.querySelector<HTMLInputElement>(providerEnv)?.value,
          hint: wrapper.find('.model-card [role="status"]').exists(),
          updates: (section.emitted('update:doc')?.length ?? 0) - before,
        }
        await shortcut()
        expect({ ...retained, saves: host.saveConfigFile.mock.calls.length }).toEqual({
          card: true,
          model: true,
          name: name ? 'n' : '',
          env: env ? 'ENV_ONE' : '',
          hint: true,
          updates: 0,
          saves: name ? 0 : 1,
        })
        if (name) {
          await expandCard(host, 'p')
          await expandCard(host, 'p')
          await checkBlocked(host)
          expect((wrapper.get(modelDraft).element as HTMLInputElement).value).toBe('n')
          await wrapper.get('.models-editor > .add-inline button').trigger('click')
          await shortcut()
        }
        const models = name ? { m: {}, n: {} } : { m: {} }
        await expectSaved(host, { provider: { p: env ? { models, env: ['ENV_ONE'] } : { models } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['same-tick', 'rename', 'header', 'extra', 'second', 'name', 'unknown', 'clean', 'discard'])(
    'last model gate is live and local #%#',
    async (scenario: string): Promise<void> => {
      const key = scenario === 'discard' ? '__proto__' : 'm::1'
      const models = { [key]: { other: 1 } }
      const p: JsonObject = { models }
      if (scenario === 'name') p.name = 'P'
      if (scenario === 'unknown') p.other = {}
      if (scenario === 'second') p.models = { ...models, second: {} }
      const provider: JsonObject = { p }
      if (scenario === 'rename' || scenario === 'header') provider.q = { models }
      const pinned = scenario === 'header'
      const host = await mountConfigDialog({ provider }, 'providers', pinned ? ['provider', 'p'] : undefined)
      const { wrapper } = host
      try {
        const section = wrapper.getComponent(ProvidersSection)
        const card = () => cardOf(host, 'p')
        await expandCard(host, 'p')
        const button = card().get(modelDelete).element as HTMLButtonElement
        const draft = card().get(modelDraft).element as HTMLInputElement
        const extra = 'textarea[aria-label="Extra SDK options (JSON object)"]'
        if (scenario === 'rename') {
          await card().get('.rename-row input').setValue('q')
          await card().get('.rename-row input').trigger('blur')
          expect(card().get('.error').text()).not.toBe('')
        } else if (pinned) {
          await card().get('.kv-editor .footer button').trigger('click')
          await card().get('.kv-row .secret-field input').setValue('draft')
        } else if (scenario === 'extra') {
          await card().get(extra).setValue('{bad')
        } else if (scenario === 'same-tick') {
          inputEvent(draft, 'n')
          expect(button.disabled).toBe(false)
        } else if (scenario !== 'clean') {
          await card().get(modelDraft).setValue('n')
        }
        button.click()
        await nextTick()
        if (scenario === 'clean') {
          await shortcut()
          await expectSaved(host, {})
          return
        }
        if (['second', 'name', 'unknown'].includes(scenario)) {
          expect(section.emitted('update:doc')).toHaveLength(1)
          expect(card().get(modelDraft).element).toBe(draft)
          expect(draft.value).toBe('n')
          await card().get('.models-editor > .add-inline button').trigger('click')
          await shortcut()
          const remaining = scenario === 'second' ? { second: {}, n: {} } : { n: {} }
          const expected: JsonObject = { ...p }
          delete expected.models
          await expectSaved(host, { provider: { p: { ...expected, models: remaining } } })
          return
        }
        expect(section.emitted('update:doc')).toBeUndefined()
        expect(card().get('.model-key').text()).toBe(key)
        expect(card().get('.model-card [role="status"]').text()).not.toBe('')
        if (pinned) {
          await expandCard(host, 'q')
          await cardOf(host, 'q').get(modelDelete).trigger('click')
          expect(wrapper.findAll('.card')).toHaveLength(1)
        }
        await checkBlocked(host, pinned)
        if (scenario === 'same-tick') {
          expect(draft.value).toBe('n')
          await card().get(modelDraft).setValue('')
          expect(card().get(modelDelete).element).toBe(button)
          button.click()
          await nextTick()
          await shortcut()
          await expectSaved(host, {})
        } else if (pinned) {
          await card().get('.key-input').setValue('K')
          await shortcut()
          const options = { headers: { K: 'draft' } }
          await expectSaved(host, { provider: { p: { models, options } } }, true)
        } else {
          if (scenario === 'extra') {
            expect((card().get(extra).element as HTMLTextAreaElement).value).toBe('{bad')
          }
          if (scenario === 'rename') expect(card().get('.error').text()).not.toBe('')
          await wrapper.get('.footer-actions button').trigger('click')
          await flushPromises()
          await expandCard(host, 'p')
          expect(card().get('.model-key').text()).toBe(key)
          expect((card().get(modelDraft).element as HTMLInputElement).value).toBe('')
          expect(card().find('.model-card [role="status"]').exists()).toBe(false)
          expectNoRequest(host)
        }
      } finally {
        wrapper.unmount()
      }
    },
  )

  it('flushes each list before renaming its provider, without losing a sibling update', async () => {
    const { wrapper, saveConfigFile } = await mountConfigDialog({ provider: { p: {}, b: {} } }, 'providers')
    await wrapper.get('.expand-btn').trigger('click')
    const pending = wrapper.findAll('.string-list .add-row input')
    await pending[0]!.setValue('ENV_ONE')
    await pending[1]!.setValue('model')
    await wrapper.get('.rename-row input').setValue('q')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledExactlyOnceWith('ref.json', expect.any(String), '/work')
    const saved = JSON.parse(saveConfigFile.mock.calls[0]![1])
    expect(Object.keys(saved.provider)).toEqual(['q', 'b'])
    expect(saved.provider.q).toEqual({ env: ['ENV_ONE'], whitelist: ['model'] })
    wrapper.unmount()
  })

  it.each(['args', 'env', 'headers', 'exec', 'paste', 'mixed', 'rename', 'duplicate'])(
    'kind change keeps branch drafts #%#',
    async (field) => {
      const remote = field === 'headers' || field === 'duplicate'
      const type = remote ? 'remote' : 'local'
      const a = { type, command: ['tool', 'old'], headers: { K: 'v' } }
      const { wrapper, saveConfigFile } = await mountConfigDialog({ mcp: { a, b: { type: 'local' } } }, 'mcp')
      const [first, second] = wrapper.findAll('.card')
      for (const card of wrapper.findAll('.card')) await card.get('.expand-btn').trigger('click')
      if (field === 'env' || remote || field === 'mixed') {
        await first!.get('.kv-editor .footer button').trigger('click')
        await first!.findAll('.kv-row .secret-field input').at(-1)!.setValue('draft')
        if (field === 'duplicate') await first!.findAll('.key-input').at(-1)!.setValue('K')
      }
      if (field === 'rename') await first!.get('.rename-row input').setValue('next')
      if (field === 'exec') await first!.get('.mcp-exec-input').setValue('')
      if (field === 'args' || field === 'mixed') {
        await first!.get('.mcp-args-editor .add-row input').setValue('--arg')
        expect(first!.get('.paste-row input').attributes('disabled')).toBeDefined()
      }
      if (field === 'paste') {
        await first!.get('.paste-row input').setValue('""')
        await first!.get('.paste-row button').trigger('click')
        expect(first!.get('.mcp-exec-input').attributes('disabled')).toBeDefined()
      }
      await first!.findAll('.segmented button')[remote ? 0 : 1]!.trigger('click')
      await second!.findAll('.segmented button')[1]!.trigger('click')
      expect(first!.get('.segmented .chosen').text()).toContain(remote ? 'Remote' : 'Local')
      expect(second!.get('.segmented .chosen').text()).toContain('Remote')
      if (field === 'args' || field === 'mixed') {
        const args = first!.get('.mcp-args-editor .add-row input')
        expect((args.element as HTMLInputElement).value).toBe('--arg')
      }
      if (field === 'paste') {
        expect((first!.get('.paste-row input').element as HTMLInputElement).value).toBe('""')
        expect(first!.get('.mcp-args-editor .add-row input').attributes('disabled')).toBeDefined()
      }
      if (field === 'exec' || field === 'paste' || field === 'env' || field === 'mixed' || remote) {
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
        await flushPromises()
        expect(saveConfigFile).not.toHaveBeenCalled()
      }
      wrapper.unmount()
    },
  )

  const mcpUrl = 'input[placeholder="https://mcp.example.com/mcp"]'
  const valueInput = '.kv-row .secret-field input'
  const addPair = '.kv-editor .footer button'

  it.each(['missing', 'duplicate', 'same-tick', 'spaces'])(
    'inferred kind cannot discard headers #%#',
    async (scenario: string): Promise<void> => {
      const url = 'https://m.example.test/r'
      const duplicate = scenario === 'duplicate'
      const pinned = scenario === 'spaces'
      const a: JsonObject = { url, command: ['tool'] }
      if (duplicate) a.headers = { K: 'v' }
      const host = await mountConfigDialog({ mcp: { a } }, 'mcp', pinned ? ['mcp', 'a', 'url'] : undefined)
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const card = cardOf(host, 'a').element
        await wrapper.get(addPair).trigger('click')
        const input = wrapper.get(mcpUrl).element as HTMLInputElement
        const value = wrapper.findAll(valueInput).at(-1)!.element as HTMLInputElement
        inputEvent(value, 'draft')
        if (scenario !== 'same-tick') await nextTick()
        if (duplicate) await wrapper.findAll('.key-input').at(-1)!.setValue('K')
        inputEvent(input, pinned ? '   ' : '')
        const immediate = input.value
        await nextTick()
        const current = cardOf(host, 'a')
        const row = current.findAll(valueInput).at(-1)?.element as HTMLInputElement | undefined
        const retained = {
          immediate,
          url: current.element.querySelector<HTMLInputElement>(mcpUrl)?.value,
          identity: current.element === card && current.element.querySelector(mcpUrl) === input,
          remote: current.get('.segmented .chosen').text().includes('Remote'),
          local: current.find('.mcp-exec-input').exists(),
          row: row === value,
          value: row?.value,
          error: current.find('.kv-editor [role="alert"]').exists(),
          hint: current.find('[role="status"]').exists(),
          updates: section.emitted('update:doc')?.length ?? 0,
        }
        await shortcut()
        expect({ ...retained, saves: host.saveConfigFile.mock.calls.length }).toEqual({
          immediate: url,
          url,
          identity: true,
          remote: true,
          local: false,
          row: true,
          value: 'draft',
          error: true,
          hint: true,
          updates: 0,
          saves: 0,
        })
        await checkBlocked(host, pinned)
        await wrapper.findAll('.key-input').at(-1)!.setValue('X')
        await shortcut()
        const headers = duplicate ? { K: 'v', X: 'draft' } : { X: 'draft' }
        await expectSaved(host, { mcp: { a: { ...a, headers } } }, pinned)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['edit', 'http', 'rename'])(
    'only a branch change needs a clean card #%#',
    async (scenario: string): Promise<void> => {
      const url = 'https://m.example.test/r'
      const base = { command: ['tool'], other: {} }
      const a: JsonObject = { url, ...base }
      if (scenario === 'http') a.type = 'http'
      const host = await mountConfigDialog({ mcp: { a, b: { type: 'local' } } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        await expandCard(host, 'b')
        const section = wrapper.getComponent(McpSection)
        const card = () => cardOf(host, 'a')
        const rename = scenario === 'rename'
        if (rename) {
          await card().get('.rename-row input').setValue('b')
          await card().get('.rename-row input').trigger('blur')
          expect(card().get('.error').text()).not.toBe('')
        } else {
          await card().get(addPair).trigger('click')
          await card().get(valueInput).setValue('draft')
        }
        const next = scenario === 'edit' ? `${url}2` : ''
        await card().get(mcpUrl).setValue(next)
        expect(section.emitted('update:doc')?.length ?? 0).toBe(rename ? 0 : 1)
        expect((card().get(mcpUrl).element as HTMLInputElement).value).toBe(rename ? url : next)
        expect(card().get('.segmented .chosen').text()).toContain('Remote')
        await cardOf(host, 'b').findAll('.segmented button')[1]!.trigger('click')
        expect(cardOf(host, 'b').get('.segmented .chosen').text()).toContain('Remote')
        await checkBlocked(host)
        if (rename) {
          await card().get('.rename-row input').setValue('a')
        } else {
          expect((card().get(valueInput).element as HTMLInputElement).value).toBe('draft')
          await card().get('.key-input').setValue('X')
        }
        const expected: JsonObject = { ...base }
        if (scenario === 'http') expected.type = 'http'
        else {
          await card().get(mcpUrl).setValue('')
          expect(card().get('.segmented .chosen').text()).toContain('Local')
          expect((card().get('.mcp-exec-input').element as HTMLInputElement).value).toBe('tool')
        }
        if (!rename) expected.headers = { X: 'draft' }
        await shortcut()
        await expectSaved(host, { mcp: { a: expected, b: { type: 'remote' } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it('rechecks the args gate before accepting paste in the same tick', async () => {
    const { wrapper, saveConfigFile } = await mountConfigDialog(
      { mcp: { a: { type: 'local', command: ['tool'] } } },
      'mcp',
    )
    await wrapper.get('.card .expand-btn').trigger('click')
    const paste = wrapper.get('.paste-row input')
    const args = wrapper.get('.mcp-args-editor .add-row input')
    await Promise.all([args.setValue('--arg'), paste.setValue('other command')])
    expect((paste.element as HTMLInputElement).value).toBe('')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    expect(JSON.parse(saveConfigFile.mock.calls[0]![1]).mcp.a.command).toEqual(['tool', '--arg'])
    wrapper.unmount()
  })

  const argDraft = '.mcp-args-editor .add-row input'
  const argItem = '.mcp-args-editor .item-row input'
  const pasteInput = '.paste-row input'

  const cardDelete = '.card-head .icon-btn.danger'
  const splitButton = '.warn-banner button'
  const footerSave = '.footer-actions button:last-child'
  const promptSave = '.prompt-actions button:last-child'
  const splitBase = { mcp: { a: { command: ['tool sub', 'old'] } } }
  const splitFirst = { mcp: { a: { command: ['tool', 'sub', 'old'] } } }
  const splitFinal = { mcp: { a: { command: ['tool', 'sub', 'old', '--arg'] } } }

  async function metaShortcut(): Promise<void> {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', metaKey: true }))
    await flushPromises()
  }

  // Synthetic ordering: the immediate case dispatches Save before Vue returns D1 to the children.
  for (const timing of ['immediate', 'tick'] as const) {
    it.each(['paste', 'provider', 'split', 'commands'])(
      `distributes an emitted document before the first draft flush (${timing}) #%#`,
      async (scenario: string): Promise<void> => {
        const provider = scenario === 'provider'
        const commands = scenario === 'commands'
        const split = scenario === 'split'
        let tab: 'providers' | 'commands' | 'mcp' = 'mcp'
        let selector = removePair
        let doc: JsonObject = { mcp: { a: { command: ['tool'], env: { K: 'v' } } } }
        let first: JsonObject = { mcp: { a: { command: ['tool'] } } }
        let final: JsonObject = { mcp: { a: { command: ['new', 'command'] } } }
        if (provider) {
          tab = 'providers'
          selector = modelDelete
          doc = { provider: { p: { name: 'P', models: { m: {} } } } }
          first = { provider: { p: { name: 'P' } } }
          final = { provider: { p: { name: 'P', env: ['ENV_ONE'] } } }
        } else if (commands) {
          tab = 'commands'
          selector = cardDelete
          doc = { command: { a: { template: 'x' } } }
          first = {}
          final = { instructions: ['docs/A.md'] }
        } else if (split) {
          selector = splitButton
          doc = splitBase
          first = splitFirst
          final = splitFinal
        }
        const host = await mountConfigDialog(doc, tab)
        const { wrapper } = host
        try {
          if (!commands) await expandCard(host, provider ? 'p' : 'a')
          const sections = { providers: ProvidersSection, commands: CommandsSection, mcp: McpSection }
          const section = wrapper.getComponent(sections[tab])
          if (commands) await wrapper.get('.string-list .add-row input').setValue('docs/A.md')
          else if (provider) await wrapper.get(providerEnv).setValue('ENV_ONE')
          else if (split) await wrapper.get(argDraft).setValue('--arg')
          else await wrapper.get(pasteInput).setValue('new command')
          const list = split ? wrapper.getComponent(StringListEditor) : undefined
          const button = wrapper.get(selector).element as HTMLButtonElement
          expect(button.disabled).toBe(false)
          button.click()
          expect(section.emitted('update:doc')).toEqual([[first]])
          if (timing === 'tick') await nextTick()
          const saving = provider ? metaShortcut() : shortcut()
          const count = section.emitted('update:doc')?.length
          await saving
          expect(count).toBe(timing === 'tick' ? 2 : 1)
          expect(section.emitted('update:doc')).toEqual([[first], [final]])
          if (list) expect(list.emitted('update:modelValue')).toEqual([[['sub', 'old', '--arg']]])
          await expectSaved(host, final)
        } finally {
          wrapper.unmount()
        }
      },
    )
  }

  it.each(['delete', 'args', 'paste'])(
    'standalone edits need no distribution before the first flush #%#',
    async (scenario: string): Promise<void> => {
      const host = await mountConfigDialog(splitBase, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const command = ['tool sub']
        if (scenario === 'delete') {
          const remove = wrapper.get('.item-row .danger').element as HTMLButtonElement
          remove.click()
        } else if (scenario === 'args') {
          inputEvent(wrapper.get(argDraft).element as HTMLInputElement, '--arg')
          command.push('old', '--arg')
        } else {
          inputEvent(wrapper.get(pasteInput).element as HTMLInputElement, 'new command')
          command.splice(0, 1, 'new', 'command')
        }
        const saving = shortcut()
        const count = section.emitted('update:doc')?.length
        await saving
        expect(count).toBe(1)
        await expectSaved(host, { mcp: { a: { command } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['repeat', 'hello', 'unmount', 'readonly', 'discard', 'cancel'])(
    'first flush keeps its owner (synthetic race) #%#',
    async (scenario: string): Promise<void> => {
      const host = await mountConfigDialog(splitBase, 'mcp')
      const { wrapper, dialogs } = host
      let mounted = true
      try {
        await expandCard(host, 'a')
        await wrapper.get(argDraft).setValue('--arg')
        const cancel = scenario === 'cancel'
        if (cancel) {
          dialogs.requestClose()
          await nextTick()
        }
        const section = wrapper.getComponent(McpSection)
        const split = wrapper.get(splitButton).element as HTMLButtonElement
        const save = wrapper.get(cancel ? promptSave : footerSave).element as HTMLButtonElement
        const other = wrapper.get(cancel ? '.prompt-actions button' : '.footer-actions button')
          .element as HTMLButtonElement
        expect(save.disabled || other.disabled).toBe(false)
        split.click()
        if (cancel) save.click()
        const saving = cancel ? flushPromises() : shortcut()
        const count = section.emitted('update:doc')?.length
        if (scenario === 'repeat') {
          void metaShortcut()
          save.click()
          dialogs.requestClose()
        } else if (scenario === 'unmount') {
          wrapper.unmount()
          mounted = false
        } else if (scenario === 'hello' || scenario === 'readonly') {
          const connection = useConnectionStore()
          connection.hello = { ...connection.hello!, readonly: scenario === 'readonly' }
        } else {
          other.click()
        }
        await saving
        expect(count).toBe(1)
        if (scenario === 'repeat') {
          expect(section.emitted('update:doc')).toEqual([[splitFirst], [splitFinal]])
          expect(dialogs.current?.kind).toBe('config')
          expect(wrapper.find('.prompt-bar').exists()).toBe(false)
          await expectSaved(host, splitFinal)
          return
        }
        expect(host.saveConfigFile).not.toHaveBeenCalled()
        expect(host.previewConfigReset).not.toHaveBeenCalled()
        expect(host.selectConfigFile).not.toHaveBeenCalled()
        expect(host.getConfigFiles).toHaveBeenCalledTimes(1)
        if (scenario === 'readonly') expect(dialogs.current).toBeUndefined()
        if (!mounted || scenario === 'readonly') return
        expect(dialogs.current?.kind).toBe('config')
        expect(wrapper.find('.prompt-bar').exists()).toBe(false)
        if (scenario === 'discard') {
          await expandCard(host, 'a')
          expect(wrapper.getComponent(McpSection).props('doc')).toEqual(splitBase)
          expect((wrapper.get(argDraft).element as HTMLInputElement).value).toBe('')
        } else {
          expect(section.emitted('update:doc')).toEqual([[splitFirst]])
          expect((wrapper.get(argDraft).element as HTMLInputElement).value).toBe('--arg')
          if (cancel) {
            await shortcut()
            await expectSaved(host, splitFinal)
          }
        }
      } finally {
        if (mounted) wrapper.unmount()
      }
    },
  )

  it.each(['footer', 'json', 'section', 'continue', 'preview', 'changed-pin'])(
    'other actions flush the same distributed draft #%#',
    async (scenario: string): Promise<void> => {
      const preview = scenario === 'preview'
      let pin: string[] | undefined
      if (preview) pin = ['model']
      if (scenario === 'changed-pin') pin = ['mcp', 'a', 'command']
      const extra: JsonObject = preview ? { model: 'm' } : {}
      const host = await mountConfigDialog({ ...extra, ...splitBase }, 'mcp', pin)
      const { wrapper, dialogs, saveConfigFile, previewConfigReset } = host
      try {
        await expandCard(host, 'a')
        await wrapper.get(argDraft).setValue('--arg')
        const close = vi.spyOn(dialogs, 'close')
        if (scenario === 'continue') {
          dialogs.requestClose()
          await nextTick()
        }
        const section = wrapper.getComponent(McpSection)
        const split = wrapper.get(splitButton).element as HTMLButtonElement
        const nav = wrapper.get('.nav-item.active').element as HTMLButtonElement
        const mode = '.topbar-right [role="radio"]'
        let selector = footerSave
        if (pin) selector = '[role="listitem"] button'
        else if (scenario === 'continue') selector = promptSave
        else if (scenario === 'section') selector = '.nav-item'
        const action = scenario === 'json' ? wrapper.findAll(mode)[1]! : wrapper.get(selector)
        const button = action.element as HTMLButtonElement
        expect(button.disabled).toBe(false)
        split.click()
        const updates = section.emitted('update:doc')!
        button.click()
        const count = updates.length
        await flushPromises()
        const final = { ...extra, ...splitFinal }
        expect(count).toBe(1)
        expect(updates).toEqual([[{ ...extra, ...splitFirst }], [final]])
        if (pin) {
          if (preview) {
            const target = { kind: 'items', ids: ['pin'], draft_paths: [] }
            expect(previewConfigReset).toHaveBeenCalledExactlyOnceWith(
              'ref.json',
              'r1',
              expect.any(String),
              [],
              target,
            )
            expect(JSON.parse(previewConfigReset.mock.calls[0]![2])).toEqual(final)
          } else expectNoRequest(host)
          expect(saveConfigFile).not.toHaveBeenCalled()
          expect(wrapper.getComponent(McpSection).props('doc')).toEqual(final)
          expect(wrapper.findAll('.footer-actions button')).toHaveLength(2)
          return
        }
        if (scenario === 'continue') {
          expect(saveConfigFile).toHaveBeenCalledExactlyOnceWith('ref.json', expect.any(String), '/work')
          expect(JSON.parse(saveConfigFile.mock.calls[0]![1])).toEqual(final)
          expect(close).toHaveBeenCalledTimes(1)
          expect(saveConfigFile.mock.invocationCallOrder[0]!).toBeLessThan(close.mock.invocationCallOrder[0]!)
          expect(dialogs.current).toBeUndefined()
          return
        }
        if (scenario === 'json' || scenario === 'section') {
          expectNoRequest(host)
          if (scenario === 'json') {
            expect(wrapper.find('.json-pane').exists()).toBe(true)
            await wrapper.get(mode).trigger('click')
          } else {
            expect(wrapper.get('.nav-item.active').element).toBe(button)
            nav.click()
          }
          await flushPromises()
          expect(wrapper.getComponent(McpSection).props('doc')).toEqual(final)
          await shortcut()
        }
        await expectSaved(host, final)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['paste', 'clear', 'args-immediate', 'args-tick'])(
    'first command source wins before render #%#',
    async (scenario: string): Promise<void> => {
      const a = { type: 'local', command: ['tool', 'old'] }
      const host = await mountConfigDialog({ mcp: { a } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const list = wrapper.getComponent(StringListEditor)
        const paste = wrapper.get(pasteInput).element as HTMLInputElement
        const args = wrapper.get(argDraft).element as HTMLInputElement
        const item = wrapper.get(argItem).element as HTMLInputElement
        const argsFirst = scenario.startsWith('args-')
        const first = argsFirst ? args : paste
        const second = argsFirst ? paste : args
        inputEvent(first, argsFirst ? '--arg' : 'other command')
        expect(second.disabled).toBe(false)
        inputEvent(second, argsFirst ? 'other command' : '--arg')
        const immediate = second.value
        if (scenario !== 'args-immediate') {
          await nextTick()
          expect(wrapper.get(pasteInput).element).toBe(paste)
          expect(wrapper.get(argDraft).element).toBe(args)
          expect(wrapper.get(argItem).element).toBe(item)
          expect(second.disabled).toBe(true)
          expect(wrapper.get('.card [role="status"]').text()).not.toBe('')
        }
        const retained = { immediate, second: second.value, first: first.value, old: item.value }
        expect(list.emitted('update:modelValue')).toBeUndefined()
        expect(section.emitted('update:doc')).toBeUndefined()
        let command = argsFirst ? [...a.command, '--arg'] : ['other', 'command']
        if (scenario === 'clear') {
          await wrapper.get(pasteInput).setValue('')
          await shortcut()
          expectNoRequest(host)
          expect(wrapper.findAll(argItem)).toHaveLength(1)
          expect(wrapper.get(argDraft).element).toBe(args)
          expect(args.value).toBe('')
          await wrapper.get(argDraft).setValue('--ok')
          command = [...a.command, '--ok']
        }
        expect(retained).toEqual({
          immediate: '',
          second: '',
          first: argsFirst ? '--arg' : 'other command',
          old: 'old',
        })
        const saving = shortcut()
        const updates = section.emitted('update:doc')?.length ?? 0
        await saving
        expect(updates).toBe(1)
        await expectSaved(host, { mcp: { a: { ...a, command } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  const directEdits: [string, 'immediate' | 'tick'][] = [
    ['item', 'tick'],
    ['executable', 'tick'],
    ['blur-trim', 'tick'],
    ['remove', 'tick'],
    ['up', 'tick'],
    ['down', 'tick'],
    ['split', 'tick'],
    ['add-enter', 'tick'],
    ['item', 'immediate'],
    ['executable', 'immediate'],
  ]

  it.each(directEdits)(
    'direct command edits win until feedback #%#',
    async (scenario: string, timing: 'immediate' | 'tick'): Promise<void> => {
      let exec = 'tool'
      if (scenario === 'split') exec = 'tool sub'
      if (scenario === 'blur-trim') exec = 'tool '
      const a = { type: 'local', command: [exec, 'old', 'tail'] }
      const host = await mountConfigDialog({ mcp: { a } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const list = wrapper.getComponent(StringListEditor)
        const paste = wrapper.get(pasteInput).element as HTMLInputElement
        const executable = wrapper.get('.mcp-exec-input').element as HTMLInputElement
        const rows = wrapper.findAll('.item-row')
        let command = ['tool', 'old', 'tail']
        if (scenario === 'item') {
          command[1] = 'edit'
          inputEvent(wrapper.get(argItem).element as HTMLInputElement, 'edit')
        } else if (scenario === 'executable') {
          command[0] = 'newtool'
          inputEvent(executable, 'newtool')
        } else if (scenario === 'blur-trim') {
          executable.dispatchEvent(new Event('blur'))
        } else if (scenario === 'split') {
          command.splice(1, 0, 'sub')
          const button = wrapper.get(splitButton).element as HTMLButtonElement
          button.click()
        } else if (scenario === 'add-enter') {
          const draft = wrapper.get(argDraft)
          await draft.setValue('--arg')
          // Synthetic fallback only: the pending row has already disabled paste.
          expect(paste.disabled).toBe(true)
          command.push('--arg')
          draft.element.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }))
        } else {
          const remove = scenario === 'remove'
          const up = scenario === 'up'
          const buttons = rows[up ? 1 : 0]!.findAll('button')
          const moveIndex = up ? 0 : 1
          const button = buttons[remove ? 2 : moveIndex]!.element as HTMLButtonElement
          command = remove ? ['tool', 'tail'] : ['tool', 'tail', 'old']
          button.click()
        }
        const final = { mcp: { a: { ...a, command } } }
        expect(section.emitted('update:doc')).toEqual([[final]])
        if (scenario !== 'add-enter') expect(paste.disabled).toBe(false)
        inputEvent(paste, 'other command')
        const immediate = paste.value
        const saving = timing === 'immediate' ? shortcut() : undefined
        await nextTick()
        expect(immediate).toBe('')
        const current = wrapper.get(pasteInput).element as HTMLInputElement
        expect(current.value).toBe('')
        expect(current.disabled).toBe(false)
        expect((wrapper.get('.mcp-exec-input').element as HTMLInputElement).value).toBe(command[0])
        const args = wrapper.findAll(argItem).map((item) => (item.element as HTMLInputElement).value)
        expect(args).toEqual(command.slice(1))
        const fromList = !['executable', 'blur-trim', 'split'].includes(scenario)
        expect(list.emitted('update:modelValue')).toEqual(fromList ? [[args]] : undefined)
        await (saving ?? shortcut())
        expect(section.emitted('update:doc')).toEqual([[final]])
        await expectSaved(host, final)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['item', 'executable', 'blur', 'same'])(
    'applied paste excludes direct mutations only on an actual change #%#',
    async (scenario: string): Promise<void> => {
      const a = { command: ['tool', 'old'] }
      const host = await mountConfigDialog({ mcp: { a } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const list = wrapper.getComponent(StringListEditor)
        const paste = wrapper.get(pasteInput).element as HTMLInputElement
        const executable = wrapper.get('.mcp-exec-input').element as HTMLInputElement
        const item = wrapper.get(argItem).element as HTMLInputElement
        const same = scenario === 'same'
        inputEvent(paste, same ? 'tool old' : 'other command')
        paste.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }))
        expect(section.emitted('update:doc')).toHaveLength(1)
        if (scenario === 'item') inputEvent(item, 'late')
        else if (scenario === 'blur') executable.dispatchEvent(new Event('blur'))
        else inputEvent(executable, 'edit')
        if (scenario !== 'item') expect(executable.value).toBe(same ? 'edit' : 'other')
        expect(item.value).toBe('old')
        expect(list.emitted('update:modelValue')).toBeUndefined()
        const command = same ? ['edit', 'old'] : ['other', 'command']
        const final = { mcp: { a: { command } } }
        await nextTick()
        expect(section.emitted('update:doc')).toEqual(same ? [[{ mcp: { a } }], [final]] : [[final]])
        expect((wrapper.get(argItem).element as HTMLInputElement).value).toBe(command[1])
        await shortcut()
        await expectSaved(host, final)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['same', 'legacy', 'env', 'other', 'feedback', 'collapse', 'discard', 'rename'])(
    'command exclusion is scoped and expires #%#',
    async (scenario: string): Promise<void> => {
      const a: JsonObject = { command: ['tool', 'old'] }
      if (scenario === 'legacy') {
        a.command = 'tool'
        a.args = ['old']
      }
      if (scenario === 'env') a.env = { K: 'v' }
      const b = { command: ['next'] }
      const host = await mountConfigDialog({ mcp: { a, b } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        await expandCard(host, 'b')
        const other = scenario === 'other'
        const rename = scenario === 'rename'
        const card = cardOf(host, 'a')
        const executable = card.get('.mcp-exec-input').element as HTMLInputElement
        let paste = cardOf(host, other ? 'b' : 'a').get(pasteInput).element as HTMLInputElement
        if (scenario === 'same' || scenario === 'legacy') {
          executable.dispatchEvent(new Event('blur'))
        } else if (scenario === 'env') {
          inputEvent(card.get(valueInput).element as HTMLInputElement, 'edit')
        } else if (scenario === 'discard') {
          await card.get('.rename-row input').setValue('next')
          const discard = wrapper.get('.footer-actions button').element as HTMLButtonElement
          inputEvent(executable, 'edit')
          discard.click()
          await nextTick()
          await expandCard(host, 'a')
          paste = cardOf(host, 'a').get(pasteInput).element as HTMLInputElement
        } else if (rename) {
          await card.get('.rename-row input').setValue('c')
          const button = card.get('.rename-row button').element as HTMLButtonElement
          inputEvent(executable, 'edit')
          button.click()
          inputEvent(paste, 'stale command')
          expect(paste.value).toBe('')
          await nextTick()
          paste = cardOf(host, 'c').get(pasteInput).element as HTMLInputElement
        } else {
          inputEvent(executable, 'edit')
          if (scenario === 'feedback') await nextTick()
          if (scenario === 'collapse') {
            await expandCard(host, 'a')
            await expandCard(host, 'a')
            expect(cardOf(host, 'a').get(pasteInput).element).toBe(paste)
          }
        }
        expect(paste.disabled).toBe(false)
        inputEvent(paste, 'other command')
        expect(paste.value).toBe('other command')
        await shortcut()
        const replacement = { command: ['other', 'command'] }
        const updated = scenario === 'env' ? { ...replacement, environment: { K: 'edit' } } : replacement
        const mcp = other
          ? { a: { command: ['edit', 'old'] }, b: replacement }
          : { [rename ? 'c' : 'a']: updated, b }
        await expectSaved(host, { mcp })
      } finally {
        wrapper.unmount()
      }
    },
  )

  function pasteText(scenario: string): string {
    if (scenario === 'invalid') return '""'
    if (scenario === 'spaces') return '   '
    return 'other command'
  }

  it.each(['invalid', 'spaces', 'repeat', 'same-blur'])(
    'rejected paste leaves no validation draft or command override #%#',
    async (scenario: string): Promise<void> => {
      const host = await mountConfigDialog({ mcp: { a: { command: ['tool', 'old'] } } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const executable = wrapper.get('.mcp-exec-input').element as HTMLInputElement
        const paste = wrapper.get(pasteInput).element as HTMLInputElement
        inputEvent(executable, 'edit')
        if (scenario === 'repeat') inputEvent(executable, 'again')
        if (scenario === 'same-blur') executable.dispatchEvent(new Event('blur'))
        const raw = pasteText(scenario)
        inputEvent(paste, raw)
        expect(paste.value).toBe('')
        await nextTick()
        expect(wrapper.find('.card [role="alert"]').exists()).toBe(false)
        expect((wrapper.get(pasteInput).element as HTMLInputElement).value).toBe('')
        await shortcut()
        const command = [scenario === 'repeat' ? 'again' : 'edit', 'old']
        await expectSaved(host, { mcp: { a: { command } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['item', 'move', 'remove', 'exec-input-blur', 'split', 'invalid', 'direct', 'empty', 'spaces'])(
    'paste locks competing mutations only #%#',
    async (scenario: string): Promise<void> => {
      const exec = scenario === 'split' ? 'tool sub' : 'tool'
      const a = { type: 'local', command: [exec, 'old', 'tail'] }
      const b = { command: ['next'] }
      const host = await mountConfigDialog({ mcp: { a, b } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        await expandCard(host, 'b')
        const card = () => cardOf(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const list = wrapper.findAllComponents(StringListEditor)[0]!
        const items = () =>
          card()
            .findAll(argItem)
            .map((row) => row.element as HTMLInputElement)
        const rows = items()
        const executable = card().get('.mcp-exec-input').element as HTMLInputElement
        const paste = card().get(pasteInput).element as HTMLInputElement
        const invalid = scenario === 'invalid' || scenario === 'spaces'
        const raw = pasteText(scenario)
        if (scenario === 'empty') await card().get(argItem).setValue('')
        const before = section.emitted('update:doc')?.length ?? 0
        const changes = list.emitted('update:modelValue')?.length ?? 0
        const expected = scenario === 'empty' ? ['', 'tail'] : ['old', 'tail']
        const move = card().findAll('.item-row')[1]!.get('button').element as HTMLButtonElement
        const remove = card().get('.item-row .danger').element as HTMLButtonElement
        const split = card().element.querySelector<HTMLButtonElement>('.warn-banner button')
        inputEvent(paste, raw)
        if (scenario === 'move') move.click()
        else if (scenario === 'remove') remove.click()
        else if (scenario === 'split') split!.click()
        else if (scenario === 'direct') list.vm.$emit('update:modelValue', ['late'])
        else if (scenario === 'exec-input-blur') {
          inputEvent(executable, 'late ')
          expect(executable.value).toBe(exec)
          executable.value = 'late '
          executable.dispatchEvent(new Event('blur'))
        } else {
          inputEvent(rows[0]!, 'late')
        }
        expect(executable.value).toBe(exec)
        expect(rows.map((row) => row.value)).toEqual(expected)
        await nextTick()
        expect(section.emitted('update:doc')?.length ?? 0).toBe(before)
        expect(list.emitted('update:modelValue')?.length ?? 0).toBe(changes + Number(scenario === 'direct'))
        expect(items().map((row) => row.value)).toEqual(expected)
        items().forEach((row, i) => expect(row).toBe(rows[i]))
        expect(card().get('.mcp-exec-input').element).toBe(executable)
        expect(executable.value).toBe(exec)
        expect(card().get(pasteInput).element).toBe(paste)
        expect(paste.value).toBe(raw)
        if (invalid) {
          await checkBlocked(host)
          await card().get(pasteInput).setValue('other command')
        }
        await cardOf(host, 'b').get('.mcp-exec-input').setValue('changed')
        await card().get(addPair).trigger('click')
        await card().get('.key-input').setValue('K')
        await card().get('.paste-row button').trigger('click')
        await shortcut()
        const updated = { ...a, command: ['other', 'command'], environment: { K: '' } }
        await expectSaved(host, { mcp: { a: updated, b: { command: ['changed'] } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['provider', 'args', 'paste'])(
    'down reaches both list callers #%#',
    async (scenario: string): Promise<void> => {
      const provider = scenario === 'provider'
      const doc = provider
        ? { provider: { p: { env: ['A', 'B'] } } }
        : { mcp: { a: { command: ['tool', 'a', 'b'] } } }
      const host = await mountConfigDialog(doc, provider ? 'providers' : 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, provider ? 'p' : 'a')
        const section = provider ? wrapper.getComponent(ProvidersSection) : wrapper.getComponent(McpSection)
        const list = wrapper.findAllComponents(StringListEditor)[0]!
        const rows = () => list.findAll('.item-row input').map((item) => item.element as HTMLInputElement)
        const [first, second] = rows()
        const down = list.get('.item-row').findAll('button')[1]!.element as HTMLButtonElement
        expect(down.disabled).toBe(false)
        if (scenario === 'paste') {
          const paste = wrapper.get(pasteInput).element as HTMLInputElement
          inputEvent(paste, 'other command')
          down.click()
          await nextTick()
          expect(section.emitted('update:doc')).toBeUndefined()
          expect(list.emitted('update:modelValue')).toBeUndefined()
          expect(rows().map((item) => item.value)).toEqual(['a', 'b'])
          expect(rows()[0]).toBe(first)
          expect(rows()[1]).toBe(second)
          expect(down.disabled).toBe(true)
          await wrapper.get(pasteInput).setValue('')
          expect(list.get('.item-row').findAll('button')[1]!.element).toBe(down)
          expect(down.disabled).toBe(false)
        }
        down.click()
        await nextTick()
        const items = provider ? ['B', 'A'] : ['b', 'a']
        const final = provider
          ? { provider: { p: { env: items } } }
          : { mcp: { a: { command: ['tool', ...items] } } }
        expect(list.emitted('update:modelValue')).toEqual([[items]])
        expect(section.emitted('update:doc')).toEqual([[final]])
        expect(rows()[0]).toBe(second)
        expect(rows()[1]).toBe(first)
        await shortcut()
        await expectSaved(host, final)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it('keeps provider list entry independent of MCP command arbitration', async (): Promise<void> => {
    const host = await mountConfigDialog({ provider: { p: {} } }, 'providers')
    const { wrapper } = host
    try {
      await expandCard(host, 'p')
      await wrapper.get(providerEnv).setValue('ENV_ONE')
      await wrapper.get(providerEnv).trigger('keydown', { key: 'Enter', isComposing: true })
      expect(wrapper.find('.item-row').exists()).toBe(false)
      await wrapper.get(providerEnv).trigger('keydown.enter')
      expect((wrapper.get('.item-row input').element as HTMLInputElement).value).toBe('ENV_ONE')
      await shortcut()
      await expectSaved(host, { provider: { p: { env: ['ENV_ONE'] } } })
    } finally {
      wrapper.unmount()
    }
  })

  it('switches a repaired card both ways without rewriting other fields', async () => {
    const a = { type: 'local', command: ['tool', 'old'], env: { K: 'v' }, other: 1 }
    const { wrapper, saveConfigFile } = await mountConfigDialog({ mcp: { a } }, 'mcp')
    await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.get('.mcp-exec-input').setValue('')
    await wrapper.get('.mcp-exec-input').setValue('new')
    const buttons = wrapper.findAll('.card .segmented button')
    await buttons[1]!.trigger('click')
    expect(wrapper.find('.mcp-exec-input').exists()).toBe(false)
    await buttons[0]!.trigger('click')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    expect(JSON.parse(saveConfigFile.mock.calls[0]![1]).mcp.a).toEqual({ ...a, command: ['new', 'old'] })
    wrapper.unmount()
  })

  it('keeps a folded MCP draft invalid until the key is supplied', async () => {
    const { wrapper, saveConfigFile } = await mountConfigDialog(
      { mcp: { test: { type: 'local', command: ['tool'] } } },
      'mcp',
    )
    const toggle = wrapper.get('.card .expand-btn')
    await toggle.trigger('click')
    await wrapper.get('.kv-editor .footer button').trigger('click')
    await wrapper.get('.kv-row .secret-field input').setValue('draft')
    await wrapper.get('.mcp-args-editor .add-row input').setValue('--arg')
    const rename = wrapper.get('.rename-row input')
    await rename.setValue('renamed')
    await rename.trigger('blur')
    await rename.trigger('keydown.enter')
    expect(wrapper.get('.card-id').text()).toBe('test')
    expect(wrapper.get('.rename-row button').attributes('disabled')).toBeDefined()
    await toggle.trigger('click')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).not.toHaveBeenCalled()
    await toggle.trigger('click')
    expect((wrapper.get('.kv-row .secret-field input').element as HTMLInputElement).value).toBe('draft')
    await wrapper.get('.key-input').setValue('SYNTHETIC')
    await rename.trigger('blur')
    expect(wrapper.get('.card-id').text()).toBe('test')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    expect(JSON.parse(saveConfigFile.mock.calls[0]![1]).mcp.renamed).toEqual({
      type: 'local',
      command: ['tool', '--arg'],
      environment: { SYNTHETIC: 'draft' },
    })
    wrapper.unmount()
  })

  const cwdInput = 'input[placeholder="/path/to/dir"]'
  const remoteUrl = 'https://m.example.test/r'

  it.each(['remove', 'value', 'url', 'exec', 'blur', 'paste', 'args', 'rename', 'prune'])(
    'deleted MCP target cannot publish again #%#',
    async (scenario: string): Promise<void> => {
      const env = { K: 'v' }
      let a: JsonObject = { command: scenario === 'args' ? ['tool', 'old'] : ['tool'], env }
      if (scenario === 'prune') a = { env }
      if (scenario === 'url') a = { url: remoteUrl }
      const host = await mountConfigDialog({ mcp: { a } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const remove = wrapper.get(scenario === 'prune' ? removePair : cardDelete)
          .element as HTMLButtonElement
        const selectors: Record<string, string> = {
          value: valueInput,
          url: mcpUrl,
          exec: '.mcp-exec-input',
          blur: '.mcp-exec-input',
          paste: pasteInput,
          args: argItem,
          rename: '.rename-row input',
          prune: cwdInput,
        }
        const stale = wrapper.get(selectors[scenario] ?? removePair).element
        remove.click()
        expect(section.emitted('update:doc')).toEqual([[{}]])
        if (stale instanceof HTMLButtonElement) stale.click()
        else if (scenario === 'blur') stale.dispatchEvent(new Event('blur'))
        else inputEvent(stale as HTMLInputElement, scenario === 'url' ? `${remoteUrl}2` : 'late')
        const count = section.emitted('update:doc')?.length
        await nextTick()
        expect(count).toBe(1)
        expect(section.emitted('update:doc')).toEqual([[{}]])
        expect(wrapper.find('.card').exists()).toBe(false)
        await shortcut()
        await expectSaved(host, {})
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['renamed', 'local', 'sibling', 'recreate', 'discard', 'environment'])(
    'MCP events follow the surviving target and branch #%#',
    async (scenario: string): Promise<void> => {
      const remote = scenario === 'renamed' || scenario === 'local'
      const a: JsonObject = remote
        ? { url: remoteUrl, command: ['tool'], headers: { K: 'v' } }
        : { env: { K: 'v' } }
      const b = { command: ['next'], other: {} }
      const host = await mountConfigDialog({ mcp: { a, b } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        await expandCard(host, 'b')
        const section = wrapper.getComponent(McpSection)
        const card = cardOf(host, 'a')
        const remove = card.get(cardDelete).element as HTMLButtonElement
        let final: JsonObject = { mcp: { b } }
        if (scenario === 'renamed') {
          const url = card.get(mcpUrl).element as HTMLInputElement
          await card.get('.rename-row input').setValue('next')
          const rename = card.get('.rename-row button').element as HTMLButtonElement
          rename.click()
          inputEvent(url, `${remoteUrl}2`)
          final = { mcp: { next: a, b } }
        } else if (scenario === 'local') {
          const url = card.get(mcpUrl).element as HTMLInputElement
          const header = card.get(valueInput).element as HTMLInputElement
          inputEvent(url, '')
          inputEvent(header, 'late')
          final = { mcp: { a: { command: ['tool'], headers: a.headers }, b } }
        } else if (scenario === 'environment') {
          inputEvent(card.get(valueInput).element as HTMLInputElement, 'edit')
          final = { mcp: { a: { environment: { K: 'edit' } }, b } }
        } else if (scenario === 'sibling') {
          const cwd = cardOf(host, 'b').get(cwdInput).element as HTMLInputElement
          remove.click()
          inputEvent(cwd, '/next')
          final = { mcp: { b: { ...b, cwd: '/next' } } }
        } else if (scenario === 'recreate') {
          const paste = card.get(pasteInput).element as HTMLInputElement
          await wrapper.get('.top-actions button').trigger('click')
          await wrapper.get('.add-panel input').setValue('a')
          const name = wrapper.get('.add-panel input').element as HTMLInputElement
          remove.click()
          inputEvent(paste, 'late command')
          name.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }))
          expect(section.emitted('update:doc')).toEqual([[final]])
          await nextTick()
          expect((wrapper.get('.add-panel input').element as HTMLInputElement).value).toBe('a')
          await wrapper.get('.add-panel input').trigger('keydown.enter')
          expect((cardOf(host, 'a').get(pasteInput).element as HTMLInputElement).value).toBe('')
          final = { mcp: { b, a: { type: 'local', command: ['npx'] } } }
        } else {
          await card.get(pasteInput).setValue('new command')
          const discard = wrapper.get('.footer-actions button').element as HTMLButtonElement
          remove.click()
          discard.click()
          await nextTick()
          await expandCard(host, 'a')
          expect((cardOf(host, 'a').get(pasteInput).element as HTMLInputElement).value).toBe('')
          expect(wrapper.getComponent(McpSection).props('doc')).toEqual({ mcp: { a, b } })
          await shortcut()
          expectNoRequest(host)
          return
        }
        const two = scenario === 'sibling' || scenario === 'recreate'
        const expected = two ? [[{ mcp: { b } }], [final]] : [[final]]
        expect(section.emitted('update:doc')).toEqual(expected)
        await nextTick()
        expect(section.props('doc')).toEqual(final)
        await shortcut()
        await expectSaved(host, final)
      } finally {
        wrapper.unmount()
      }
    },
  )

  function expectOrderedDoc(actual: JsonObject, expected: JsonObject): void {
    expect(Object.keys(actual)).toEqual(Object.keys(expected))
    if (Object.hasOwn(expected, 'mcp')) {
      const servers = actual.mcp as Record<string, JsonObject>
      const wanted = expected.mcp as Record<string, JsonObject>
      expect(Object.keys(servers)).toEqual(Object.keys(wanted))
      for (const [id, fields] of Object.entries(wanted)) {
        expect(Object.keys(servers[id]!)).toEqual(Object.keys(fields))
        for (const alias of ['env', 'args']) {
          if (!Object.hasOwn(fields, alias)) expect(Object.hasOwn(servers[id]!, alias)).toBe(false)
        }
      }
    } else expect(Object.hasOwn(actual, 'mcp')).toBe(false)
    expect(actual).toEqual(expected)
    expect(JSON.stringify(actual)).toBe(JSON.stringify(expected))
  }

  async function expectOrderedRoundTrip(host: DraftDialog, expected: JsonObject): Promise<void> {
    const { wrapper, getConfigFiles, saveConfigFile } = host
    await expectSaved(host, expected)
    const content = saveConfigFile.mock.calls[0]![1]
    expectOrderedDoc(JSON.parse(content), expected)
    expect(getConfigFiles.mock.calls).toEqual([[undefined, '/work']])

    async function checkEditor(doc: JsonObject): Promise<void> {
      const section = wrapper.getComponent(McpSection)
      expectOrderedDoc(section.props('doc'), doc)
      const servers = (doc.mcp ?? {}) as Record<string, JsonObject>
      expect(section.findAll('.card-id').map((id) => id.text())).toEqual(Object.keys(servers))
      for (const [id, fields] of Object.entries(servers)) {
        await expandCard(host, id)
        const card = cardOf(host, id)
        const command = (fields.command ?? []) as string[]
        const values = (selector: string) =>
          card.findAll(selector).map((row) => (row.element as HTMLInputElement).value)
        expect(values('.mcp-exec-input')).toEqual([command[0] ?? ''])
        expect(values(argItem)).toEqual(command.slice(1))
        expect(values(cwdInput)).toEqual([fields.cwd ?? ''])
        const env = (fields.environment ?? {}) as JsonObject
        expect(values('.kv-row .key-input')).toEqual(Object.keys(env))
        expect(values(valueInput)).toEqual(Object.values(env))
      }
      expect(wrapper.find('.banner.error').exists()).toBe(false)
      expect(wrapper.findAll('.footer-actions button')).toHaveLength(1)
      expect(wrapper.get(footerSave).attributes('disabled')).toBeDefined()
    }

    await checkEditor(expected)
    // Save echoes the request; the default Get would still return the original fixture.
    const other = 'ref.json.1.bak'
    getConfigFiles.mockResolvedValueOnce({ ...makeConfigInfo({}), selected_file: other })
    getConfigFiles.mockResolvedValueOnce({ ...makeConfigInfo(JSON.parse(content)), raw_text: content })
    await wrapper.get('select.profile-select').setValue(other)
    await flushPromises()
    await checkEditor({})
    await wrapper.get('select.profile-select').setValue('ref.json')
    await flushPromises()
    await checkEditor(expected)
    await shortcut()
    expect(getConfigFiles.mock.calls).toEqual([
      [undefined, '/work'],
      [other, '/work'],
      ['ref.json', '/work'],
    ])
    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    expect(host.selectConfigFile).not.toHaveBeenCalled()
    expect(host.previewConfigReset).not.toHaveBeenCalled()
  }

  it.each(['R1', 'R2', 'R3', 'R4', 'R5', 'R6', 'R7', 'C1', 'C2', 'C3', 'C4', 'C5', 'C6', 'C7'])(
    'MCP alias edits preserve document and card order: %s',
    async (scenario: string): Promise<void> => {
      const env = { K: 'v' }
      const legacyEnv = { env }
      const legacyArgs = { args: ['tool', 'old', 'tail'] }
      const b = { command: ['next'], other: {} }
      const movedCwd = { ...b, cwd: '/next' }
      const editedEnv = { environment: { K: 'edit' } }
      const editedArgs = { command: ['tool', 'edit', 'tail'] }
      const root = (mcp: JsonObject) => ({ before: {}, mcp, after: [] })
      const cards = (a: JsonObject) => root({ z: {}, a, b })
      const removed = root({ z: {}, b })
      const cases: Record<string, [JsonObject, JsonObject]> = {
        R1: [cards(legacyEnv), cards(editedEnv)],
        R2: [cards(legacyArgs), cards(editedArgs)],
        R3: [cards(legacyArgs), cards({ command: ['other', 'sub'] })],
        R4: [root({ a: legacyArgs }), root({ a: { command: ['newtool', 'old', 'tail'] } })],
        R5: [cards({ args: ['tool'] }), cards({ command: [] })],
        R6: [cards(legacyEnv), root({ z: {}, a: editedEnv, b: movedCwd })],
        R7: [cards(legacyArgs), root({ z: {}, a: editedArgs, b: movedCwd })],
        C1: [root({ b, a: legacyEnv }), root({ b, a: { environment: { K: '' } } })],
        C2: [
          cards({ env: { X: 'old' }, future: {}, environment: env, tail: [] }),
          cards({ future: {}, ...editedEnv, tail: [] }),
        ],
        C3: [
          cards({ args: ['old'], future: {}, command: 'tool', tail: [] }),
          cards({ future: {}, command: ['tool', 'edit'], tail: [] }),
        ],
        C4: [cards({ env: { X: 'old' }, environment: env }), removed],
        C5: [cards(legacyEnv), removed],
        C6: [cards(legacyArgs), removed],
        C7: [cards({ args: ['tool', 'old'], future: {} }), cards({ future: {}, command: ['ok', 'old'] })],
      }
      const [parsed, expected] = cases[scenario]!
      const host = await mountConfigDialog(parsed, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        if (scenario === 'R6' || scenario === 'R7') await expandCard(host, 'b')
        const section = wrapper.getComponent(McpSection)
        const ids = () => section.findAll('.card-id').map((id) => id.text())
        const card = () => cardOf(host, 'a')
        const field = (selector: string) => card().get(selector).element as HTMLInputElement
        const args = () =>
          card()
            .findAll(argItem)
            .map((row) => (row.element as HTMLInputElement).value)
        const exec = '.mcp-exec-input'
        expectOrderedDoc(section.props('doc'), parsed)
        expect(ids()).toEqual(Object.keys(parsed.mcp as JsonObject))
        const events: JsonObject[] = []
        if (scenario === 'R6' || scenario === 'R7') {
          const cwd = cardOf(host, 'b').get(cwdInput).element as HTMLInputElement
          const edit = field(scenario === 'R6' ? valueInput : argItem)
          if (scenario === 'R6') {
            inputEvent(cwd, '/next')
            inputEvent(edit, 'edit')
            events.push(root({ z: {}, a: legacyEnv, b: movedCwd }))
          } else {
            inputEvent(edit, 'edit')
            inputEvent(cwd, '/next')
            events.push(cards(editedArgs))
          }
        } else if (['C4', 'C5', 'C6'].includes(scenario)) {
          const fields: Record<string, string> = { C4: cwdInput, C5: valueInput, C6: argItem }
          const stale = field(fields[scenario]!)
          const remove = card().get(scenario === 'C4' ? removePair : cardDelete).element as HTMLButtonElement
          const list = wrapper.getComponent(StringListEditor)
          const kv = wrapper.getComponent(KeyValueEditor)
          remove.click()
          inputEvent(stale, 'late')
          if (scenario === 'C5') expect(kv.emitted('update:modelValue')).toEqual([[{ K: 'late' }]])
          if (scenario === 'C6') expect(list.emitted('update:modelValue')).toBeUndefined()
        } else if (scenario === 'C7') {
          await card().get(exec).setValue('')
          await shortcut()
          expect(card().get('.error').text()).toContain('Command is required')
          expect(args()).toEqual(['old'])
          expect(section.emitted('update:doc')).toBeUndefined()
          expectOrderedDoc(section.props('doc'), parsed)
          expectNoRequest(host)
          await card().get(exec).setValue('ok')
        } else if (scenario === 'R3') {
          await card().get(pasteInput).setValue('other sub')
          expect(section.emitted('update:doc')).toBeUndefined()
          expectOrderedDoc(section.props('doc'), parsed)
        } else if (scenario === 'R4' || scenario === 'R5') {
          await card()
            .get(exec)
            .setValue(scenario === 'R4' ? 'newtool' : '')
        } else if (scenario === 'R2' || scenario === 'C3') {
          const tail = scenario === 'R2' ? ['tail'] : []
          expect(field(exec).value).toBe('tool')
          expect(args()).toEqual(['old', ...tail])
          await card().get(argItem).setValue('edit')
          expect(wrapper.getComponent(StringListEditor).emitted('update:modelValue')).toEqual([
            [['edit', ...tail]],
          ])
        } else {
          expect(field('.kv-row .key-input').value).toBe('K')
          await card()
            .get(valueInput)
            .setValue(scenario === 'C1' ? '' : 'edit')
        }
        events.push(expected)
        await nextTick()
        expectNoRequest(host)
        expect(host.getConfigFiles.mock.calls).toEqual([[undefined, '/work']])
        const save = wrapper.get(footerSave).element as HTMLButtonElement
        const original = section.element
        const enabled = !save.disabled
        // Paste only publishes during Save. Sample its echo before the receipt remounts the editor.
        const flushing = scenario === 'R3' ? metaShortcut() : undefined
        if (flushing) await nextTick()
        const published = section.emitted<[JsonObject]>('update:doc') ?? []
        const echoed = section.props('doc')
        const order = ids()
        const error = wrapper.find('.banner.error').exists()
        if (flushing) await flushing
        else if (scenario === 'R1') {
          save.click()
          await flushPromises()
        } else await shortcut()

        const writes = host.saveConfigFile.mock.calls.length
        expect.soft({ enabled, error, writes }).toEqual({ enabled: true, error: false, writes: 1 })
        expect(published).toHaveLength(events.length)
        for (const [i, [doc]] of published.entries()) expectOrderedDoc(doc, events[i]!)
        expectOrderedDoc(echoed, expected)
        expect(order).toEqual(Object.keys(expected.mcp as JsonObject))
        expect(wrapper.getComponent(McpSection).element).not.toBe(original)
        await expectOrderedRoundTrip(host, expected)
      } finally {
        wrapper.unmount()
      }
    },
  )

  it('C8: visual projection permits a pure move or an in-place alias edit but not both', (): void => {
    const a = { env: { K: 'v' } }
    const b = { command: ['next'], other: {} }
    const edited = { environment: { K: 'edit' } }
    const doc = readConfig(JSON.stringify({ mcp: { a, b } }))!
    expect(updateVisual(doc, { mcp: { b, a: edited } })).toBeUndefined()
    for (const next of [{ mcp: { b, a } }, { mcp: { a: edited, b } }]) {
      const raw = updateVisual(doc, next)
      expect(raw).toBeDefined()
      expectOrderedDoc(readConfig(raw!)!.value, next)
    }
  })

  it('accumulates a rename and two collapsed MCP pastes in one flush', async (): Promise<void> => {
    const a = { command: ['tool'] }
    const b = { command: ['next'] }
    const host = await mountConfigDialog({ mcp: { a, b } }, 'mcp')
    const { wrapper } = host
    try {
      const section = wrapper.getComponent(McpSection)
      for (const id of ['a', 'b']) {
        await expandCard(host, id)
        await cardOf(host, id).get(pasteInput).setValue(`new ${id}`)
        if (id === 'a') await cardOf(host, id).get('.rename-row input').setValue('c')
        await expandCard(host, id)
      }
      const c = { command: ['new', 'a'] }
      const final = { mcp: { c, b: { command: ['new', 'b'] } } }
      const saving = shortcut()
      const count = section.emitted('update:doc')?.length
      await saving
      expect(count).toBe(3)
      expect(section.emitted('update:doc')).toEqual([[{ mcp: { c: a, b } }], [{ mcp: { c, b } }], [final]])
      await expectSaved(host, final)
    } finally {
      wrapper.unmount()
    }
  })

  it('unhosted MCP events require prop feedback for a new base', async (): Promise<void> => {
    const a = { command: ['tool'] }
    const wrapper = mount(McpSection, { props: { doc: { mcp: { a } } }, global: i18nGlobal() })
    try {
      await wrapper.get('.expand-btn').trigger('click')
      await wrapper.get(cardDelete).trigger('click')
      expect(wrapper.get('.card-id').text()).toBe('a')
      const external = { command: ['other'] }
      await wrapper.setProps({ doc: { mcp: { a: external } } })
      await wrapper.get('.expand-btn').trigger('click')
      await wrapper.get(cwdInput).setValue('/next')
      expect(wrapper.emitted('update:doc')).toEqual([[{}], [{ mcp: { a: { ...external, cwd: '/next' } } }]])
    } finally {
      wrapper.unmount()
    }
  })

  it('uses a hosted external replacement instead of the pending MCP echo', async (): Promise<void> => {
    const doc = shallowRef<JsonObject>(splitBase)
    const wrapper = mount(
      defineComponent({
        setup() {
          provideConfigSubEditorHost()
          function accept(next: JsonObject): void {
            doc.value = next
          }
          return () => h(McpSection, { doc: doc.value, 'onUpdate:doc': accept })
        },
      }),
      { global: i18nGlobal() },
    )
    try {
      await wrapper.get('.expand-btn').trigger('click')
      inputEvent(wrapper.get(cwdInput).element as HTMLInputElement, '/first')
      doc.value = { mcp: { a: { command: ['external'] } } }
      await nextTick()
      await wrapper.get(cwdInput).setValue('/next')
      expect(doc.value).toEqual({ mcp: { a: { command: ['external'], cwd: '/next' } } })
    } finally {
      wrapper.unmount()
    }
  })

  const removePair = '.kv-row .remove-btn'
  const blockedPair = '.kv-editor [role="status"]'

  it.each(['env+args', 'environment+paste', 'aliases+rename', 'same-tick', 'pinned'])(
    'last environment removal keeps an incomplete local card #%#',
    async (scenario: string): Promise<void> => {
      const rename = scenario === 'aliases+rename'
      const paste = scenario === 'environment+paste'
      const pinned = scenario === 'pinned'
      const map = { K: 'v' }
      const a: JsonObject = paste || rename ? { environment: map } : { env: map }
      if (rename) a.env = { other: 'old' }
      const mcp = rename ? { a, b: {} } : { a }
      const host = await mountConfigDialog({ mcp }, 'mcp', pinned ? ['mcp', 'a', 'env'] : undefined)
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const card = () => cardOf(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const editor = wrapper.getComponent(KeyValueEditor)
        const button = card().get(removePair).element as HTMLButtonElement
        const key = card().get('.key-input').element as HTMLInputElement
        const value = card().get(valueInput).element as HTMLInputElement
        const commandDraft = paste ? ([pasteInput, 'other command'] as const) : ([argDraft, '--arg'] as const)
        const [source, text] = rename ? (['.rename-row input', 'b'] as const) : commandDraft
        const input = card().get(source).element as HTMLInputElement
        inputEvent(input, text)
        if (scenario !== 'same-tick') await nextTick()
        if (rename) {
          await card().get(source).trigger('blur')
          expect(card().get('.error').text()).not.toBe('')
        }
        button.click()
        await nextTick()
        const retained = {
          updates: section.emitted('update:doc')?.length ?? 0,
          edits: editor.emitted('update:modelValue')?.length ?? 0,
          key: wrapper.element.querySelector('.key-input') === key && key.value === 'K',
          value: wrapper.element.querySelector(valueInput) === value && value.value === 'v',
          draft: wrapper.element.querySelector(source) === input && input.value === text,
          hint: wrapper.find(blockedPair).exists(),
        }
        if (scenario === 'env+args' || pinned || paste) await shortcut()
        expect({ ...retained, saves: host.saveConfigFile.mock.calls.length }).toEqual({
          updates: 0,
          edits: 0,
          key: true,
          value: true,
          draft: true,
          hint: true,
          saves: paste ? 1 : 0,
        })
        if (paste) {
          await expectSaved(host, { mcp: { a: { ...a, command: ['other', 'command'] } } })
          return
        }
        await expandCard(host, 'a')
        await expandCard(host, 'a')
        expect(card().get(valueInput).element).toBe(value)
        expect(card().get('.segmented .chosen').text()).toContain('Local')
        if (scenario === 'same-tick') {
          await wrapper.get('.footer-actions button').trigger('click')
          await flushPromises()
          await expandCard(host, 'a')
          expect((card().get(argDraft).element as HTMLInputElement).value).toBe('')
          expect((card().get('.key-input').element as HTMLInputElement).value).toBe('K')
          expect(card().find(blockedPair).exists()).toBe(false)
          expectNoRequest(host)
          return
        }
        await checkBlocked(host, pinned)
        if (rename) {
          expect((card().get(source).element as HTMLInputElement).value).toBe('b')
          await card().get(source).setValue('a')
          await card().get('input[placeholder="/path/to/dir"]').setValue('/dir')
          await shortcut()
          await expectSaved(host, { mcp: { a: { ...a, cwd: '/dir' }, b: {} } })
        } else {
          expect(card().get('.error').text()).toContain('Command is required')
          expect((card().get(argItem).element as HTMLInputElement).value).toBe('--arg')
          await card().get('.mcp-exec-input').setValue('tool')
          await shortcut()
          await expectSaved(host, { mcp: { a: { ...a, command: ['tool', '--arg'] } } }, pinned)
        }
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['value', 'remove', 'key', 'repaired'])(
    'repair to an empty map uses candidate validity #%#',
    async (scenario: string): Promise<void> => {
      const host = await mountConfigDialog({ mcp: { a: { env: { K: 'v' } } } }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const editor = wrapper.getComponent(KeyValueEditor)
        const key = scenario === 'key'
        const field = key ? '.key-input' : valueInput
        const draft = key ? ' ' : 'draft'
        await wrapper.get(argDraft).setValue('--arg')
        await wrapper.get(addPair).trigger('click')
        const input = wrapper.findAll(field)[1]!.element as HTMLInputElement
        inputEvent(input, draft)
        await nextTick()
        await wrapper.get(removePair).trigger('click')
        expect(wrapper.findAll('.kv-row')).toHaveLength(1)
        expect(wrapper.get(field).element).toBe(input)
        expect(wrapper.get('.kv-editor [role="alert"]').text()).not.toBe('')
        expect(section.emitted('update:doc')).toBeUndefined()
        if (scenario === 'repaired') await wrapper.get(argDraft).setValue('')
        input.focus()
        if (scenario === 'remove') (wrapper.get(removePair).element as HTMLButtonElement).click()
        else inputEvent(input, '')
        const immediate = input.value
        await nextTick()
        if (scenario === 'repaired') {
          expect(section.emitted('update:doc')).toEqual([[{}]])
          expect(wrapper.find('.card').exists()).toBe(false)
          await shortcut()
          await expectSaved(host, {})
          return
        }
        expect(immediate).toBe(draft)
        expect(editor.emitted('update:modelValue')).toBeUndefined()
        expect(section.emitted('update:doc')).toBeUndefined()
        expect(cardOf(host, 'a').get(field).element).toBe(input)
        expect(input.value).toBe(draft)
        expect(document.activeElement).toBe(input)
        if (!key) expect(input.type).toBe('password')
        expect(wrapper.get('.kv-editor [role="alert"]').text()).not.toBe('')
        expect(wrapper.get(blockedPair).text()).not.toBe('')
        await checkBlocked(host)
        expect((wrapper.get(argDraft).element as HTMLInputElement).value).toBe('--arg')
        await wrapper.get('.key-input').setValue('X')
        expect(wrapper.find(blockedPair).exists()).toBe(false)
        expect(wrapper.find('.kv-editor [role="alert"]').exists()).toBe(false)
        await wrapper.get('.mcp-exec-input').setValue('tool')
        await shortcut()
        const a = { environment: { X: key ? '' : draft }, command: ['tool', '--arg'] }
        await expectSaved(host, { mcp: { a } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['clean', 'blank', 'command', 'array', 'type', 'unknown', 'multi', 'duplicate', 'literal', 'b'])(
    'environment clear only guards disappearance #%#',
    async (scenario: string): Promise<void> => {
      const env: Record<string, string> = scenario === 'literal' ? { '': 'v' } : { K: 'v' }
      if (scenario === 'multi') env.L = 'second'
      const other: JsonObject = {}
      if (scenario === 'command') other.command = ['tool']
      if (scenario === 'array') other.command = []
      if (scenario === 'type') other.type = 'local'
      if (scenario === 'unknown') other.future = {}
      const a = { env, ...other }
      const mcp: JsonObject = { a }
      if (scenario === 'b') mcp.b = { command: ['next'] }
      const host = await mountConfigDialog({ mcp }, 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const section = wrapper.getComponent(McpSection)
        const disappears = ['clean', 'blank', 'b'].includes(scenario)
        if (scenario === 'b') {
          await expandCard(host, 'b')
          await cardOf(host, 'b').get(argDraft).setValue('--arg')
        } else if (!disappears) {
          await cardOf(host, 'a').get(pasteInput).setValue('new command')
        }
        if (scenario === 'blank' || scenario === 'duplicate') await wrapper.get(addPair).trigger('click')
        if (scenario === 'duplicate') {
          await wrapper.findAll('.key-input')[1]!.setValue('K')
          await wrapper.findAll(valueInput)[1]!.setValue('second')
          expect(wrapper.find('.kv-editor [role="alert"]').exists()).toBe(true)
        }
        if (scenario === 'literal') await wrapper.get(valueInput).setValue('')
        else await wrapper.get(removePair).trigger('click')
        expect(section.emitted('update:doc')).toHaveLength(1)
        expect(wrapper.find(blockedPair).exists()).toBe(false)
        if (disappears) {
          const ids = wrapper.findAll('.card-id').map((node) => node.text())
          expect(ids).toEqual(scenario === 'b' ? ['b'] : [])
          await shortcut()
          const expected = scenario === 'b' ? { mcp: { b: { command: ['next', '--arg'] } } } : {}
          await expectSaved(host, expected)
          return
        }
        expect((cardOf(host, 'a').get(pasteInput).element as HTMLInputElement).value).toBe('new command')
        expect(wrapper.find('.kv-editor [role="alert"]').exists()).toBe(false)
        if (scenario === 'multi') other.environment = { L: 'second' }
        if (scenario === 'duplicate') other.environment = { K: 'second' }
        if (scenario === 'literal') other.environment = { '': '' }
        await shortcut()
        await expectSaved(host, { mcp: { a: { ...other, command: ['new', 'command'] } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it.each(['remote', 'provider'])(
    'header removal and repair stay independent of local environment guards #%#',
    async (scenario: string): Promise<void> => {
      const headers = { K: 'v' }
      const provider = scenario === 'provider'
      const url = 'https://m.example.test/r'
      const doc = provider
        ? { provider: { a: { name: 'A', options: { headers } } } }
        : { mcp: { a: { url, headers } } }
      const host = await mountConfigDialog(doc, provider ? 'providers' : 'mcp')
      const { wrapper } = host
      try {
        await expandCard(host, 'a')
        const editor = wrapper.getComponent(KeyValueEditor)
        await wrapper.get(removePair).trigger('click')
        expect(editor.emitted('update:modelValue')).toEqual([[{}]])
        await wrapper.get(addPair).trigger('click')
        await wrapper.get(valueInput).setValue('pending')
        expect(wrapper.find('.kv-editor [role="alert"]').exists()).toBe(true)
        await wrapper.get('.key-input').setValue('X')
        expect(wrapper.find('.kv-editor [role="alert"]').exists()).toBe(false)
        await wrapper.get(removePair).trigger('click')
        expect(wrapper.find('.kv-row').exists()).toBe(false)
        await shortcut()
        await expectSaved(host, provider ? { provider: { a: { name: 'A' } } } : { mcp: { a: { url } } })
      } finally {
        wrapper.unmount()
      }
    },
  )

  it('does not unmount an invalid permission row on a custom agent rename', async () => {
    const permission = { bash: { foo: 'deny', bar: 'ask' }, '*': 'allow' }
    const { wrapper, saveConfigFile } = await mountConfigDialog({ agent: { a: { permission } } }, 'agents')
    const agent = wrapper.findAll('.card').at(-1)!
    await agent.get('.expand-btn').trigger('click')
    const rows = () => agent.findAll('.rule-row')
    await rows()[1]!.findAll('button.icon-btn')[1]!.trigger('click')
    const rename = agent.get('.rename-row input')
    await rename.setValue('b')
    await rename.trigger('keydown.enter')
    await rename.trigger('blur')
    expect(agent.get('.rename-row button').attributes('disabled')).toBeDefined()
    expect((rows()[2]!.get('.pattern-input').element as HTMLInputElement).value).toBe('bar')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).not.toHaveBeenCalled()
    await rows()[2]!.findAll('button.icon-btn')[0]!.trigger('click')
    await agent.get('.rename-row button').trigger('click')
    expect(wrapper.findAll('.card-id').at(-1)!.text()).toBe('b')
    wrapper.unmount()
  })

  it.each(['permissions', 'agents'] as const)('does not regroup interleaved %s rules', async (section) => {
    const permission = { bash: { foo: 'deny', bar: 'ask' }, '*': 'allow' }
    const agent = section === 'agents'
    const { wrapper, saveConfigFile, previewConfigReset } = await mountConfigDialog(
      agent ? { agent: { build: { permission } } } : { permission },
      section,
      agent ? ['agent', 'build', 'permission'] : ['permission'],
    )
    if (agent) await wrapper.get('.card .expand-btn').trigger('click')
    const rows = () => wrapper.findAll('.rule-row')
    await rows()[1]!.findAll('button.icon-btn')[1]!.trigger('click')
    await rows()[2]!.get('select').setValue('deny')
    if (agent) await wrapper.get('.card .expand-btn').trigger('click')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(saveConfigFile).not.toHaveBeenCalled()
    expect(previewConfigReset).not.toHaveBeenCalled()
    if (agent) await wrapper.get('.card .expand-btn').trigger('click')
    expect((rows()[2]!.get('.pattern-input').element as HTMLInputElement).value).toBe('bar')
    expect((rows()[2]!.get('select').element as HTMLSelectElement).value).toBe('deny')
    await rows()[2]!.findAll('button.icon-btn')[0]!.trigger('click')
    await wrapper.get('[role="listitem"] button').trigger('click')
    await flushPromises()
    expect(previewConfigReset).toHaveBeenCalledExactlyOnceWith('ref.json', 'r1', expect.any(String), [], {
      kind: 'items',
      ids: ['pin'],
      draft_paths: [],
    })
    const sent = JSON.parse(previewConfigReset.mock.calls[0]![2])
    expect(JSON.stringify(agent ? sent.agent.build.permission : sent.permission)).toBe(
      '{"bash":{"foo":"deny","bar":"deny"},"*":"allow"}',
    )
    wrapper.unmount()
  })

  it('edits provider, model, and agent options JSON losslessly while preserving apiKey/baseURL/headers, blocks Save on invalid JSON, and resets on Discard', async () => {
    const { wrapper, dialogs, saveConfigFile } = await mountConfigDialog(
      {
        $name: 'Work',
        provider: {
          anthropic: {
            options: {
              apiKey: '{env:ANTHROPIC_API_KEY}',
              baseURL: 'https://api.anthropic.com/v1',
              setCacheKey: true,
              chunkTimeout: 120000,
              headers: { 'X-Org': 'acme' },
              timeout: 30000,
            },
            models: {
              'claude-sonnet-4-5': {},
            },
          },
        },
        agent: {
          reviewer: { description: 'Reviewer' },
        },
      },
      'providers',
    )

    // Expand anthropic provider and claude-sonnet-4-5 model.
    await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.get('.model-card .expand-btn').trigger('click')

    const providerOptionsArea = wrapper.get('textarea[aria-label="Extra SDK options (JSON object)"]')
    expect((providerOptionsArea.element as HTMLTextAreaElement).value).toBe('{\n  "timeout": 30000\n}')

    // Invalid JSON in provider extra options marks ConfigDialog dirty, blocks Esc, and disables Save even with other valid edits!
    await providerOptionsArea.setValue('{ invalid')
    expect(wrapper.text()).toContain('Must be a valid JSON object')

    dialogs.requestClose('escape')
    await flushPromises()
    expect(dialogs.current?.kind).toBe('config')
    expect(wrapper.text()).toContain('Unsaved changes')
    await wrapper
      .findAll('.prompt-bar button')
      .find((btn) => btn.text() === 'Cancel')!
      .trigger('click')

    // Edit model options validly while provider extra options is still invalid -> Save must stay blocked!
    const modelOptionsArea = wrapper.get('textarea[aria-label="Model options (JSON object)"]')
    await modelOptionsArea.setValue('{ "reasoningEffort": "high" }')

    const saveBtn = wrapper.findAll('.footer-actions button').find((btn) => btn.text() === 'Save')!
    expect(saveBtn.attributes('disabled')).toBeDefined()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }))
    await flushPromises()
    expect(saveConfigFile).not.toHaveBeenCalled()

    // Discard resets both doc and invalid sub-editor drafts/errors back to saved state!
    const discardBtn = wrapper.findAll('.footer-actions button').find((btn) => btn.text() === 'Discard')!
    await discardBtn.trigger('click')
    await flushPromises()
    await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.get('.model-card .expand-btn').trigger('click')
    expect(wrapper.text()).not.toContain('Must be a valid JSON object')
    expect(
      (wrapper.get('textarea[aria-label="Extra SDK options (JSON object)"]').element as HTMLTextAreaElement)
        .value,
    ).toBe('{\n  "timeout": 30000\n}')
    expect(
      (wrapper.get('textarea[aria-label="Model options (JSON object)"]').element as HTMLTextAreaElement)
        .value,
    ).toBe('')

    // Now write valid JSON to provider extra options, model options, and agent options and Save!
    await wrapper
      .get('textarea[aria-label="Extra SDK options (JSON object)"]')
      .setValue('{ "timeout": 60000, "extraBody": { "topK": 32 } }')
    await wrapper
      .get('textarea[aria-label="Model options (JSON object)"]')
      .setValue('{ "reasoningEffort": "high" }')

    // Switch to Agents section and edit both built-in `build` and custom `reviewer` options.
    await wrapper.findAll('.nav-item')[2]!.trigger('click')
    await flushPromises()
    const agentCards = wrapper.findAll('.card')
    await agentCards[0]!.get('.expand-btn').trigger('click') // build
    await agentCards[agentCards.length - 1]!.get('.expand-btn').trigger('click') // reviewer

    const agentOptionAreas = wrapper.findAll('textarea[aria-label="Model options (JSON object)"]')
    expect(agentOptionAreas).toHaveLength(2)
    await agentOptionAreas[0]!.setValue('{ "maxTokens": 8192 }')
    await agentOptionAreas[1]!.setValue('{ "maxTokens": 4096 }')

    await wrapper
      .findAll('.footer-actions button')
      .find((btn) => btn.text() === 'Save')!
      .trigger('click')
    await flushPromises()

    expect(saveConfigFile).toHaveBeenCalledTimes(1)
    const saved = JSON.parse(saveConfigFile.mock.calls[0]![1])
    expect(saved.provider.anthropic.options).toEqual({
      apiKey: '{env:ANTHROPIC_API_KEY}',
      baseURL: 'https://api.anthropic.com/v1',
      setCacheKey: true,
      chunkTimeout: 120000,
      headers: { 'X-Org': 'acme' },
      timeout: 60000,
      extraBody: { topK: 32 },
    })
    expect(saved.provider.anthropic.models['claude-sonnet-4-5'].options).toEqual({
      reasoningEffort: 'high',
    })
    expect(saved.agent.build.options).toEqual({ maxTokens: 8192 })
    expect(saved.agent.reviewer.options).toEqual({ maxTokens: 4096 })
    wrapper.unmount()
  })

  it('commits inline renames on blur, blocks and warns on collisions, and resets renameDrafts on Discard', async () => {
    const { wrapper } = await mountConfigDialog(
      {
        agent: {
          alpha: { description: 'Alpha agent' },
          beta: { description: 'Beta agent' },
        },
        mcp: {
          first: { type: 'local', command: ['npx'] },
          second: { type: 'remote', url: 'https://example.com/mcp' },
        },
      },
      'agents',
    )

    // Expand custom agent `alpha`.
    const customCards = wrapper.findAll('.card').slice(BUILTIN_AGENTS.length)
    expect(customCards).toHaveLength(2)
    await customCards[0]!.get('.expand-btn').trigger('click')

    const renameRow = customCards[0]!.get('.rename-row')
    const renameInput = renameRow.get('input')
    const renameBtn = renameRow.get('button')

    // Disabled when unchanged.
    expect(renameBtn.attributes('disabled')).toBeDefined()

    // Colliding with existing custom agent `beta` OR built-in `build` disables Rename and shows error alert.
    await renameInput.setValue('beta')
    expect(renameBtn.attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('An entry with this name already exists')

    await renameInput.setValue('build')
    expect(renameBtn.attributes('disabled')).toBeDefined()
    expect(wrapper.text()).toContain('An entry with this name already exists')

    // Discard resets colliding renameDraft back to `alpha`!
    const discardBtn = wrapper.findAll('.footer-actions button').find((btn) => btn.text() === 'Discard')!
    await discardBtn.trigger('click')
    await flushPromises()
    const restored = wrapper.findAll('.card')[BUILTIN_AGENTS.length]!
    await restored.get('.expand-btn').trigger('click')
    expect((restored.get('.rename-row input').element as HTMLInputElement).value).toBe('alpha')
    expect(wrapper.text()).not.toContain('An entry with this name already exists')

    // Valid non-colliding rename commits automatically on @blur!
    const refreshedInput = wrapper.findAll('.card').slice(BUILTIN_AGENTS.length)[0]!.get('.rename-row input')
    await refreshedInput.setValue('gamma')
    await refreshedInput.trigger('blur')
    await flushPromises()
    expect(
      wrapper
        .findAll('.card')
        .slice(BUILTIN_AGENTS.length)
        .map((card) => card.get('.card-id').text()),
    ).toEqual(['gamma', 'beta'])

    // Verify McpSection inline rename collision guard too.
    const mcpWrapper = mount(McpSection, {
      props: {
        doc: {
          mcp: {
            first: { type: 'local', command: ['npx'] },
            second: { type: 'remote', url: 'https://example.com' },
          },
        },
      },
      global: i18nGlobal(),
    })
    await mcpWrapper.findAll('.card')[0]!.get('.expand-btn').trigger('click')
    await mcpWrapper.get('.rename-row input').setValue('second')
    expect(mcpWrapper.get('.rename-row button').attributes('disabled')).toBeDefined()
    expect(mcpWrapper.text()).toContain('An entry with this name already exists')

    // Verify ProvidersSection and CommandsSection inline rename @blur commit + collision guard too.
    let providerDoc: JsonObject = { provider: { openai: {}, anthropic: {} } }
    const provWrapper = mount(ProvidersSection, {
      props: {
        doc: providerDoc,
        'onUpdate:doc': (next: JsonObject) => {
          providerDoc = next
          void provWrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })
    await provWrapper.findAll('.card')[0]!.get('.expand-btn').trigger('click')
    await provWrapper.get('.rename-row input').setValue('anthropic')
    expect(provWrapper.get('.rename-row button').attributes('disabled')).toBeDefined()
    expect(provWrapper.text()).toContain('An entry with this name already exists')
    await provWrapper.get('.rename-row input').setValue('openai-gateway')
    await provWrapper.get('.rename-row input').trigger('blur')
    expect(Object.keys((providerDoc.provider as JsonObject) ?? {})).toEqual(['openai-gateway', 'anthropic'])

    let cmdDoc: JsonObject = {
      command: { review: { template: '$1' }, deploy: { template: '$2' } },
    }
    const cmdWrapper = mount(CommandsSection, {
      props: {
        doc: cmdDoc,
        'onUpdate:doc': (next: JsonObject) => {
          cmdDoc = next
          void cmdWrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })
    await cmdWrapper.findAll('.card')[0]!.get('.expand-btn').trigger('click')
    await cmdWrapper.get('.rename-row input').setValue('/deploy')
    expect(cmdWrapper.get('.rename-row button').attributes('disabled')).toBeDefined()
    expect(cmdWrapper.text()).toContain('An entry with this name already exists')
    await cmdWrapper.get('.rename-row input').setValue('/audit')
    await cmdWrapper.get('.rename-row input').trigger('blur')
    expect(Object.keys((cmdDoc.command as JsonObject) ?? {})).toEqual(['audit', 'deploy'])

    provWrapper.unmount()
    cmdWrapper.unmount()
    mcpWrapper.unmount()
    wrapper.unmount()
  })

  it('resets provider extra options without losing managed keys and clears invalid variant drafts on profile switch', async () => {
    const { wrapper, getConfigFiles, selectConfigFile } = await mountConfigDialog(
      {
        provider: {
          openai: {
            options: {
              apiKey: '{env:OPENAI_API_KEY}',
              baseURL: 'https://api.openai.com/v1',
              headers: { 'X-Team': 'core' },
              timeout: 45000,
            },
            models: {
              'gpt-5': { variants: { high: { reasoningEffort: 'high' } } },
            },
          },
        },
      },
      'providers',
    )

    await wrapper.get('.card .expand-btn').trigger('click')
    await wrapper.get('.model-card .expand-btn').trigger('click')

    // Click Reset on Extra SDK options -> removes `timeout` while keeping `apiKey`, `baseURL`, and `headers`.
    const extraRow = wrapper
      .findAll('.form-row')
      .find((row) => row.text().includes('Extra SDK options (JSON object)'))!
    await extraRow.get('.text-button').trigger('click')
    expect(
      (wrapper.get('textarea[aria-label="Extra SDK options (JSON object)"]').element as HTMLTextAreaElement)
        .value,
    ).toBe('')
    expect((wrapper.get('input[aria-label="Base URL"]').element as HTMLInputElement).value).toBe(
      'https://api.openai.com/v1',
    )

    // Break variant JSON, then switch profile -> triggers dirty guard; confirming Discard clears variant error.
    const variantArea = wrapper.get('textarea[aria-label="Variant options (JSON object)"]')
    await variantArea.setValue('{ invalid variant')
    expect(wrapper.text()).toContain('Must be a valid JSON object')
    expect(
      wrapper
        .findAll('.footer-actions button')
        .find((btn) => btn.text() === 'Save')!
        .attributes('disabled'),
    ).toBeDefined()

    const profileSelect = wrapper.get('select.profile-select')
    ;(profileSelect.element as HTMLSelectElement).value = 'ref.json.1.bak'
    await profileSelect.trigger('change')
    expect(wrapper.text()).toContain('Unsaved changes')

    await wrapper
      .findAll('.prompt-bar button')
      .find((btn) => btn.text() === 'Discard')!
      .trigger('click')
    await flushPromises()
    expect(getConfigFiles).toHaveBeenCalledWith('ref.json.1.bak', '/work')
    expect(selectConfigFile).not.toHaveBeenCalled()
    expect(wrapper.text()).not.toContain('Must be a valid JSON object')
    wrapper.unmount()
  })
})

describe('Dead i18n keys removal and disabled PermissionRulesEditor inertness', () => {
  it('removes unused config.editor.{apply,expand,collapse} from both en and zh-CN', () => {
    const enEditor = LOCALES.en.config.editor as Record<string, unknown>
    const zhEditor = LOCALES['zh-CN'].config.editor as Record<string, unknown>
    for (const deadKey of ['apply', 'expand', 'collapse']) {
      expect(enEditor[deadKey]).toBeUndefined()
      expect(zhEditor[deadKey]).toBeUndefined()
    }
  })

  it('sets inert on disabled PermissionRulesEditor and blocks mode activation', async () => {
    const onUpdate = vi.fn()
    const wrapper = mount(PermissionRulesEditor, {
      props: {
        modelValue: 'allow',
        disabled: true,
        'onUpdate:modelValue': onUpdate,
      },
      global: i18nGlobal(),
    })

    const root = wrapper.get('.permission-editor')
    expect((root.element as HTMLElement).inert).toBe(true)

    // Attempt to click Default or Rules radio buttons while disabled.
    const radios = wrapper.findAll('[role="radio"]')
    await radios[0]!.trigger('click')
    await radios[2]!.trigger('click')
    expect(onUpdate).not.toHaveBeenCalled()
  })
})

describe('Agents Default variant dropdown from configured and server model variants', () => {
  const serverModels: ModelInfo[] = [
    {
      provider: 'anthropic',
      provider_name: 'Anthropic',
      id: 'claude-sonnet-4-5',
      name: 'Claude Sonnet 4.5',
      context: 200000,
      output: 8192,
      images: true,
      reasoning: true,
      variants: ['medium', 'high', 'max'],
    },
    {
      provider: 'openrouter',
      provider_name: 'OpenRouter',
      id: 'anthropic/claude-opus-4',
      name: 'Claude Opus 4',
      context: 200000,
      output: 8192,
      images: true,
      reasoning: true,
      variants: ['low', 'high'],
    },
  ]

  it('resolves variants from doc + serverModels, strips #variant, and splits on first slash', () => {
    const doc: JsonObject = {
      model: 'anthropic/claude-sonnet-4-5#high',
      provider: {
        anthropic: {
          models: {
            'claude-sonnet-4-5': { variants: { custom: {}, high: {} } },
          },
        },
      },
    }

    expect(configuredVariantOptions(doc, '', serverModels)).toEqual([
      { value: 'custom', label: 'custom' },
      { value: 'high', label: 'high' },
      { value: 'medium', label: 'medium' },
      { value: 'max', label: 'max' },
    ])
    expect(configuredVariantOptions(doc, 'openrouter/anthropic/claude-opus-4#low', serverModels)).toEqual([
      { value: 'low', label: 'low' },
      { value: 'high', label: 'high' },
    ])
    expect(configuredVariantOptions({}, 'invalid-model-ref', serverModels)).toEqual([])
  })

  it('renders single editable SelectField combobox + Reset for built-in and custom agents and syncs changes cleanly', async () => {
    let doc: JsonObject = {
      model: 'anthropic/claude-sonnet-4-5',
      provider: {
        openai: { models: { 'gpt-5': { variants: { minimal: {}, reasoning: {} } } } },
      },
      agent: {
        reviewer: { description: 'Reviewer', model: 'openai/gpt-5' },
      },
    }

    const wrapper = mount(AgentsSection, {
      props: {
        doc,
        serverModels,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      attachTo: document.body,
      global: i18nGlobal(),
    })

    try {
      const cards = wrapper.findAll('.card')
      const buildCard = cards[0]!
      const reviewerCard = cards[cards.length - 1]!
      await buildCard.get('.expand-btn').trigger('click')
      await reviewerCard.get('.expand-btn').trigger('click')

      // Built-in `build` inherits top-level `anthropic/claude-sonnet-4-5` -> variants from serverModels.
      const buildVariantRow = buildCard
        .findAll('.form-row')
        .find((row) => row.text().includes('Default variant'))!
      expect(buildVariantRow.find('select').exists()).toBe(false)
      expect(buildVariantRow.findAll('input')).toHaveLength(1)

      const buildVariantInput = buildVariantRow.get('input[role="combobox"][aria-label="Default variant"]')
      await buildVariantRow.get('button.toggle').trigger('click')
      const buildListbox = document.body.querySelector('[role="listbox"][aria-label="Default variant"]')
      expect(buildListbox).not.toBeNull()
      expect(
        [...buildListbox!.querySelectorAll('[role="option"]')].map((o) => o.textContent?.trim()),
      ).toEqual(['medium', 'high', 'max'])

      ;(buildListbox!.querySelectorAll('[role="option"]')[1] as HTMLElement).click()
      await wrapper.vm.$nextTick()
      expect((doc.agent as JsonObject).build).toEqual({ variant: 'high' })
      expect((buildVariantInput.element as HTMLInputElement).value).toBe('high')
      expect(document.body.querySelector('[role="listbox"]')).toBeNull()

      // Reset button clears variant override on built-in agent and prunes empty agent entry.
      await buildVariantRow.get('.text-button').trigger('click')
      expect((doc.agent as JsonObject).build).toBeUndefined()
      expect(buildVariantRow.find('.text-button').exists()).toBe(false)
      expect((buildVariantInput.element as HTMLInputElement).value).toBe('')

      // Custom `reviewer` uses its own model override `openai/gpt-5` -> variants from doc, plus custom entry & reset.
      const reviewerVariantRow = reviewerCard
        .findAll('.form-row')
        .find((row) => row.text().includes('Default variant'))!
      expect(reviewerVariantRow.find('select').exists()).toBe(false)
      expect(reviewerVariantRow.findAll('input')).toHaveLength(1)

      await reviewerVariantRow.get('button.toggle').trigger('click')
      const reviewerListbox = document.body.querySelector('[role="listbox"][aria-label="Default variant"]')
      expect(reviewerListbox).not.toBeNull()
      expect(
        [...reviewerListbox!.querySelectorAll('[role="option"]')].map((o) => o.textContent?.trim()),
      ).toEqual(['minimal', 'reasoning'])

      const reviewerVariantInput = reviewerVariantRow.get(
        'input[role="combobox"][aria-label="Default variant"]',
      )
      await reviewerVariantInput.setValue('ultra')
      expect(((doc.agent as JsonObject).reviewer as JsonObject).variant).toBe('ultra')
      expect(document.body.querySelector('[role="listbox"]')).toBeNull()

      await reviewerVariantRow.get('.text-button').trigger('click')
      expect(((doc.agent as JsonObject).reviewer as JsonObject).variant).toBeUndefined()
      expect((reviewerVariantInput.element as HTMLInputElement).value).toBe('')
    } finally {
      wrapper.unmount()
      document.body.innerHTML = ''
    }
  })

  it('splits and edits GeneralSection Default model#variant like small_model#variant', async () => {
    let doc: JsonObject = {
      model: 'anthropic/claude-sonnet-4-5#high',
      small_model: 'openai/gpt-5#minimal',
      provider: {
        openai: { models: { 'gpt-5': { variants: { minimal: {}, reasoning: {} } } } },
      },
    }

    const wrapper = mount(GeneralSection, {
      props: {
        doc,
        serverModels,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      attachTo: document.body,
      global: i18nGlobal(),
    })

    try {
      const modelInput = wrapper.get('input[role="combobox"][aria-label="Default model"]')
      const modelVariantRow = wrapper
        .findAll('.form-row')
        .find((row) => row.text().includes('Default model variant'))!
      const modelVariantInput = modelVariantRow.get(
        'input[role="combobox"][aria-label="Default model variant"]',
      )
      const smallModelInput = wrapper.get('input[role="combobox"][aria-label="Small / title model"]')
      const smallVariantInput = wrapper.get('input[role="combobox"][aria-label="Small model variant"]')

      expect((modelInput.element as HTMLInputElement).value).toBe('anthropic/claude-sonnet-4-5')
      expect((modelVariantInput.element as HTMLInputElement).value).toBe('high')
      expect((smallModelInput.element as HTMLInputElement).value).toBe('openai/gpt-5')
      expect((smallVariantInput.element as HTMLInputElement).value).toBe('minimal')

      await modelVariantRow.get('button.toggle').trigger('click')
      const listbox = document.body.querySelector('[role="listbox"][aria-label="Default model variant"]')
      expect(listbox).not.toBeNull()
      expect([...listbox!.querySelectorAll('[role="option"]')].map((o) => o.textContent?.trim())).toEqual([
        'medium',
        'high',
        'max',
      ])
      ;(listbox!.querySelectorAll('[role="option"]')[2] as HTMLElement).click()
      await wrapper.vm.$nextTick()
      expect(doc.model).toBe('anthropic/claude-sonnet-4-5#max')
      expect((modelVariantInput.element as HTMLInputElement).value).toBe('max')

      // Resetting Default model variant strips #variant while preserving the base model.
      await modelVariantRow.get('.text-button').trigger('click')
      expect(doc.model).toBe('anthropic/claude-sonnet-4-5')
      expect((modelVariantInput.element as HTMLInputElement).value).toBe('')

      // Entering a model#variant string in Default model splits base and variant cleanly.
      await modelInput.setValue('openai/gpt-5#reasoning')
      expect(doc.model).toBe('openai/gpt-5#reasoning')
      await modelInput.trigger('blur')
      expect((modelInput.element as HTMLInputElement).value).toBe('openai/gpt-5')
      expect((modelVariantInput.element as HTMLInputElement).value).toBe('reasoning')

      // Clearing Default model clears doc.model and disables Default model variant.
      await modelInput.setValue('')
      expect(doc.model).toBeUndefined()
      expect((modelVariantInput.element as HTMLInputElement).disabled).toBe(true)
    } finally {
      wrapper.unmount()
      document.body.innerHTML = ''
    }
  })
})

describe('Narrow-screen responsive layout rules for config editor components', () => {
  function readComponent(relPath: string): string {
    return readFileSync(resolve(process.cwd(), 'src/components/config', relPath), 'utf8')
  }

  it('stacks FormRow vertically below 600px and keeps action buttons single-line', () => {
    const formRow = readComponent('FormRow.vue')
    expect(formRow).toMatch(
      /@media\s*\(max-width:\s*600px\)\s*\{[^}]*\.form-row\s*\{[^}]*flex-direction:\s*column;/s,
    )
    expect(formRow).toMatch(
      /@media\s*\(max-width:\s*600px\).*\.control\s*\{[^}]*width:\s*100%;[^}]*min-width:\s*0;/s,
    )
    expect(formRow).toMatch(/\.actions\s+:deep\(\.text-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s)
  })

  it('prevents badge and button vertical wrapping across config sections', () => {
    const agents = readComponent('sections/AgentsSection.vue')
    expect(agents).toMatch(/\.custom-badge\s*\{[^}]*flex:\s*none;[^}]*white-space:\s*nowrap;/s)
    expect(agents).toMatch(/\.meta-pill\s*\{[^}]*flex:\s*none;[^}]*white-space:\s*nowrap;/s)
    expect(agents).toMatch(/\.card-head\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(agents).toMatch(/\.card-head\s+:deep\(\.text-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s)
    expect(agents).toMatch(
      /\.section-body\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s,
    )

    const providers = readComponent('sections/ProvidersSection.vue')
    expect(providers).toMatch(/\.section-body\s+:deep\(\.dialog-button\)\s*\{[^}]*flex:\s*none;/s)
    expect(providers).toMatch(
      /\.section-body\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s,
    )
    expect(providers).toMatch(/\.rename-row\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(providers).toMatch(/\.rename-row\s+\.text-input\s*\{[^}]*min-width:\s*0;/s)

    const models = readComponent('sections/ProviderModelsEditor.vue')
    expect(models).toMatch(
      /\.models-editor\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s,
    )
    expect(models).toMatch(/\.chip-btn\s*\{[^}]*white-space:\s*nowrap;/s)
    expect(models).toMatch(/\.add-inline\s*\{[^}]*flex-wrap:\s*wrap;/s)

    const mcp = readComponent('sections/McpSection.vue')
    expect(mcp).toMatch(/\.meta-pill\s*\{[^}]*flex:\s*none;[^}]*white-space:\s*nowrap;/s)
    expect(mcp).toMatch(/\.section-body\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s)
    expect(mcp).toMatch(/\.rename-row,\s*\.paste-row\s*\{[^}]*flex-wrap:\s*wrap;/s)

    const commands = readComponent('sections/CommandsSection.vue')
    expect(commands).toMatch(
      /\.section-body\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s,
    )
    expect(commands).toMatch(/\.rename-row\s*\{[^}]*flex-wrap:\s*wrap;/s)
  })

  it('wraps multi-column config sub-editors cleanly on narrow screens', () => {
    const kv = readComponent('KeyValueEditor.vue')
    expect(kv).toMatch(/@media\s*\(max-width:\s*600px\)\s*\{[^}]*\.kv-row\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(kv).toMatch(/\.footer\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s)

    const perms = readComponent('PermissionRulesEditor.vue')
    expect(perms).toMatch(/@media\s*\(max-width:\s*600px\)\s*\{[^}]*\.rule-row\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(perms).toMatch(
      /\.rules-footer\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s,
    )

    const delays = readComponent('ToolDelaysEditor.vue')
    expect(delays).toMatch(
      /@media\s*\(max-width:\s*600px\)\s*\{[^}]*\.delay-row\s*\{[^}]*flex-wrap:\s*wrap;/s,
    )
    expect(delays).toMatch(/\.footer\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s)

    const stringList = readComponent('StringListEditor.vue')
    expect(stringList).toMatch(/\.add-row\s*\{[^}]*flex-wrap:\s*wrap;/s)
    expect(stringList).toMatch(
      /\.add-row\s+:deep\(\.dialog-button\s+\.face\)\s*\{[^}]*white-space:\s*nowrap;/s,
    )

    const secret = readComponent('SecretField.vue')
    expect(secret).toMatch(/\.toggle\s*\{[^}]*white-space:\s*nowrap;/s)
    expect(secret).toMatch(/\.badge\s*\{[^}]*white-space:\s*nowrap;/s)
  })
})

describe('Per-provider proxy option helpers and ProvidersSection proxy controls', () => {
  it('excludes and preserves options.proxy in extractExtraProviderOptions and mergeExtraProviderOptions', () => {
    const provider: JsonObject = {
      options: {
        apiKey: '{env:OPENAI_API_KEY}',
        baseURL: 'https://api.openai.com/v1',
        proxy: 'socks5h://127.0.0.1:1080',
        headers: { 'X-Org': 'acme' },
        timeout: 30000,
      },
    }

    expect(extractExtraProviderOptions(provider)).toEqual({ timeout: 30000 })

    const merged = mergeExtraProviderOptions(provider, { extraBody: { topK: 16 } })
    expect(merged).toEqual({
      apiKey: '{env:OPENAI_API_KEY}',
      baseURL: 'https://api.openai.com/v1',
      proxy: 'socks5h://127.0.0.1:1080',
      headers: { 'X-Org': 'acme' },
      extraBody: { topK: 16 },
    })
    expect(Object.keys(merged!)).toEqual(['apiKey', 'baseURL', 'proxy', 'headers', 'extraBody'])

    expect(mergeExtraProviderOptions(provider, undefined)).toEqual({
      apiKey: '{env:OPENAI_API_KEY}',
      baseURL: 'https://api.openai.com/v1',
      proxy: 'socks5h://127.0.0.1:1080',
      headers: { 'X-Org': 'acme' },
    })
  })

  it('switches proxy modes, manages custom URL drafts and validation, and resets cleanly', async () => {
    let doc: JsonObject = {
      provider: {
        openai: { options: { timeout: 30000 } },
      },
    }

    const wrapper = mount(ProvidersSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })

    await wrapper.get('.expand-btn').trigger('click')
    const proxySelect = wrapper.get('select[aria-label="Proxy"]')
    expect((proxySelect.element as HTMLSelectElement).value).toBe('inherit')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    // Switch to Follow system settings -> writes explicit 'system'.
    await proxySelect.setValue('system')
    expect(((doc.provider as JsonObject).openai as JsonObject).options).toEqual({
      timeout: 30000,
      proxy: 'system',
    })
    expect((wrapper.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('system')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    // Switch back to Inherit global proxy -> removes options.proxy.
    await proxySelect.setValue('inherit')
    expect(((doc.provider as JsonObject).openai as JsonObject).options).toEqual({
      timeout: 30000,
    })
    expect((wrapper.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('inherit')

    // Switch to No proxy -> writes 'none'.
    await proxySelect.setValue('none')
    expect(((doc.provider as JsonObject).openai as JsonObject).options).toEqual({
      timeout: 30000,
      proxy: 'none',
    })
    expect((wrapper.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('none')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    // Switch to Custom -> shows input without writing empty string into options.proxy.
    await proxySelect.setValue('custom')
    expect((wrapper.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('custom')
    const proxyUrlInput = wrapper.get('input[aria-label="Proxy URL"]')
    expect((proxyUrlInput.element as HTMLInputElement).value).toBe('')
    expect((((doc.provider as JsonObject).openai as JsonObject).options as JsonObject).proxy).toBe('none')

    // Unsupported scheme shows inline hint; {env:...} and socks5h:// clear the hint.
    await proxyUrlInput.setValue('127.0.0.1:7890')
    expect(wrapper.text()).toContain('Unsupported proxy URL')
    expect((((doc.provider as JsonObject).openai as JsonObject).options as JsonObject).proxy).toBe(
      '127.0.0.1:7890',
    )

    await proxyUrlInput.setValue('{env:MY_PROXY}')
    expect(wrapper.text()).not.toContain('Unsupported proxy URL')
    expect((((doc.provider as JsonObject).openai as JsonObject).options as JsonObject).proxy).toBe(
      '{env:MY_PROXY}',
    )

    await proxyUrlInput.setValue('  socks5h://127.0.0.1:1080  ')
    expect(wrapper.text()).not.toContain('Unsupported proxy URL')
    expect((((doc.provider as JsonObject).openai as JsonObject).options as JsonObject).proxy).toBe(
      'socks5h://127.0.0.1:1080',
    )

    // Switch away to 'none' and back to 'custom' restores the previous draft.
    await proxySelect.setValue('none')
    expect((((doc.provider as JsonObject).openai as JsonObject).options as JsonObject).proxy).toBe('none')
    await proxySelect.setValue('custom')
    expect((wrapper.get('input[aria-label="Proxy URL"]').element as HTMLInputElement).value).toBe(
      '  socks5h://127.0.0.1:1080  ',
    )
    expect((((doc.provider as JsonObject).openai as JsonObject).options as JsonObject).proxy).toBe(
      'socks5h://127.0.0.1:1080',
    )

    // Clearing the URL removes options.proxy while keeping the custom input visible.
    await wrapper.get('input[aria-label="Proxy URL"]').setValue('')
    expect((((doc.provider as JsonObject).openai as JsonObject).options as JsonObject).proxy).toBeUndefined()
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(true)

    // Entering a URL again enables Reset; clicking Reset removes options.proxy and restores inherit.
    await wrapper.get('input[aria-label="Proxy URL"]').setValue('socks5h://127.0.0.1:1080')
    const proxyRow = wrapper.findAll('.form-row').find((row) => row.text().includes('Proxy'))!
    await proxyRow.get('.text-button').trigger('click')
    expect(((doc.provider as JsonObject).openai as JsonObject).options).toEqual({ timeout: 30000 })
    expect((wrapper.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('inherit')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    wrapper.unmount()
  })

  it('echoes inherit, false, direct, system, and custom proxy URLs accurately and handles external doc changes', async () => {
    const wrapper = mount(ProvidersSection, {
      props: {
        doc: {
          provider: {
            boolOff: { options: { proxy: false } },
            directOff: { options: { proxy: 'Direct' } },
            systemExplicit: { options: { proxy: 'SYSTEM' } },
            inheritExplicit: { options: { proxy: 'INHERIT' } },
            customSocks: { options: { proxy: 'socks5h://127.0.0.1:1080' } },
          },
        },
      },
      global: i18nGlobal(),
    })

    const cards = wrapper.findAll('.card')
    for (const card of cards) {
      await card.get('.expand-btn').trigger('click')
    }

    expect((cards[0]!.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('none')
    expect((cards[1]!.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('none')
    expect((cards[2]!.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('system')
    expect((cards[3]!.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('inherit')
    expect((cards[4]!.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('custom')
    expect((cards[4]!.get('input[aria-label="Proxy URL"]').element as HTMLInputElement).value).toBe(
      'socks5h://127.0.0.1:1080',
    )

    // External doc replacement clears local custom mode/draft state and falls back to inherit.
    await cards[2]!.get('select[aria-label="Proxy"]').setValue('custom')
    expect(cards[2]!.find('input[aria-label="Proxy URL"]').exists()).toBe(true)
    await wrapper.setProps({
      doc: {
        provider: {
          systemExplicit: {},
        },
      },
    })
    expect((wrapper.get('select[aria-label="Proxy"]').element as HTMLSelectElement).value).toBe('inherit')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    wrapper.unmount()
  })
})

describe('Global proxy controls in GeneralSection', () => {
  it('defaults to system, writes none/custom with draft preservation and validation, and resets cleanly', async () => {
    let doc: JsonObject = {}

    const wrapper = mount(GeneralSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })

    const proxySelect = wrapper.get('select[aria-label="Global proxy"]')
    expect((proxySelect.element as HTMLSelectElement).value).toBe('system')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    // Switch to No proxy -> writes 'none'.
    await proxySelect.setValue('none')
    expect(doc.proxy).toBe('none')
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe('none')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    // Switch to Custom -> reveals input without overwriting doc.proxy with empty string.
    await proxySelect.setValue('custom')
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe(
      'custom',
    )
    const proxyUrlInput = wrapper.get('input[aria-label="Proxy URL"]')
    expect((proxyUrlInput.element as HTMLInputElement).value).toBe('')
    expect(doc.proxy).toBe('none')

    // Invalid URL shows inline hint; {env:VAR} and supported schemes clear it.
    await proxyUrlInput.setValue('127.0.0.1:7890')
    expect(wrapper.text()).toContain('Unsupported proxy URL')
    expect(doc.proxy).toBe('127.0.0.1:7890')

    await proxyUrlInput.setValue('{env:GLOBAL_PROXY}')
    expect(wrapper.text()).not.toContain('Unsupported proxy URL')
    expect(doc.proxy).toBe('{env:GLOBAL_PROXY}')

    await proxyUrlInput.setValue('  socks5h://127.0.0.1:1080  ')
    expect(wrapper.text()).not.toContain('Unsupported proxy URL')
    expect(doc.proxy).toBe('socks5h://127.0.0.1:1080')

    // Switching away and back preserves draft.
    await proxySelect.setValue('none')
    expect(doc.proxy).toBe('none')
    await proxySelect.setValue('custom')
    expect((wrapper.get('input[aria-label="Proxy URL"]').element as HTMLInputElement).value).toBe(
      '  socks5h://127.0.0.1:1080  ',
    )
    expect(doc.proxy).toBe('socks5h://127.0.0.1:1080')

    // Clearing the URL removes top-level proxy while keeping the custom input visible.
    await wrapper.get('input[aria-label="Proxy URL"]').setValue('')
    expect(doc.proxy).toBeUndefined()
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(true)

    // Entering a URL enables Reset; clicking Reset removes proxy and returns to system.
    await wrapper.get('input[aria-label="Proxy URL"]').setValue('http://127.0.0.1:7890')
    expect(doc.proxy).toBe('http://127.0.0.1:7890')
    const proxyRow = wrapper.findAll('.form-row').find((row) => row.text().includes('Global proxy'))!
    await proxyRow.get('.text-button').trigger('click')
    expect(doc.proxy).toBeUndefined()
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe(
      'system',
    )
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    wrapper.unmount()
  })

  it('echoes false, Direct, SYSTEM, and custom proxy URLs accurately and resets local state on external doc updates', async () => {
    const wrapper = mount(GeneralSection, {
      props: {
        doc: { proxy: false },
      },
      global: i18nGlobal(),
    })

    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe('none')

    await wrapper.setProps({ doc: { proxy: 'Direct' } })
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe('none')

    await wrapper.setProps({ doc: { proxy: 'SYSTEM' } })
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe(
      'system',
    )

    await wrapper.setProps({ doc: { proxy: 'socks5h://127.0.0.1:1080' } })
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe(
      'custom',
    )
    expect((wrapper.get('input[aria-label="Proxy URL"]').element as HTMLInputElement).value).toBe(
      'socks5h://127.0.0.1:1080',
    )

    // Switch to custom locally, then replace doc externally -> clears custom draft/mode.
    await wrapper.setProps({ doc: {} })
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe(
      'system',
    )
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    await wrapper.get('select[aria-label="Global proxy"]').setValue('custom')
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(true)
    await wrapper.setProps({ doc: {} })
    expect((wrapper.get('select[aria-label="Global proxy"]').element as HTMLSelectElement).value).toBe(
      'system',
    )
    expect(wrapper.find('input[aria-label="Proxy URL"]').exists()).toBe(false)

    wrapper.unmount()
  })
})

describe('Update settings controls in GeneralSection', () => {
  it('defaults update.check to startup, writes manual/off, removes key on startup/reset, and toggles prerelease & auto_download', async () => {
    let doc: JsonObject = {}

    const wrapper = mount(GeneralSection, {
      props: {
        doc,
        'onUpdate:doc': (next: JsonObject) => {
          doc = next
          void wrapper.setProps({ doc: next })
        },
      },
      global: i18nGlobal(),
    })

    const checkSelect = wrapper.get('select[aria-label="Update check"]')
    const prereleaseSwitch = wrapper.get('button[role="switch"][aria-label="Include pre-releases"]')
    const autoDownloadSwitch = wrapper.get('button[role="switch"][aria-label="Auto-download updates"]')

    expect((checkSelect.element as HTMLSelectElement).value).toBe('startup')
    expect(prereleaseSwitch.attributes('aria-checked')).toBe('false')
    expect(autoDownloadSwitch.attributes('aria-checked')).toBe('false')

    // Selecting manual / off writes update.check.
    await checkSelect.setValue('manual')
    expect((doc.update as JsonObject).check).toBe('manual')
    await checkSelect.setValue('off')
    expect((doc.update as JsonObject).check).toBe('off')

    // Selecting default 'startup' removes update.check (and prunes empty update object).
    await checkSelect.setValue('startup')
    expect(doc.update).toBeUndefined()

    // Reset button on update.check removes the configured value.
    await checkSelect.setValue('manual')
    expect((doc.update as JsonObject).check).toBe('manual')
    const checkRow = wrapper.findAll('.form-row').find((row) => row.text().includes('Update check'))!
    await checkRow.get('.text-button').trigger('click')
    expect(doc.update).toBeUndefined()
    expect((wrapper.get('select[aria-label="Update check"]').element as HTMLSelectElement).value).toBe(
      'startup',
    )

    // Toggling prerelease and auto_download writes booleans and supports Reset.
    await prereleaseSwitch.trigger('click')
    expect((doc.update as JsonObject).prerelease).toBe(true)
    expect(prereleaseSwitch.attributes('aria-checked')).toBe('true')

    await autoDownloadSwitch.trigger('click')
    expect((doc.update as JsonObject).auto_download).toBe(true)
    expect(autoDownloadSwitch.attributes('aria-checked')).toBe('true')

    const prereleaseRow = wrapper
      .findAll('.form-row')
      .find((row) => row.text().includes('Include pre-releases'))!
    await prereleaseRow.get('.text-button').trigger('click')
    expect(doc.update).toEqual({ auto_download: true })
    expect(prereleaseSwitch.attributes('aria-checked')).toBe('false')

    const autoDownloadRow = wrapper
      .findAll('.form-row')
      .find((row) => row.text().includes('Auto-download updates'))!
    await autoDownloadRow.get('.text-button').trigger('click')
    expect(doc.update).toBeUndefined()
    expect(autoDownloadSwitch.attributes('aria-checked')).toBe('false')

    wrapper.unmount()
  })
})
