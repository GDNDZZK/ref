import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { effectScope, nextTick, reactive } from 'vue'
import type { EffectScope } from 'vue'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import type { MarkdownBlock as MarkdownBlockModel } from '../model/blocks.ts'
import MarkdownBlock from '../components/MarkdownBlock.vue'
import { useIncrementalMarkdown } from './useIncrementalMarkdown.ts'

const renderSpy = vi.fn((src: string) => `<p>${src}</p>`)
const previewSpy = vi.fn(() => ({ html: '<p>complete</p>', images: [] }))

vi.mock('./markdown.ts', () => ({
  renderMarkdown: (src: string) => renderSpy(src),
  renderPreviewMarkdown: () => previewSpy(),
}))

let activeScope: EffectScope | undefined

function setupIncremental(initial: { text: string; streaming: boolean; isDark?: boolean }) {
  const state = reactive({
    text: initial.text,
    streaming: initial.streaming,
    isDark: initial.isDark ?? false,
  })
  activeScope = effectScope()
  const segments = activeScope.run(() =>
    useIncrementalMarkdown(() => ({
      text: state.text,
      streaming: state.streaming,
      isDark: state.isDark,
    })),
  )!
  return { state, segments }
}

afterEach(() => {
  activeScope?.stop()
  activeScope = undefined
  renderSpy.mockReset()
  renderSpy.mockImplementation((src: string) => `<p>${src}</p>`)
})

