import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { beforeAll, describe, expect, it } from 'vitest'
import { createAppI18n } from '../i18n/index.ts'
import { preloadMathEngine } from '../markdown/math.ts'
import type { InstructionsBlock as InstructionsBlockModel } from '../model/blocks.ts'
import InstructionsBlock from './InstructionsBlock.vue'

function makeBlock(overrides: Partial<InstructionsBlockModel> = {}): InstructionsBlockModel {
  return {
    kind: 'instructions',
    key: 'msg_instr_1:instructions',
    messageId: 'msg_instr_1',
    streaming: false,
    stale: false,
    paths: ['/home/user/project/src/AGENTS.md'],
    text: [
      'Loaded directory instructions for files read in this turn:',
      '<instructions path="/home/user/project/src/AGENTS.md">',
      '## Parser rules',
      '',
      'Keep **parser** functions pure.',
      '',
      '- No side effects',
      '</instructions>',
    ].join('\n'),
    time: 1000,
    ...overrides,
  }
}

function mountBlock(block: InstructionsBlockModel, locale: 'en' | 'zh-CN' = 'en') {
  return mount(InstructionsBlock, {
    props: { block },
    global: { plugins: [createPinia(), createAppI18n([locale])] },
  })
}

describe('InstructionsBlock', () => {
  beforeAll(async () => {
    await preloadMathEngine()
  })

  it('starts collapsed with path summary and lazily renders Markdown and full path on expand', async () => {
    const wrapper = mountBlock(makeBlock())

    const toggle = wrapper.get('button.instructions-toggle')
    expect(toggle.attributes('aria-expanded')).toBe('false')
    expect(toggle.attributes('title')).toBe('/home/user/project/src/AGENTS.md')
    expect(toggle.text()).toContain('Loaded instructions')
    expect(toggle.text()).toContain('src/AGENTS.md')
    expect(wrapper.find('.rich-content').exists()).toBe(false)
    expect(wrapper.find('.instructions-body.open').exists()).toBe(false)

    await toggle.trigger('click')

    expect(toggle.attributes('aria-expanded')).toBe('true')
    expect(wrapper.find('.instructions-body.open').exists()).toBe(true)
    expect(wrapper.get('.instruction-path').text()).toBe('/home/user/project/src/AGENTS.md')
    expect(wrapper.find('.rich-content h2').text()).toBe('Parser rules')
    expect(wrapper.find('.rich-content strong').text()).toBe('parser')
    expect(wrapper.find('.rich-content li').text()).toBe('No side effects')
    expect(wrapper.text()).not.toContain('<instructions')
    expect(wrapper.text()).not.toContain('</instructions>')
    wrapper.unmount()
  })

  it('summarizes multiple files with +N, renders omitted badges, and resets on key change', async () => {
    const block = makeBlock({
      paths: ['/repo/src/AGENTS.md', '/repo/web/CLAUDE.md'],
      text: [
        'Loaded directory instructions for files read in this turn:',
        '<instructions path="/repo/src/AGENTS.md">',
        'Use **strict** types.',
        '</instructions>',
        '',
        '<instructions path="/repo/web/CLAUDE.md" omitted="too_large" bytes="70000">',
        'File is too large to inline.',
        '</instructions>',
        '',
        '<instructions path="/repo/web/SECRET.md" omitted="unreadable">',
        'Permission denied.',
        '</instructions>',
      ].join('\n'),
    })
    const wrapper = mountBlock(block, 'zh-CN')

    const toggle = wrapper.get('button.instructions-toggle')
    expect(toggle.text()).toContain('已载入指令')
    expect(toggle.text()).toContain('src/AGENTS.md +1')
    expect(toggle.attributes('title')).toBe('/repo/src/AGENTS.md\n/repo/web/CLAUDE.md')

    await toggle.trigger('click')
    const entries = wrapper.findAll('.instruction-entry')
    expect(entries).toHaveLength(3)
    expect(entries[0]?.get('.instruction-path').text()).toBe('/repo/src/AGENTS.md')
    expect(entries[1]?.get('.instruction-path').text()).toBe('/repo/web/CLAUDE.md')
    expect(entries[1]?.get('.instruction-badge').text()).toBe('文件过大')
    expect(entries[1]?.get('.instruction-bytes').text()).toBe('68.4 KB')
    expect(entries[2]?.get('.instruction-badge').text()).toBe('无法读取')

    await wrapper.setProps({ block: makeBlock({ key: 'msg_instr_2:instructions' }) })
    expect(wrapper.get('button.instructions-toggle').attributes('aria-expanded')).toBe('false')
    wrapper.unmount()
  })

  it('falls back safely for raw untagged markdown and keeps HTML payloads inert', async () => {
    const wrapper = mountBlock(
      makeBlock({
        paths: [],
        text: 'Rule **one** <script>window.__xss = 1</script>',
      }),
    )

    await wrapper.get('button.instructions-toggle').trigger('click')
    expect(wrapper.find('.instruction-header').exists()).toBe(false)
    expect(wrapper.find('.rich-content strong').text()).toBe('one')
    expect(wrapper.element.querySelector('script')).toBeNull()
    expect(wrapper.text()).toContain('<script>window.__xss = 1</script>')
    wrapper.unmount()
  })
})
