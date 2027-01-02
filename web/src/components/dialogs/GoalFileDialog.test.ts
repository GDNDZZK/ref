import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../../i18n/index.ts'
import type { ChatSession } from '../../model/chatSession.ts'
import type { GoalFileContent } from '../../proto/generated'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useWorkspaceStore } from '../../stores/workspace.ts'
import CodeBlock from '../CodeBlock.vue'
import ImageLightbox from '../ImageLightbox.vue'
import MermaidBlock from '../MermaidBlock.vue'
import RichContent from '../RichContent.vue'
import SvgBlock from '../SvgBlock.vue'
import GoalFileDialog from './GoalFileDialog.vue'

const PNG_1X1_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function mountDialog(path: string, goalFile: ReturnType<typeof vi.fn>, locale: 'en' | 'zh-CN' = 'en') {
  const pinia = createPinia()
  setActivePinia(pinia)
  const workspace = useWorkspaceStore(pinia)
  const dialogs = useDialogsStore(pinia)
  dialogs.open({ kind: 'goalFile', sessionId: 'ses_1', messageId: 'msg_1', callId: 'call_1', path })
  vi.spyOn(workspace, 'chat').mockReturnValue({ goalFile } as unknown as ChatSession)
  const wrapper = mount(GoalFileDialog, {
    attachTo: document.body,
    props: { sessionId: 'ses_1', messageId: 'msg_1', callId: 'call_1', path },
    global: {
      plugins: [pinia, createAppI18n([locale])],
      stubs: { transition: false },
    },
  })
  return { wrapper, dialogs, workspace }
}

beforeEach(() => {
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  document.body.innerHTML = ''
})

