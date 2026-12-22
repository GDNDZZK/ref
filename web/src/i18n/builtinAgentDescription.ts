// Localizes built-in agent descriptions for display only when they exactly match a built-in default.
// Backend AgentConfig.description values sent to models remain untouched.

import { translate } from './index.ts'

interface BuiltinAgentDescriptionEntry {
  key: string
  defaults: readonly string[]
}

const BUILTIN_AGENT_DESCRIPTIONS: Readonly<Record<string, BuiltinAgentDescriptionEntry>> = {
  build: {
    key: 'agent.builtin.build.description',
    defaults: ['Default agent with full tool access.'],
  },
  plan: {
    key: 'agent.builtin.plan.description',
    defaults: ['Analysis and planning; can only create or edit Markdown (.md) files.'],
  },
  general: {
    key: 'agent.builtin.general.description',
    defaults: ['General-purpose agent for multi-step tasks; runs in its own session.'],
  },
  explore: {
    key: 'agent.builtin.explore.description',
    defaults: ['Fast read-only agent for finding files, searching code, and answering codebase questions.'],
  },
  ref: {
    key: 'agent.builtin.ref.description',
    defaults: [
      'Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates.',
      'Configures and updates ref itself: manages ref.json, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates.',
    ],
  },
  compaction: {
    key: 'agent.builtin.compaction.description',
    defaults: ['Summarizes the conversation when the context is compacted (/compact, automatic).'],
  },
}

export function localizeAgentDescription(
  name: string,
  description: string,
  t: (key: string) => string = translate,
): string {
  if (!Object.hasOwn(BUILTIN_AGENT_DESCRIPTIONS, name)) return description
  const entry = BUILTIN_AGENT_DESCRIPTIONS[name]
  if (!entry || !entry.defaults.includes(description.trim())) return description
  return t(entry.key)
}
