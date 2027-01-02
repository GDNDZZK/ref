import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { highlight, MAX_CHARS, type Highlighted } from '../../highlight/highlighter.ts'
import ConfigJsonEditor from './ConfigJsonEditor.vue'

vi.mock('../../highlight/highlighter.ts', () => ({ MAX_CHARS: 200_000, highlight: vi.fn() }))

function tokenResult(text: string): Highlighted {
  return {
    text,
    tokens: [{ content: text, style: { '--shiki-light': '#0057ae', '--shiki-dark': '#2980b9' } }],
  }
}

describe('ConfigJsonEditor', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.mocked(highlight).mockReset()
  })

  afterEach(() => {
    document.body.innerHTML = ''
    vi.useRealTimers()
  })

  it('keeps one textarea with focus/selection, defers initial highlight, and escapes HTML', async () => {
    const initial = '{\n  "html": "<b>test</b>"\n}'
    vi.mocked(highlight).mockResolvedValueOnce(tokenResult(initial))

    const wrapper = mount(ConfigJsonEditor, {
      attachTo: document.body,
      props: { modelValue: initial, label: 'JSON' },
    })
    await nextTick()

    const textarea = wrapper.get('textarea').element as HTMLTextAreaElement
    expect(textarea.value).toBe(initial)
    expect(textarea.getAttribute('aria-label')).toBe('JSON')
    expect(textarea.getAttribute('spellcheck')).toBe('false')
    expect(textarea.getAttribute('wrap')).toBe('off')
    expect(textarea.classList.contains('overlay-scroll-host')).toBe(true)
    expect(wrapper.emitted('update:modelValue')).toBeUndefined()

    // Initial highlight is deferred to a macrotask so synchronous display never waits on Shiki.
    expect(highlight).not.toHaveBeenCalled()
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')

    textarea.focus()
    textarea.setSelectionRange(4, 10)

    await vi.advanceTimersByTimeAsync(0)
    await flushPromises()

    expect(highlight).toHaveBeenCalledExactlyOnceWith(initial, 'jsonc')
    expect(wrapper.get('textarea').element).toBe(textarea)
    expect(document.activeElement).toBe(textarea)
    expect([textarea.selectionStart, textarea.selectionEnd]).toEqual([4, 10])
    expect(wrapper.get('.json-editor').classes()).toContain('highlighted')
    expect(wrapper.get('.highlight-layer').attributes('aria-hidden')).toBe('true')
    expect(wrapper.find('.highlight-layer b').exists()).toBe(false)
    const initialTokens = wrapper.findAll('.highlight-layer .token').map((el) => el.text())
    expect(initialTokens.join('')).toBe(initial)
    expect(wrapper.find('.trailing-newline').exists()).toBe(false)
    expect(wrapper.emitted('update:modelValue')).toBeUndefined()

    // Theme switches reuse dual-theme CSS variables without remounting the textarea.
    document.documentElement.dataset.theme = 'dark'
    await nextTick()
    expect(wrapper.get('textarea').element).toBe(textarea)
    expect(document.activeElement).toBe(textarea)
    expect([textarea.selectionStart, textarea.selectionEnd]).toEqual([4, 10])
    delete document.documentElement.dataset.theme
    wrapper.unmount()
  })

  it('emits only on user input, debounces highlighting, and tracks trailing newline', async () => {
    const first = '{\n  "a": 1\n}'
    const second = '{\n  "a": 2\n}\n'
    vi.mocked(highlight).mockImplementation(async (text) => tokenResult(text))

    const wrapper = mount(ConfigJsonEditor, {
      attachTo: document.body,
      props: { modelValue: first, label: 'JSON' },
    })
    await vi.advanceTimersByTimeAsync(0)
    await flushPromises()
    expect(highlight).toHaveBeenCalledTimes(1)

    // Programmatic prop update must never emit update:modelValue.
    await wrapper.setProps({ modelValue: second })
    expect(wrapper.emitted('update:modelValue')).toBeUndefined()
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')

    // Debounced by ~120ms on subsequent updates.
    await vi.advanceTimersByTimeAsync(80)
    expect(highlight).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(40)
    await flushPromises()
    expect(highlight).toHaveBeenCalledTimes(2)
    expect(highlight).toHaveBeenLastCalledWith(second, 'jsonc')
    expect(wrapper.get('.json-editor').classes()).toContain('highlighted')
    expect(wrapper.find('.trailing-newline').exists()).toBe(true)

    // User input emits update:modelValue.
    const edited = '{\n  "a": 3\n}\n'
    await wrapper.get('textarea').setValue(edited)
    expect(wrapper.emitted('update:modelValue')).toEqual([[edited]])
    wrapper.unmount()
  })

  it('ignores out-of-order, mismatched, rejected, and post-switch highlight results', async () => {
    const resolvers: ((value: Highlighted) => void)[] = []
    vi.mocked(highlight).mockImplementation(
      () => new Promise<Highlighted>((resolve) => resolvers.push(resolve)),
    )

    const wrapper = mount(ConfigJsonEditor, {
      props: { modelValue: '{"file":1}', label: 'JSON' },
    })
    await vi.advanceTimersByTimeAsync(0)
    expect(resolvers).toHaveLength(1)

    // Switch to another document while the first highlight is in flight.
    await wrapper.setProps({ modelValue: '{"file":2}' })
    await vi.advanceTimersByTimeAsync(120)
    expect(resolvers).toHaveLength(2)

    // First (stale) highlight resolves first -> ignored.
    resolvers[0]!(tokenResult('{"file":1}'))
    await flushPromises()
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')

    // Second (current) highlight resolves -> applied.
    resolvers[1]!(tokenResult('{"file":2}'))
    await flushPromises()
    expect(wrapper.get('.json-editor').classes()).toContain('highlighted')
    const updatedTokens = wrapper.findAll('.highlight-layer .token').map((el) => el.text())
    expect(updatedTokens.join('')).toBe('{"file":2}')

    // Mismatched token concatenation falls back to native textarea text.
    vi.mocked(highlight).mockResolvedValueOnce({ text: '{"file":3}', tokens: [] })
    await wrapper.setProps({ modelValue: '{"file":3}' })
    await vi.advanceTimersByTimeAsync(120)
    await flushPromises()
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')

    // Mismatched result.text falls back to native textarea text.
    vi.mocked(highlight).mockResolvedValueOnce(tokenResult('{"file":999}'))
    await wrapper.setProps({ modelValue: '{"file":4}' })
    await vi.advanceTimersByTimeAsync(120)
    await flushPromises()
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')

    // Rejected highlight falls back to native textarea text without breaking editing.
    vi.mocked(highlight).mockRejectedValueOnce(new Error('shiki failed'))
    await wrapper.setProps({ modelValue: '{"file":5}' })
    await vi.advanceTimersByTimeAsync(120)
    await flushPromises()
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')
    expect((wrapper.get('textarea').element as HTMLTextAreaElement).value).toBe('{"file":5}')
    wrapper.unmount()
  })

  it('handles IME composition, scroll sync, and skips highlight above MAX_CHARS', async () => {
    const initial = '{\n  "long": "value"\n}\n'
    vi.mocked(highlight).mockImplementation(async (text) => tokenResult(text))

    const wrapper = mount(ConfigJsonEditor, {
      attachTo: document.body,
      props: { modelValue: initial, label: 'JSON' },
    })
    await vi.advanceTimersByTimeAsync(0)
    await flushPromises()
    expect(wrapper.get('.json-editor').classes()).toContain('highlighted')

    // Scroll offsets stay synchronized between textarea and decorative token layer.
    const textarea = wrapper.get('textarea').element as HTMLTextAreaElement
    const layer = wrapper.get('.highlight-layer').element as HTMLElement
    textarea.scrollTop = 96
    textarea.scrollLeft = 42
    await wrapper.get('textarea').trigger('scroll')
    expect(layer.scrollTop).toBe(96)
    expect(layer.scrollLeft).toBe(42)

    // IME composition reveals native textarea text immediately and restores highlight on end.
    await wrapper.get('textarea').trigger('compositionstart')
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')
    await wrapper.get('textarea').trigger('compositionend')
    expect(wrapper.get('.json-editor').classes()).toContain('highlighted')

    // Over MAX_CHARS skips highlighter and stays native plain text.
    const callsBefore = vi.mocked(highlight).mock.calls.length
    const huge = `{"x":"${'a'.repeat(MAX_CHARS)}"}`
    await wrapper.setProps({ modelValue: huge })
    await vi.advanceTimersByTimeAsync(200)
    await flushPromises()
    expect(vi.mocked(highlight)).toHaveBeenCalledTimes(callsBefore)
    expect(wrapper.get('.json-editor').classes()).not.toContain('highlighted')
    expect(textarea.value).toBe(huge)
    wrapper.unmount()
  })

  it('cancels pending highlight timer and ignores late resolution after unmount', async () => {
    let finish!: (value: Highlighted) => void
    vi.mocked(highlight).mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    const wrapper = mount(ConfigJsonEditor, { props: { modelValue: '{"a":1}', label: 'JSON' } })
    await vi.advanceTimersByTimeAsync(0)
    expect(highlight).toHaveBeenCalledTimes(1)
    wrapper.unmount()
    finish(tokenResult('{"a":1}'))
    await flushPromises()

    vi.mocked(highlight).mockClear()
    const second = mount(ConfigJsonEditor, { props: { modelValue: '{"b":2}', label: 'JSON' } })
    second.unmount()
    await vi.advanceTimersByTimeAsync(200)
    expect(highlight).not.toHaveBeenCalled()
  })
})
