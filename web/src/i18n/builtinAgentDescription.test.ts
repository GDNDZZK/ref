import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import AgentsDialog from '../components/dialogs/AgentsDialog.vue'
import { useConnectionStore } from '../stores/connection.ts'
import { localizeAgentDescription } from './builtinAgentDescription.ts'
import { createAppI18n } from './index.ts'

const REF_NEW_DESC =
  'Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates.'
const REF_LEGACY_DESC =
  'Configures and updates ref itself: manages ref.json, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates.'

const BUILTIN_DEFAULTS: ReadonlyArray<{
  name: string
  en: string
  zh: string
}> = [
  {
    name: 'build',
    en: 'Default agent with full tool access.',
    zh: '默认智能体，拥有完整工具权限。',
  },
  {
    name: 'plan',
    en: 'Analysis and planning; can only create or edit Markdown (.md) files.',
    zh: '分析与规划；仅可创建或编辑 Markdown（.md）文件。',
  },
  {
    name: 'general',
    en: 'General-purpose agent for multi-step tasks; runs in its own session.',
    zh: '适用于多步骤任务的通用智能体，在独立会话中运行。',
  },
  {
    name: 'explore',
    en: 'Fast read-only agent for finding files, searching code, and answering codebase questions.',
    zh: '快速只读智能体，用于查找文件、搜索代码和解答代码库问题。',
  },
  {
    name: 'ref',
    en: REF_NEW_DESC,
    zh: '配置与更新 ref 自身：管理 ref.json、profiles.json 与远程订阅、技能、MCP 服务器、供应商、权限、延迟、自定义智能体、命令、发布说明和自更新。',
  },
  {
    name: 'compaction',
    en: 'Summarizes the conversation when the context is compacted (/compact, automatic).',
    zh: '在上下文压缩（/compact 或自动压缩）时总结对话内容。',
  },
]

describe('localizeAgentDescription', () => {
  beforeEach(() => {
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  })

  it('localizes matching built-in defaults in zh-CN and keeps English in en', () => {
    const zhI18n = createAppI18n(['zh-CN'])
    for (const entry of BUILTIN_DEFAULTS) {
      expect(localizeAgentDescription(entry.name, entry.en, zhI18n.global.t), entry.name).toBe(entry.zh)
      expect(localizeAgentDescription(entry.name, `  ${entry.en}  `, zhI18n.global.t), entry.name).toBe(
        entry.zh,
      )
    }
    expect(localizeAgentDescription('ref', REF_LEGACY_DESC, zhI18n.global.t)).toBe(
      BUILTIN_DEFAULTS.find((entry) => entry.name === 'ref')!.zh,
    )

    const enI18n = createAppI18n(['en'])
    for (const entry of BUILTIN_DEFAULTS) {
      expect(localizeAgentDescription(entry.name, entry.en, enI18n.global.t), entry.name).toBe(entry.en)
    }
    expect(localizeAgentDescription('ref', REF_LEGACY_DESC, enI18n.global.t)).toBe(REF_NEW_DESC)
  })

  it('uses the global translate helper when no translator function is passed', () => {
    createAppI18n(['zh-CN'])
    expect(localizeAgentDescription('build', 'Default agent with full tool access.')).toBe(
      '默认智能体，拥有完整工具权限。',
    )

    createAppI18n(['en'])
    expect(localizeAgentDescription('build', 'Default agent with full tool access.')).toBe(
      'Default agent with full tool access.',
    )
  })

  it('preserves user-overridden built-in descriptions and custom agent descriptions', () => {
    const zhI18n = createAppI18n(['zh-CN'])
    expect(localizeAgentDescription('plan', 'My custom planning workflow', zhI18n.global.t)).toBe(
      'My custom planning workflow',
    )
    expect(localizeAgentDescription('ref', 'Custom ref description', zhI18n.global.t)).toBe(
      'Custom ref description',
    )
    expect(
      localizeAgentDescription('custom', 'Default agent with full tool access.', zhI18n.global.t),
    ).toBe('Default agent with full tool access.')
    expect(
      localizeAgentDescription('toString', 'Default agent with full tool access.', zhI18n.global.t),
    ).toBe('Default agent with full tool access.')
  })

  it('renders localized built-in descriptions and preserves overrides in AgentsDialog', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const connection = useConnectionStore()
    connection.config = {
      agents: [
        {
          name: 'build',
          description: 'Default agent with full tool access.',
          model: null,
          creatable: true,
          can_spawn: true,
          color: null,
        },
        {
          name: 'plan',
          description: 'Custom plan instructions',
          model: null,
          creatable: true,
          can_spawn: false,
          color: null,
        },
        {
          name: 'ref',
          description: REF_LEGACY_DESC,
          model: null,
          creatable: true,
          can_spawn: false,
          color: null,
        },
        {
          name: 'reviewer',
          description: 'Reviews pull requests',
          model: null,
          creatable: true,
          can_spawn: false,
          color: null,
        },
      ],
      default_agent: 'build',
      models: [],
      commands: [],
      mcp: [],
      tui: null,
      warnings: [],
    }

    const wrapper = mount(AgentsDialog, {
      props: { sessionId: 's1' },
      global: { plugins: [pinia, createAppI18n(['zh-CN'])] },
    })

    expect(wrapper.findAll('.row .detail').map((node) => node.text())).toEqual([
      '默认智能体，拥有完整工具权限。',
      'Custom plan instructions',
      '配置与更新 ref 自身：管理 ref.json、profiles.json 与远程订阅、技能、MCP 服务器、供应商、权限、延迟、自定义智能体、命令、发布说明和自更新。',
      'Reviews pull requests',
    ])

    // Bilingual search: matches both localized Chinese and original English description.
    const input = wrapper.get('input.field')
    await input.setValue('完整工具权限')
    expect(wrapper.findAll('.row .name').map((node) => node.text())).toEqual(['build'])

    await input.setValue('full tool access')
    expect(wrapper.findAll('.row .name').map((node) => node.text())).toEqual(['build'])
  })
})
