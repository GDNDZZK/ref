import { mount, type VueWrapper } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import BlockFrame from './BlockFrame.vue'

interface ResizeEntryStub {
  target: Element
  borderBoxSize: Array<{ blockSize: number; inlineSize: number }>
}

class MockResizeObserver {
  static instances: MockResizeObserver[] = []
  private readonly callback: (entries: ResizeEntryStub[]) => void
  readonly targets = new Set<Element>()
  disconnected = false

  constructor(callback: (entries: ResizeEntryStub[]) => void) {
    this.callback = callback
    MockResizeObserver.instances.push(this)
  }

  observe(target: Element): void {
    this.disconnected = false
    this.targets.add(target)
  }

  disconnect(): void {
    this.disconnected = true
    this.targets.clear()
  }

  emit(target: Element, blockSize: number): void {
    if (!this.targets.has(target)) return
    this.callback([{ target, borderBoxSize: [{ blockSize, inlineSize: 600 }] }])
  }
}

function createFrameDriver() {
  const frames = new Map<number, FrameRequestCallback>()
  let serial = 0
  let now = 100
  const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {
    frames.set(++serial, callback)
    return serial
  })
  const cancelSpy = vi.spyOn(window, 'cancelAnimationFrame').mockImplementation((handle) => {
    frames.delete(handle)
  })
  return {
    rafSpy,
    cancelSpy,
    pending: () => frames.size,
    step(deltaMs = 16): void {
      now += deltaMs
      for (const [handle, callback] of [...frames]) {
        if (frames.delete(handle)) callback(now)
      }
    },
  }
}

const baseProps = {
  streaming: false,
  fresh: false,
  stale: false,
  meta: false,
  reasoning: false,
}

describe('BlockFrame', () => {
  const originalResizeObserver = globalThis.ResizeObserver
  const mounted: VueWrapper[] = []
  let reducedMotion = false

  beforeEach(() => {
    reducedMotion = false
    MockResizeObserver.instances = []
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('prefers-reduced-motion') && reducedMotion,
      addEventListener: () => {},
      removeEventListener: () => {},
    }))
  })

  afterEach(() => {
    while (mounted.length > 0) mounted.pop()?.unmount()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    globalThis.ResizeObserver = originalResizeObserver
  })

  function mountFrame(overrides: Partial<typeof baseProps> = {}) {
    const wrapper = mount(BlockFrame, {
      props: { ...baseProps, ...overrides },
      slots: { default: '<p>hello</p>' },
    })
    mounted.push(wrapper)
    return wrapper
  }

  it('does not create a ResizeObserver for static blocks and preserves fresh entrance animation', () => {
    const frames = createFrameDriver()
    const animateSpy = vi.spyOn(HTMLElement.prototype, 'animate').mockReturnValue({} as Animation)

    const staticBlock = mountFrame({ streaming: false, fresh: false })
    expect(MockResizeObserver.instances).toHaveLength(0)
    expect(frames.rafSpy).not.toHaveBeenCalled()
    expect(animateSpy).not.toHaveBeenCalled()
    expect((staticBlock.get('.frame').element as HTMLElement).style.height).toBe('')

    mountFrame({ streaming: false, fresh: true })
    expect(MockResizeObserver.instances).toHaveLength(0)
    expect(frames.rafSpy).not.toHaveBeenCalled()
    expect(animateSpy).toHaveBeenCalledTimes(1)
  })

  it('observes column while streaming and disconnects once height catches up', async () => {
    const frames = createFrameDriver()
    const wrapper = mountFrame({ streaming: true })
    const frameEl = wrapper.get('.frame').element as HTMLElement
    const columnEl = wrapper.get('.column').element as HTMLElement

    expect(MockResizeObserver.instances).toHaveLength(1)
    const observer = MockResizeObserver.instances[0]!
    expect(observer.targets.has(columnEl)).toBe(true)
    await nextTick()
    expect(frames.pending()).toBe(1)

    observer.emit(columnEl, 100)
    observer.emit(columnEl, 220)
    frames.step(0)
    frames.step(16)
    const midHeight = Number.parseFloat(frameEl.style.height)
    expect(midHeight).toBeGreaterThan(100)
    expect(midHeight).toBeLessThan(220)

    await wrapper.setProps({ streaming: false })
    await nextTick()
    // Still easing toward 220px, so observer stays active until caught up.
    expect(observer.disconnected).toBe(false)
    expect(frames.pending()).toBe(1)

    // Advance enough time for the exponential chase to arrive at naturalHeight.
    frames.step(2000)
    await nextTick()
    expect(observer.disconnected).toBe(true)
    expect(frameEl.style.height).toBe('')
    expect(frames.pending()).toBe(0)
  })

  it('stops observing and unsubscribes frames when streaming ends before first measurement', async () => {
    const frames = createFrameDriver()
    const wrapper = mountFrame({ streaming: true })
    const observer = MockResizeObserver.instances[0]!
    await nextTick()
    expect(frames.pending()).toBe(1)

    await wrapper.setProps({ streaming: false })
    await nextTick()
    await nextTick()

    expect(observer.disconnected).toBe(true)
    expect(frames.pending()).toBe(0)
    expect((wrapper.get('.frame').element as HTMLElement).style.height).toBe('')
  })

  it('starts measuring on static-to-streaming transition and cleans up on unmount', async () => {
    const frames = createFrameDriver()
    const wrapper = mountFrame({ streaming: false })
    const frameEl = wrapper.get('.frame').element as HTMLElement
    const columnEl = wrapper.get('.column').element as HTMLElement
    Object.defineProperty(frameEl, 'offsetHeight', { configurable: true, get: () => 80 })

    expect(MockResizeObserver.instances).toHaveLength(0)

    await wrapper.setProps({ streaming: true })
    await nextTick()
    await nextTick()

    expect(MockResizeObserver.instances).toHaveLength(1)
    const observer = MockResizeObserver.instances[0]!
    expect(observer.targets.has(columnEl)).toBe(true)
    observer.emit(columnEl, 200)
    frames.step(0)
    frames.step(16)
    expect(Number.parseFloat(frameEl.style.height)).toBeGreaterThan(80)
    expect(Number.parseFloat(frameEl.style.height)).toBeLessThan(200)

    wrapper.unmount()
    mounted.pop()
    expect(observer.disconnected).toBe(true)
    expect(frameEl.style.height).toBe('')
    expect(frames.pending()).toBe(0)
    expect(frames.cancelSpy).toHaveBeenCalled()
  })

  it('skips ResizeObserver and cleans up immediately under reduced motion', async () => {
    const frames = createFrameDriver()
    reducedMotion = true
    const staticStreaming = mountFrame({ streaming: true })
    expect(MockResizeObserver.instances).toHaveLength(0)
    expect(frames.pending()).toBe(0)
    staticStreaming.unmount()
    mounted.pop()

    reducedMotion = false
    const wrapper = mountFrame({ streaming: true })
    await nextTick()
    const frameEl = wrapper.get('.frame').element as HTMLElement
    const columnEl = wrapper.get('.column').element as HTMLElement
    const observer = MockResizeObserver.instances[0]!
    observer.emit(columnEl, 100)
    observer.emit(columnEl, 200)
    frames.step(0)
    frames.step(16)
    expect(frameEl.style.height).not.toBe('')

    reducedMotion = true
    frames.step(16)
    await nextTick()
    expect(observer.disconnected).toBe(true)
    expect(frameEl.style.height).toBe('')
    expect(frames.pending()).toBe(0)
  })
})