afterEach(() => {
  document.body.innerHTML = ''
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('GoalFileDialog', () => {
  it('renders markdown tables and mermaid diagrams through RichContent', async () => {
    const markdown = [
      '# Plan',
      '',
      '| a | b |',
      '|---|---|',
      '| 1 | 2 |',
      '',
      '```mermaid',
      'flowchart TD',
      '  A --> B',
      '```',
      '',
      '```svg',
      '<svg viewBox="0 0 80 40"><rect width="80" height="40" fill="#325aaf"/></svg>',
      '```',
    ].join('\n')
    const goalFile = vi.fn().mockResolvedValue({
      type: 'text',
      path: '/repo/docs/plan.md',
      bytes: markdown.length,
      text: markdown,
    } satisfies GoalFileContent)

    const { wrapper } = mountDialog('/repo/docs/plan.md', goalFile)
    expect(wrapper.find('.loading').exists()).toBe(true)
    await flushPromises()
    await nextTick()

    expect(goalFile).toHaveBeenCalledWith('msg_1', 'call_1', '/repo/docs/plan.md')
    expect(wrapper.get('[role="dialog"]').attributes('aria-label')).toBe('plan.md')
    expect(wrapper.get('.path').text()).toBe('/repo/docs/plan.md')
    expect(wrapper.get('.caption').text()).toContain('Current content on disk')
    expect(wrapper.findComponent(RichContent).exists()).toBe(true)
    expect(wrapper.find('table').exists()).toBe(true)
    expect(wrapper.findComponent(MermaidBlock).exists()).toBe(true)
    expect(wrapper.findComponent(SvgBlock).exists()).toBe(true)
    wrapper.unmount()
  })

  it('keeps non-markdown .svg files as plain source in CodeBlock', async () => {
    const rawSvg = '<svg viewBox="0 0 40 40"><rect width="40" height="40"/></svg>'
    const goalFile = vi.fn().mockResolvedValue({
      type: 'text',
      path: '/repo/assets/logo.svg',
      bytes: rawSvg.length,
      text: rawSvg,
    } satisfies GoalFileContent)

    const { wrapper } = mountDialog('/repo/assets/logo.svg', goalFile)
    await flushPromises()
    await nextTick()

    expect(wrapper.findComponent(SvgBlock).exists()).toBe(false)
    const code = wrapper.findComponent(CodeBlock)
    expect(code.exists()).toBe(true)
    expect(code.props('block').language).toBe('svg')
    expect(code.text()).toContain('<svg viewBox="0 0 40 40">')
    wrapper.unmount()
  })

  it('renders non-markdown text in CodeBlock with extension as language', async () => {
    const goalFile = vi.fn().mockResolvedValue({
      type: 'text',
      path: '/repo/src/index.ts',
      bytes: 18,
      text: 'export const x = 1',
    } satisfies GoalFileContent)

    const { wrapper } = mountDialog('/repo/src/index.ts', goalFile)
    await flushPromises()
    await nextTick()

    const code = wrapper.findComponent(CodeBlock)
    expect(code.exists()).toBe(true)
    expect(code.props('block').language).toBe('ts')
    expect(code.text()).toContain('export const x = 1')
    wrapper.unmount()
  })

  it('renders images as a data URL and opens ImageLightbox on click', async () => {
    const goalFile = vi.fn().mockResolvedValue({
      type: 'image',
      path: '/repo/shots/home.png',
      bytes: 68,
      image: { mime: 'image/png', data: PNG_1X1_B64, id: null, size: 68 },
    } satisfies GoalFileContent)

    const { wrapper } = mountDialog('/repo/shots/home.png', goalFile)
    await flushPromises()
    await nextTick()

    const img = wrapper.get('img.image')
    expect(img.attributes('src')).toBe(`data:image/png;base64,${PNG_1X1_B64}`)
    expect(wrapper.findComponent(ImageLightbox).exists()).toBe(false)

    await wrapper.get('button.image-button').trigger('click')
    await nextTick()

    const lightbox = wrapper.findComponent(ImageLightbox)
    expect(lightbox.exists()).toBe(true)
    expect(lightbox.props('open')).toBe(true)
    expect(lightbox.props('url')).toBe(`data:image/png;base64,${PNG_1X1_B64}`)
    wrapper.unmount()
  })

  it('shows server error text and retries on demand', async () => {
    const goalFile = vi
      .fn()
      .mockRejectedValueOnce(new Error('Goal file not found'))
      .mockResolvedValueOnce({
        type: 'text',
        path: '/repo/docs/spec.md',
        bytes: 5,
        text: 'hello',
      } satisfies GoalFileContent)

    const { wrapper } = mountDialog('/repo/docs/spec.md', goalFile)
    await flushPromises()
    await nextTick()

    expect(wrapper.get('.error-title').text()).toBe('Cannot preview this file')
    expect(wrapper.get('.error-message').text()).toBe('Goal file not found')

    const retry = wrapper.findAll('button').find((btn) => btn.text() === 'Retry')
    expect(retry).toBeDefined()
    await retry!.trigger('click')
    await flushPromises()
    await nextTick()

    expect(goalFile).toHaveBeenCalledTimes(2)
    expect(wrapper.find('.error').exists()).toBe(false)
    expect(wrapper.findComponent(RichContent).text()).toContain('hello')
    wrapper.unmount()
  })

  it('switches to error state when image decoding fails', async () => {
    const goalFile = vi.fn().mockResolvedValue({
      type: 'image',
      path: '/repo/shots/corrupt.png',
      bytes: 12,
      image: { mime: 'image/png', data: 'AAAA', id: null, size: 12 },
    } satisfies GoalFileContent)

    const { wrapper } = mountDialog('/repo/shots/corrupt.png', goalFile)
    await flushPromises()
    await nextTick()

    await wrapper.get('img.image').trigger('error')
    await nextTick()

    expect(wrapper.get('.error-title').text()).toBe('Cannot preview this file')
    expect(wrapper.get('.error-message').text()).toBe('The image could not be decoded.')
    wrapper.unmount()
  })

  it('clears error and renders file content after retry', async () => {
    const first = deferred<GoalFileContent>()
    const second = deferred<GoalFileContent>()
    const goalFile = vi.fn().mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise)

    const { wrapper } = mountDialog('/repo/docs/plan.md', goalFile)
    first.reject(new Error('first failed'))
    await flushPromises()
    await nextTick()

    const retry = wrapper.findAll('button').find((btn) => btn.text() === 'Retry')
    await retry!.trigger('click')
    second.resolve({
      type: 'text',
      path: '/repo/docs/plan.md',
      bytes: 6,
      text: 'second',
    })
    await flushPromises()
    await nextTick()

    expect(wrapper.find('.error').exists()).toBe(false)
    expect(wrapper.findComponent(RichContent).text()).toContain('second')
    wrapper.unmount()
  })

  it('drops results arriving after unmount without error', async () => {
    const pending = deferred<GoalFileContent>()
    const goalFile = vi.fn().mockReturnValueOnce(pending.promise)

    const { wrapper } = mountDialog('/repo/docs/plan.md', goalFile)
    wrapper.unmount()

    pending.resolve({
      type: 'text',
      path: '/repo/docs/plan.md',
      bytes: 4,
      text: 'late',
    })
    await flushPromises()
  })
})