describe('useIncrementalMarkdown', () => {
  it('preview after completion', async () => {
    const block: MarkdownBlockModel = {
      kind: 'markdown',
      key: 'a:0:0',
      messageId: 'a',
      partIndex: 0,
      streaming: true,
      stale: false,
      text: '![image][r]',
    }
    const session = { previewsEnabled: true, setPreviewImages: vi.fn(), markdownImageUrl: vi.fn() }
    const wrapper = mount(MarkdownBlock, {
      props: { block },
      global: { plugins: [createPinia()], provide: { [chatSessionKey as symbol]: session } },
    })
    await wrapper.setProps({ block: { ...block, streaming: false } })
    expect(previewSpy).not.toHaveBeenCalled()
    expect(session.markdownImageUrl).not.toHaveBeenCalled()
    const partText = `${block.text}\n\n[r]: file:///picture.png`
    await wrapper.setProps({ block: { ...block, streaming: false, previewReady: true, partText } })
    expect(previewSpy).toHaveBeenCalledOnce()
    expect(wrapper.text()).toBe('complete')
    wrapper.unmount()
  })

  it('committedRenderedOnce', async () => {
    const { state, segments } = setupIncremental({
      text: 'first paragraph\n\nsecond',
      streaming: true,
    })

    for (let i = 0; i < 20; i++) {
      state.text += ` word${i}`
      await nextTick()
    }

    const prefixCalls = renderSpy.mock.calls.filter(([src]) => src === 'first paragraph\n\n')
    expect(prefixCalls).toHaveLength(1)
    expect(segments.value).toHaveLength(2)
    expect(segments.value[0]?.html).toBe('<p>first paragraph\n\n</p>')
  })

  it('segmentElementIdentity', async () => {
    const makeBlock = (text: string, streaming = true): MarkdownBlockModel => ({
      kind: 'markdown',
      key: 'md-1',
      messageId: 'm-1',
      stale: false,
      streaming,
      text,
    })

    const wrapper = mount(MarkdownBlock, {
      props: { block: makeBlock('first paragraph\n\nsecond') },
      global: { plugins: [createPinia()] },
    })

    const initialSegments = wrapper.findAll('.prose-segment')
    expect(initialSegments).toHaveLength(2)
    const firstEl = initialSegments[0]!.element
    const firstHtml = firstEl.innerHTML

    await wrapper.setProps({ block: makeBlock('first paragraph\n\nsecond\n\nthird') })

    const nextSegments = wrapper.findAll('.prose-segment')
    expect(nextSegments).toHaveLength(3)
    expect(nextSegments[0]!.element).toBe(firstEl)
    expect(firstEl.innerHTML).toBe(firstHtml)

    wrapper.unmount()
  })

  it('endWithoutRefKeepsSegments', async () => {
    const { state, segments } = setupIncremental({
      text: 'first\n\nsecond',
      streaming: true,
    })

    expect(segments.value).toHaveLength(2)
    const firstKey = segments.value[0]!.key
    renderSpy.mockClear()

    state.streaming = false
    await nextTick()

    expect(segments.value).toHaveLength(2)
    expect(segments.value[0]!.key).toBe(firstKey)
    expect(segments.value[0]!.html).toBe('<p>first\n\n</p>')
    expect(segments.value[1]!.html).toBe('<p>second</p>')
    expect(renderSpy.mock.calls.some(([src]) => src === 'first\n\n')).toBe(false)
  })

  it('endWithRefMergesToSingle', async () => {
    const { state, segments } = setupIncremental({
      text: 'see [ref]\n\nnext',
      streaming: true,
    })
    expect(segments.value).toHaveLength(2)

    state.text = 'see [ref]\n\nnext\n\n[ref]: https://example.com'
    state.streaming = false
    await nextTick()

    expect(segments.value).toEqual([
      { key: 0, html: '<p>see [ref]\n\nnext\n\n[ref]: https://example.com</p>' },
    ])
  })

  it('themeRerendersCommitted', async () => {
    const { state, segments } = setupIncremental({
      text: 'one\n\ntwo',
      streaming: true,
    })
    await nextTick()
    state.text = 'one\n\ntwo\n\nthree'
    await nextTick()
    expect(segments.value).toHaveLength(3)
    const streamingKeys = segments.value.map((seg) => seg.key)

    renderSpy.mockClear()
    state.isDark = true
    await nextTick()

    expect(renderSpy).toHaveBeenCalledTimes(3)
    expect(segments.value.map((seg) => seg.key)).toEqual(streamingKeys)

    state.streaming = false
    await nextTick()
    const endedKeys = segments.value.map((seg) => seg.key)
    expect(endedKeys).toHaveLength(3)

    renderSpy.mockClear()
    state.isDark = false
    await nextTick()

    expect(renderSpy).toHaveBeenCalledTimes(3)
    expect(segments.value.map((seg) => seg.key)).toEqual(endedKeys)
  })

  it('nonAppendResets', async () => {
    const { state, segments } = setupIncremental({
      text: 'alpha\n\nbeta',
      streaming: true,
    })
    expect(segments.value).toHaveLength(2)

    state.text = 'gamma\n\ndelta'
    await nextTick()

    expect(segments.value).toHaveLength(2)
    expect(segments.value[0]!.html).toBe('<p>gamma\n\n</p>')
    expect(segments.value[1]!.html).toBe('<p>delta</p>')

    state.text = 'omega'
    state.streaming = false
    await nextTick()

    expect(segments.value).toEqual([{ key: 0, html: '<p>omega</p>' }])
  })

  it('noEmptyTailSegment', async () => {
    const { state, segments } = setupIncremental({
      text: '   \n\n',
      streaming: true,
    })
    expect(segments.value).toEqual([])

    renderSpy.mockImplementationOnce(() => '')
    state.text = '   \n\nfirst'
    await nextTick()
    expect(segments.value).toHaveLength(1)
    expect(segments.value[0]!.html).toBe('<p>first</p>')

    renderSpy.mockImplementationOnce(() => '<p>first\n\n</p>').mockImplementationOnce(() => '   ')
    state.text = '   \n\nfirst\n\nsecond'
    await nextTick()
    expect(segments.value).toHaveLength(1)
    expect(segments.value[0]!.html).toBe('<p>first\n\n</p>')

    state.text = '   \n\n'
    state.streaming = false
    await nextTick()
    expect(segments.value).toEqual([])
  })

  it('tailCharsAfterStreamEndStayInSameSegment', async () => {
    const { state, segments } = setupIncremental({
      text: '- item 1\n- item 2\n\n并重跑 Flyway 双跑和全',
      streaming: true,
    })

    expect(segments.value).toHaveLength(2)
    const listKey = segments.value[0]!.key
    const tailKey = segments.value[1]!.key

    state.streaming = false
    await nextTick()
    expect(segments.value).toHaveLength(2)
    expect(segments.value[0]!.key).toBe(listKey)
    expect(segments.value[1]!.key).toBe(tailKey)

    for (const ch of ['量', '单', '测', '。']) {
      state.text += ch
      await nextTick()
      expect(segments.value).toHaveLength(2)
      expect(segments.value[0]!.key).toBe(listKey)
      expect(segments.value[1]!.key).toBe(tailKey)
    }
    expect(segments.value[1]!.html).toBe('<p>并重跑 Flyway 双跑和全量单测。</p>')

    state.text += '\n\n后续段落'
    await nextTick()
    expect(segments.value).toHaveLength(3)
    expect(segments.value[0]!.key).toBe(listKey)
    expect(segments.value[1]!.key).toBe(tailKey)
    expect(segments.value[1]!.html).toBe('<p>并重跑 Flyway 双跑和全量单测。\n\n</p>')
    expect(segments.value[2]!.key).not.toBe(tailKey)
    expect(segments.value[2]!.html).toBe('<p>后续段落</p>')
    const listRenderCalls = renderSpy.mock.calls.filter(([src]) => src === '- item 1\n- item 2\n\n')
    expect(listRenderCalls).toHaveLength(1)
  })
})
