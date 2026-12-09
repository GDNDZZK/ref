import { mount, type VueWrapper } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, nextTick, ref } from 'vue'
import ScrollTrack from './ScrollTrack.vue'

interface ResizeEntryStub {
  target: Element
}

class MockResizeObserver {
  static instances: MockResizeObserver[] = []
  readonly targets = new Set<Element>()
  private readonly callback: (entries: ResizeEntryStub[]) => void

  constructor(callback: (entries: ResizeEntryStub[]) => void) {
    this.callback = callback
    MockResizeObserver.instances.push(this)
  }

  observe(target: Element): void {
    this.targets.add(target)
  }

  disconnect(): void {
    this.targets.clear()
  }

  trigger(targets: Element[]): void {
    const observed = targets.filter((target) => this.targets.has(target))
    if (observed.length > 0) this.callback(observed.map((target) => ({ target })))
  }
}

class MockMutationObserver {
  static instances: MockMutationObserver[] = []
  target: Node | undefined
  options: MutationObserverInit | undefined
  disconnected = false
  private readonly callback: MutationCallback

  constructor(callback: MutationCallback) {
    this.callback = callback
    MockMutationObserver.instances.push(this)
  }

  observe(target: Node, options?: MutationObserverInit): void {
    this.target = target
    this.options = options
    this.disconnected = false
  }

  disconnect(): void {
    this.disconnected = true
  }

  trigger(): void {
    if (!this.disconnected) this.callback([], this as unknown as MutationObserver)
  }
}

function makeScrollHost(options: { clientHeight: number; scrollHeight: number; scrollTop?: number }) {
  const host = document.createElement('div')
  const child = document.createElement('div')
  host.appendChild(child)
  document.body.appendChild(host)

  let clientHeight = options.clientHeight
  let scrollHeight = options.scrollHeight
  let scrollTop = options.scrollTop ?? 0

  Object.defineProperty(host, 'clientHeight', {
    configurable: true,
    get: () => clientHeight,
  })
  Object.defineProperty(host, 'scrollHeight', {
    configurable: true,
    get: () => scrollHeight,
  })
  Object.defineProperty(host, 'scrollTop', {
    configurable: true,
    get: () => scrollTop,
    set: (value: number) => {
      scrollTop = value
    },
  })

  return {
    host,
    child,
    setMetrics(next: { clientHeight?: number; scrollHeight?: number; scrollTop?: number }) {
      if (next.clientHeight !== undefined) clientHeight = next.clientHeight
      if (next.scrollHeight !== undefined) scrollHeight = next.scrollHeight
      if (next.scrollTop !== undefined) scrollTop = next.scrollTop
    },
    getScrollTop: () => scrollTop,
  }
}

function stubTrackBox(trackEl: HTMLElement, height: number, top = 0): void {
  Object.defineProperty(trackEl, 'clientHeight', { configurable: true, get: () => height })
  vi.spyOn(trackEl, 'getBoundingClientRect').mockReturnValue({
    top,
    bottom: top + height,
    height,
    left: 0,
    right: 28,
    width: 28,
    x: 0,
    y: top,
    toJSON: () => ({}),
  })
}

const originalResizeObserver = globalThis.ResizeObserver
const originalMutationObserver = globalThis.MutationObserver
const mounted: VueWrapper[] = []

beforeEach(() => {
  MockResizeObserver.instances = []
  MockMutationObserver.instances = []
  globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver
  globalThis.MutationObserver = MockMutationObserver as unknown as typeof MutationObserver
})

afterEach(() => {
  mounted.splice(0).forEach((wrapper) => wrapper.unmount())
  document.body.innerHTML = ''
  globalThis.ResizeObserver = originalResizeObserver
  globalThis.MutationObserver = originalMutationObserver
  vi.useRealTimers()
  vi.restoreAllMocks()
})

