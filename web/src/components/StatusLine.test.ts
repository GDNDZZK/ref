import { mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { describe, expect, it, vi } from 'vitest'
import { nextTick, shallowReactive } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import type { Activity, ChatSession } from '../model/chatSession.ts'
import type { ContextUsage } from '../proto/generated'
import { useNoticesStore } from '../stores/notices.ts'
import { useConnectionStore } from '../stores/connection.ts'
import StatusLine from './StatusLine.vue'
import statusLineSource from './StatusLine.vue?raw'
import statusTodoSource from './StatusTodo.vue?raw'

function mountStatusLine(options: {
  activity: Activity
  error?: string
  context?: ContextUsage
  retryNow?: () => Promise<boolean>
  totalMessages?: number
  loadedEnd?: number
  currentSeq?: number
}) {
  const retryNow = options.retryNow ?? vi.fn().mockResolvedValue(true)
  const session = shallowReactive({
    id: 's1',
    activity: options.activity,
    retry:
      options.activity === 'retrying'
        ? { attempt: 2, at: Date.now() + 5000, error: options.error ?? '' }
        : undefined,
    busySince: undefined,
    context: options.context,
    info: undefined,
    totalMessages: options.totalMessages ?? 0,
    loadedEnd: options.loadedEnd ?? 0,
    retryNow,
  })
  const pinia = createPinia()
  const wrapper = mount(StatusLine, {
    attachTo: document.body,
    props: { session: session as unknown as ChatSession, currentSeq: options.currentSeq },
    global: {
      plugins: [pinia, createAppI18n(['en'])],
      stubs: { StatusTodo: true },
    },
  })
  return { wrapper, session, retryNow, pinia }
}

describe('StatusLine', () => {
  it('sets the raw multiline retry error as title on the retrying warning label', () => {
    const rawError = 'upstream 502 Bad Gateway:\n  rate limit exceeded   on endpoint /v1/messages'
    const { wrapper } = mountStatusLine({ activity: 'retrying', error: rawError })

    const label = wrapper.get('.label.warning')
    expect(label.attributes('title')).toBe(rawError)
    expect(label.text()).toContain('upstream 502 Bad Gateway: rate limit exceeded on endpoint /v1/messages')
    wrapper.unmount()
  })

  it('omits title when retry error is empty or when activity is not retrying', async () => {
    const { wrapper, session } = mountStatusLine({ activity: 'retrying', error: '' })
    expect(wrapper.get('.label.warning').attributes('title')).toBeUndefined()

    session.activity = 'waiting_permission'
    session.retry = undefined
    await nextTick()
    expect(wrapper.get('.label.warning').attributes('title')).toBeUndefined()

    session.activity = 'waiting_question'
    await nextTick()
    expect(wrapper.get('.label.warning').attributes('title')).toBeUndefined()

    session.activity = 'thinking'
    await nextTick()
    expect(wrapper.get('.label').attributes('title')).toBeUndefined()

    wrapper.unmount()
  })

  it('renders recommend and auto threshold ticks at proportional positions', async () => {
    const { wrapper, session } = mountStatusLine({
      activity: 'idle',
      context: { used: 50_000, max: 200_000, recommend: 120_000, auto: 180_000 },
    })

    expect(wrapper.get('.bar .track .fill').attributes('style')).toContain('width: 25%')
    const recommend = wrapper.get('.bar .tick.recommend')
    const auto = wrapper.get('.bar .tick.auto')
    expect(recommend.attributes('style')).toContain('left: 60%')
    expect(auto.attributes('style')).toContain('left: 90%')
    expect(recommend.attributes('aria-hidden')).toBe('true')
    expect(auto.attributes('aria-hidden')).toBe('true')

    session.context = { used: 190_000, max: 200_000, recommend: 100_000, auto: 160_000 }
    await nextTick()
    expect(wrapper.get('.context').classes()).toContain('danger')
    expect(wrapper.get('.bar .tick.recommend').attributes('style')).toContain('left: 50%')
    expect(wrapper.get('.bar .tick.auto').attributes('style')).toContain('left: 80%')
    wrapper.unmount()
  })

  it('omits threshold ticks when values are zero or >= max and hides bar when max <= 0', async () => {
    const { wrapper, session } = mountStatusLine({
      activity: 'idle',
      context: { used: 10_000, max: 100_000, recommend: 0, auto: 100_000 },
    })
    expect(wrapper.find('.tick.recommend').exists()).toBe(false)
    expect(wrapper.find('.tick.auto').exists()).toBe(false)

    session.context = { used: 10_000, max: 100_000, recommend: 75_000, auto: 120_000 }
    await nextTick()
    expect(wrapper.get('.tick.recommend').attributes('style')).toContain('left: 75%')
    expect(wrapper.find('.tick.auto').exists()).toBe(false)

    session.context = { used: 0, max: 0, recommend: 50, auto: 80 }
    await nextTick()
    expect(wrapper.find('.context').exists()).toBe(false)
    wrapper.unmount()
  })

  it('renders a clickable retry button when retrying and triggers session.retryNow', async () => {
    const retryNow = vi.fn().mockResolvedValue(true)
    const { wrapper, session } = mountStatusLine({ activity: 'retrying', error: 'rate limit', retryNow })

    const btn = wrapper.get('button.retry-button')
    expect(btn.attributes('title')).toBe('Click to retry now')
    expect(btn.attributes('aria-label')).toBe('Click to retry now')
    await btn.trigger('click')
    expect(retryNow).toHaveBeenCalledTimes(1)

    session.activity = 'thinking'
    session.retry = undefined
    await nextTick()
    expect(wrapper.find('button.retry-button').exists()).toBe(false)
    wrapper.unmount()
  })

  it('pushes an error notice when immediate retry fails', async () => {
    const retryNow = vi.fn().mockRejectedValue(new Error('retry failed'))
    const { wrapper, pinia } = mountStatusLine({ activity: 'retrying', retryNow })

    await wrapper.get('button.retry-button').trigger('click')
    await nextTick()
    await nextTick()
    expect(useNoticesStore(pinia).notices.map((n) => n.text)).toEqual(['retry failed'])
    wrapper.unmount()
  })

  it('enables horizontal scroll without shrinking or truncating status labels', () => {
    expect(statusLineSource).toMatch(/\.statusline\s*\{[^}]*overflow-x:\s*auto;[^}]*overflow-y:\s*hidden;/s)
    expect(statusLineSource).toMatch(/\.left\s*\{[^}]*flex:\s*1 0 auto;[^}]*white-space:\s*nowrap;/s)
    expect(statusLineSource).toMatch(/\.label\s*\{[^}]*flex:\s*none;[^}]*white-space:\s*nowrap;/s)
    expect(statusLineSource).not.toMatch(/\.label\s*\{[^}]*text-overflow:\s*ellipsis;/s)
    expect(statusTodoSource).toMatch(/\.todo\s*\{[^}]*flex:\s*none;/s)
  })

  it('maps vertical wheel to horizontal scroll only when overflowing', () => {
    const { wrapper } = mountStatusLine({ activity: 'thinking' })
    const el = wrapper.get('.statusline').element as HTMLElement
    let scrollWidth = 420
    const clientWidth = 200
    let scrollLeft = 10
    Object.defineProperty(el, 'scrollWidth', { configurable: true, get: () => scrollWidth })
    Object.defineProperty(el, 'clientWidth', { configurable: true, get: () => clientWidth })
    Object.defineProperty(el, 'scrollLeft', {
      configurable: true,
      get: () => scrollLeft,
      set: (value: number) => {
        scrollLeft = value
      },
    })

    const verticalWheel = new WheelEvent('wheel', { deltaX: 0, deltaY: 40, bubbles: true, cancelable: true })
    el.dispatchEvent(verticalWheel)
    expect(verticalWheel.defaultPrevented).toBe(true)
    expect(scrollLeft).toBe(50)

    const horizontalWheel = new WheelEvent('wheel', {
      deltaX: 25,
      deltaY: 0,
      bubbles: true,
      cancelable: true,
    })
    el.dispatchEvent(horizontalWheel)
    expect(horizontalWheel.defaultPrevented).toBe(false)
    expect(scrollLeft).toBe(50)

    scrollWidth = 200
    const nonOverflowWheel = new WheelEvent('wheel', {
      deltaX: 0,
      deltaY: 40,
      bubbles: true,
      cancelable: true,
    })
    el.dispatchEvent(nonOverflowWheel)
    expect(nonOverflowWheel.defaultPrevented).toBe(false)
    expect(scrollLeft).toBe(50)

    wrapper.unmount()
  })

  it('places message position between StatusTodo and context and supports popover jump', async () => {
    const { wrapper } = mountStatusLine({
      activity: 'idle',
      context: { used: 1000, max: 10000, recommend: 6000, auto: 9000 },
      totalMessages: 120,
      loadedEnd: 120,
      currentSeq: 42,
    })

    const posBtn = wrapper.get('.message-pos-button')
    expect(posBtn.text()).toBe('42 / 120')
    // Verify .context remains the rightmost child of .statusline.
    const children = Array.from(wrapper.get('.statusline').element.children)
    expect(children.at(-1)?.classList.contains('context')).toBe(true)
    expect(children.at(-2)?.classList.contains('message-pos')).toBe(true)

    await posBtn.trigger('click')
    await nextTick()
    const input = document.body.querySelector('.pos-popover input.stepper-input') as HTMLInputElement
    expect(input).not.toBeNull()
    expect(document.activeElement).toBe(input)
    expect(input.value).toBe('42')

    const stepBtns = document.body.querySelectorAll<HTMLButtonElement>('.pos-popover .stepper-btn')
    expect(stepBtns).toHaveLength(2)
    const [decBtn, incBtn] = [stepBtns[0]!, stepBtns[1]!]
    expect(decBtn.disabled).toBe(false)
    expect(incBtn.disabled).toBe(false)

    // Clicking - / + updates draft immediately without closing popover.
    decBtn.click()
    await nextTick()
    expect(input.value).toBe('41')
    expect(document.body.querySelector('.pos-popover')).not.toBeNull()
    incBtn.click()
    incBtn.click()
    await nextTick()
    expect(input.value).toBe('43')
    expect(document.body.querySelector('.pos-popover')).not.toBeNull()

    // ArrowUp / ArrowDown step by 1 within 1..totalMessages and disable buttons at bounds.
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }))
    await nextTick()
    expect(input.value).toBe('44')
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }))
    await nextTick()
    expect(input.value).toBe('43')

    input.value = '1'
    input.dispatchEvent(new Event('input'))
    await nextTick()
    expect(decBtn.disabled).toBe(true)
    expect(incBtn.disabled).toBe(false)

    input.value = '120'
    input.dispatchEvent(new Event('input'))
    await nextTick()
    expect(decBtn.disabled).toBe(false)
    expect(incBtn.disabled).toBe(true)

    // Go button submits jump and closes popover.
    input.value = '88'
    input.dispatchEvent(new Event('input'))
    await nextTick()
    const goBtn = document.body.querySelector('.pos-popover button.go-btn') as HTMLButtonElement
    expect(goBtn.textContent?.trim()).toBe('Go')
    goBtn.click()
    await nextTick()
    expect(wrapper.emitted('jumpToSeq')).toEqual([[88]])
    expect(document.body.querySelector('.pos-popover')).toBeNull()

    // Open again: Enter submits, Top / Bottom quick buttons jump to 1 / totalMessages, Esc closes.
    await posBtn.trigger('click')
    await nextTick()
    const enterInput = document.body.querySelector('.pos-popover input.stepper-input') as HTMLInputElement
    enterInput.value = '15'
    enterInput.dispatchEvent(new Event('input'))
    enterInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
    await nextTick()
    expect(wrapper.emitted('jumpToSeq')).toEqual([[88], [15]])

    await posBtn.trigger('click')
    await nextTick()
    const quickBtns = document.body.querySelectorAll<HTMLButtonElement>('.pos-popover .quick-btn')
    expect(Array.from(quickBtns).map((btn) => btn.textContent?.trim())).toEqual(['Top', 'Bottom'])
    quickBtns[0]!.click()
    await nextTick()
    expect(wrapper.emitted('jumpToSeq')).toEqual([[88], [15], [1]])

    await posBtn.trigger('click')
    await nextTick()
    const quickBtnsLast = document.body.querySelectorAll<HTMLButtonElement>('.pos-popover .quick-btn')
    quickBtnsLast[1]!.click()
    await nextTick()
    expect(wrapper.emitted('jumpToSeq')).toEqual([[88], [15], [1], [120]])

    await posBtn.trigger('click')
    await nextTick()
    const esc = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
    window.dispatchEvent(esc)
    await nextTick()
    expect(esc.defaultPrevented).toBe(true)
    expect(document.body.querySelector('.pos-popover')).toBeNull()

    wrapper.unmount()
  })

  it('disables the retry button and ignores clicks in readonly mode', async () => {
    const { wrapper, retryNow, pinia } = mountStatusLine({ activity: 'retrying', error: 'rate limit' })
    useConnectionStore(pinia).hello = { server_version: '0.2.8', cwd: '', readonly: true }
    await nextTick()
    const btn = wrapper.get('.retry-button')
    expect((btn.element as HTMLButtonElement).disabled).toBe(true)
    await btn.trigger('click')
    expect(retryNow).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})