describe('ScrollTrack', () => {
  it('attaches overlay-scroll-host and activates track only when content overflows', async () => {
    const { host, setMetrics } = makeScrollHost({ clientHeight: 200, scrollHeight: 200 })
    const wrapper = mount(ScrollTrack, { props: { target: host } })
    mounted.push(wrapper)
    await nextTick()

    expect(host.classList.contains('overlay-scroll-host')).toBe(true)
    expect(host.classList.contains('overlay-scroll-active')).toBe(false)
    expect(wrapper.find('.scroll-track').exists()).toBe(false)

    setMetrics({ scrollHeight: 800 })
    MockResizeObserver.instances[0]!.trigger([host])
    await nextTick()

    expect(host.classList.contains('overlay-scroll-active')).toBe(true)
    const track = wrapper.get('.scroll-track')
    const thumb = wrapper.get('.scroll-thumb').element as HTMLElement
    // 200 / 800 * 200 = 50px
    expect(thumb.style.height).toBe('50px')
    expect(thumb.style.transform).toBe('translateY(0px)')
    expect(track.classes()).not.toContain('scrolling')
  })

  it('updates thumb position and scrolling class on passive target scroll', async () => {
    vi.useFakeTimers()
    const { host, setMetrics } = makeScrollHost({ clientHeight: 200, scrollHeight: 1000, scrollTop: 0 })
    const wrapper = mount(ScrollTrack, { props: { target: host } })
    mounted.push(wrapper)
    await nextTick()

    // 200 / 1000 * 200 = 40px -> maxTop = 160px; maxScroll = 800
    setMetrics({ scrollTop: 400 })
    host.dispatchEvent(new Event('scroll'))
    await nextTick()

    const track = wrapper.get('.scroll-track')
    const thumb = wrapper.get('.scroll-thumb').element as HTMLElement
    expect(track.classes()).toContain('scrolling')
    expect(thumb.style.height).toBe('40px')
    expect(thumb.style.transform).toBe('translateY(80px)')

    vi.advanceTimersByTime(800)
    await nextTick()
    expect(track.classes()).not.toContain('scrolling')
  })

  it('enforces minimum 32px thumb height and supports dragging the thumb with grab offset', async () => {
    const { host, getScrollTop } = makeScrollHost({ clientHeight: 200, scrollHeight: 4000, scrollTop: 0 })
    const wrapper = mount(ScrollTrack, { props: { target: host } })
    mounted.push(wrapper)
    await nextTick()

    const trackEl = wrapper.get('.scroll-track').element as HTMLElement
    const thumbEl = wrapper.get('.scroll-thumb').element as HTMLElement
    stubTrackBox(trackEl, 200)
    const setCapture = vi.fn()
    const hasCapture = vi.fn(() => true)
    const releaseCapture = vi.fn()
    trackEl.setPointerCapture = setCapture
    trackEl.hasPointerCapture = hasCapture
    trackEl.releasePointerCapture = releaseCapture

    // 200 / 4000 * 200 = 10px -> clamped to 32px.
    expect(thumbEl.style.height).toBe('32px')

    // Grab inside thumb at clientY = 16 (thumb is 0..32px) -> scrollTop must stay 0 on pointerdown.
    thumbEl.dispatchEvent(
      new PointerEvent('pointerdown', { button: 0, pointerId: 3, clientY: 16, bubbles: true }),
    )
    await nextTick()
    expect(setCapture).toHaveBeenCalledWith(3)
    expect(wrapper.get('.scroll-track').classes()).toContain('dragging')
    expect(getScrollTop()).toBe(0)

    // Move down by 84px -> thumbTop = 84px, maxTop = 168px -> 50% of maxScroll (3800) = 1900.
    trackEl.dispatchEvent(new PointerEvent('pointermove', { pointerId: 3, clientY: 100 }))
    await nextTick()
    expect(getScrollTop()).toBe(1900)
    expect(thumbEl.style.transform).toBe('translateY(84px)')

    trackEl.dispatchEvent(new PointerEvent('pointerup', { pointerId: 3, clientY: 100 }))
    await nextTick()
    expect(releaseCapture).toHaveBeenCalledWith(3)
    expect(wrapper.get('.scroll-track').classes()).not.toContain('dragging')
  })

  it('jumps proportionally when clicking outside thumb and cancels on lostpointercapture', async () => {
    const { host, getScrollTop } = makeScrollHost({ clientHeight: 200, scrollHeight: 1000, scrollTop: 0 })
    const wrapper = mount(ScrollTrack, { props: { target: host } })
    mounted.push(wrapper)
    await nextTick()

    const trackEl = wrapper.get('.scroll-track').element as HTMLElement
    stubTrackBox(trackEl, 200)

    // Thumb is 40px (0..40). Clicking track at clientY = 100 centers thumb at 100 -> thumbTop = 80 (50% of 160).
    trackEl.dispatchEvent(new PointerEvent('pointerdown', { button: 0, pointerId: 5, clientY: 100 }))
    await nextTick()
    expect(getScrollTop()).toBe(400)
    expect(wrapper.get('.scroll-track').classes()).toContain('dragging')

    // Unrelated pointerId does not clear drag.
    trackEl.dispatchEvent(new PointerEvent('lostpointercapture', { pointerId: 99 }))
    await nextTick()
    expect(wrapper.get('.scroll-track').classes()).toContain('dragging')

    // Matching pointerId clears drag.
    trackEl.dispatchEvent(new PointerEvent('lostpointercapture', { pointerId: 5 }))
    await nextTick()
    expect(wrapper.get('.scroll-track').classes()).not.toContain('dragging')
  })

  it('observes target, firstElementChild, trackEl, and updates on MutationObserver replacement', async () => {
    const { host, child, setMetrics } = makeScrollHost({ clientHeight: 200, scrollHeight: 600 })
    const wrapper = mount(ScrollTrack, { props: { target: host } })
    mounted.push(wrapper)
    await nextTick()

    const resizeObs = MockResizeObserver.instances[0]!
    const mutationObs = MockMutationObserver.instances[0]!
    const trackEl = wrapper.get('.scroll-track').element as HTMLElement

    expect(resizeObs.targets.has(host)).toBe(true)
    expect(resizeObs.targets.has(child)).toBe(true)
    expect(resizeObs.targets.has(trackEl)).toBe(true)
    expect(mutationObs.options).toEqual({ childList: true, subtree: true })

    // Replace firstElementChild and trigger MutationObserver.
    const nextChild = document.createElement('div')
    host.replaceChildren(nextChild)
    setMetrics({ scrollHeight: 1200 })
    mutationObs.trigger()
    await nextTick()

    expect(resizeObs.targets.has(nextChild)).toBe(true)
    expect(resizeObs.targets.has(child)).toBe(false)
    expect(wrapper.get('.scroll-thumb').element.getAttribute('style')).toContain('height: 33px')
  })

  it('cleans up classes, listeners, and observers on target swap and unmount', async () => {
    const first = makeScrollHost({ clientHeight: 200, scrollHeight: 600 })
    const second = makeScrollHost({ clientHeight: 200, scrollHeight: 200 })
    const targetRef = ref<HTMLElement | null>(first.host)

    const Host = defineComponent({
      components: { ScrollTrack },
      setup: () => ({ targetRef }),
      template: '<ScrollTrack :target="targetRef" />',
    })

    const wrapper = mount(Host)
    mounted.push(wrapper)
    await nextTick()

    expect(first.host.classList.contains('overlay-scroll-host')).toBe(true)
    expect(first.host.classList.contains('overlay-scroll-active')).toBe(true)
    const firstMutation = MockMutationObserver.instances[0]!

    targetRef.value = second.host
    await nextTick()

    expect(first.host.classList.contains('overlay-scroll-host')).toBe(false)
    expect(first.host.classList.contains('overlay-scroll-active')).toBe(false)
    expect(firstMutation.disconnected).toBe(true)
    expect(second.host.classList.contains('overlay-scroll-host')).toBe(true)
    expect(second.host.classList.contains('overlay-scroll-active')).toBe(false)

    const secondMutation = MockMutationObserver.instances[1]!
    wrapper.unmount()
    expect(second.host.classList.contains('overlay-scroll-host')).toBe(false)
    expect(secondMutation.disconnected).toBe(true)
  })
})
