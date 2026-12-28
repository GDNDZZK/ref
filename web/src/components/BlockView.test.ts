import { mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { nextTick, ref } from 'vue'
import { chatScrollKey } from '../composables/chatScroll.ts'
import type { Block } from '../model/blocks.ts'
import BlockView from './BlockView.vue'

function makeBlock(): Block {
  return {
    kind: 'markdown',
    key: 'b1',
    messageId: 'm1',
    stale: false,
    streaming: false,
    text: 'hello',
  }
}

function mountBlockView(leaving = false, onGone?: () => void, fadeOnly = false) {
  return mount(BlockView, {
    props: { block: makeBlock(), fresh: false, leaving, fadeOnly, ...(onGone ? { onGone } : {}) },
    global: {
      provide: {
        [chatScrollKey as symbol]: {
          scroller: ref(null),
          hoveredMessageId: ref(''),
          holdHeader: vi.fn(),
          releaseHeader: vi.fn(),
        },
      },
      stubs: { MarkdownBlock: true },
    },
  })
}

function setDocumentHidden(hidden: boolean): void {
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden })
}

function mockAnimation() {
  let resolve!: () => void
  let reject!: (reason?: unknown) => void
  const finished = new Promise<Animation>((res, rej) => {
    resolve = () => res({} as Animation)
    reject = rej
  })
  const cancel = vi.fn()
  return {
    animation: { finished, cancel } as unknown as Animation,
    cancel,
    resolve,
    reject,
  }
}

describe('BlockView leaving', () => {
  afterEach(() => {
    setDocumentHidden(false)
    vi.restoreAllMocks()
  })

  it('emits gone immediately without animating when document.hidden is true', async () => {
    setDocumentHidden(true)
    const wrapper = mountBlockView(false)
    const animateSpy = vi.spyOn(wrapper.element as HTMLElement, 'animate')

    await wrapper.setProps({ leaving: true })
    await nextTick()

    expect(animateSpy).not.toHaveBeenCalled()
    expect(wrapper.emitted('gone')).toHaveLength(1)
    wrapper.unmount()
  })

  it('waits for fade and close animations before emitting gone when visible', async () => {
    setDocumentHidden(false)
    const wrapper = mountBlockView(false)

    let resolveFade!: () => void
    let resolveClose!: () => void
    const animateSpy = vi
      .spyOn(wrapper.element as HTMLElement, 'animate')
      .mockReturnValueOnce({
        finished: new Promise<Animation>((resolve) => {
          resolveFade = () => resolve({} as Animation)
        }),
        cancel: vi.fn(),
      } as unknown as Animation)
      .mockReturnValueOnce({
        finished: new Promise<Animation>((resolve) => {
          resolveClose = () => resolve({} as Animation)
        }),
        cancel: vi.fn(),
      } as unknown as Animation)

    await wrapper.setProps({ leaving: true })
    await nextTick()

    expect(animateSpy).toHaveBeenCalledTimes(1)
    expect(wrapper.emitted('gone')).toBeUndefined()

    resolveFade()
    await nextTick()
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(2)
    expect(wrapper.emitted('gone')).toBeUndefined()

    resolveClose()
    await nextTick()
    await nextTick()
    expect(wrapper.emitted('gone')).toHaveLength(1)
    wrapper.unmount()
  })

  it('runs fade and close animations and emits gone when mounted directly with leaving=true', async () => {
    setDocumentHidden(false)
    const fade = mockAnimation()
    const close = mockAnimation()
    const animateSpy = vi
      .spyOn(HTMLElement.prototype, 'animate')
      .mockReturnValueOnce(fade.animation)
      .mockReturnValueOnce(close.animation)

    const wrapper = mountBlockView(true)
    expect(animateSpy).toHaveBeenCalledTimes(1)
    expect(wrapper.emitted('gone')).toBeUndefined()

    fade.resolve()
    await Promise.resolve()
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(2)
    expect(wrapper.emitted('gone')).toBeUndefined()

    close.resolve()
    await Promise.resolve()
    await nextTick()
    expect(wrapper.emitted('gone')).toHaveLength(1)
    wrapper.unmount()
  })

  it('emits gone immediately when mounted directly with leaving=true while document.hidden is true', async () => {
    setDocumentHidden(true)
    const animateSpy = vi.spyOn(HTMLElement.prototype, 'animate')

    const wrapper = mountBlockView(true)
    await nextTick()

    expect(animateSpy).not.toHaveBeenCalled()
    expect(wrapper.emitted('gone')).toHaveLength(1)
    wrapper.unmount()
  })

  it('still emits gone when an exit animation aborts while mounted', async () => {
    setDocumentHidden(false)
    const rejectedFade = mockAnimation()
    const animateSpy = vi.spyOn(HTMLElement.prototype, 'animate').mockReturnValueOnce(rejectedFade.animation)

    const mountedWrapper = mountBlockView(true)
    expect(animateSpy).toHaveBeenCalledTimes(1)
    rejectedFade.reject(new DOMException('cancelled', 'AbortError'))
    await Promise.resolve()
    await nextTick()
    expect(mountedWrapper.emitted('gone')).toHaveLength(1)
    mountedWrapper.unmount()
  })

  it('cancels pending exit animation and does not emit gone after unmount', async () => {
    setDocumentHidden(false)
    const pendingFade = mockAnimation()
    const abortedFade = mockAnimation()
    const animateSpy = vi
      .spyOn(HTMLElement.prototype, 'animate')
      .mockReturnValueOnce(pendingFade.animation)
      .mockReturnValueOnce(abortedFade.animation)

    const onGoneOnResolve = vi.fn()
    const unmountedOnResolve = mountBlockView(true, onGoneOnResolve)
    expect(animateSpy).toHaveBeenCalledTimes(1)
    unmountedOnResolve.unmount()
    expect(pendingFade.cancel).toHaveBeenCalledTimes(1)
    pendingFade.resolve()
    await Promise.resolve()
    await Promise.resolve()
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(1)
    expect(onGoneOnResolve).not.toHaveBeenCalled()

    const onGoneOnReject = vi.fn()
    const unmountedOnReject = mountBlockView(true, onGoneOnReject)
    expect(animateSpy).toHaveBeenCalledTimes(2)
    unmountedOnReject.unmount()
    expect(abortedFade.cancel).toHaveBeenCalledTimes(1)
    abortedFade.reject(new DOMException('cancelled', 'AbortError'))
    await Promise.resolve()
    await Promise.resolve()
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(2)
    expect(onGoneOnReject).not.toHaveBeenCalled()
  })

  it('cancels in-flight fade animation and does not emit gone when leaving flips back to false', async () => {
    setDocumentHidden(false)
    const abortedFade = mockAnimation()
    const resolvedFade = mockAnimation()
    const animateSpy = vi
      .spyOn(HTMLElement.prototype, 'animate')
      .mockReturnValueOnce(abortedFade.animation)
      .mockReturnValueOnce(resolvedFade.animation)

    const onGone = vi.fn()
    const wrapper = mountBlockView(true, onGone)
    expect(animateSpy).toHaveBeenCalledTimes(1)

    await wrapper.setProps({ leaving: false })
    await nextTick()
    expect(abortedFade.cancel).toHaveBeenCalledTimes(1)
    abortedFade.reject(new DOMException('cancelled', 'AbortError'))
    await Promise.resolve()
    await Promise.resolve()
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(1)
    expect(onGone).not.toHaveBeenCalled()

    await wrapper.setProps({ leaving: true })
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(2)
    await wrapper.setProps({ leaving: false })
    await nextTick()
    expect(resolvedFade.cancel).toHaveBeenCalledTimes(1)
    resolvedFade.resolve()
    await Promise.resolve()
    await Promise.resolve()
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(2)
    expect(onGone).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('runs a single opacity+transform animation and emits gone when fadeOnly is true', async () => {
    setDocumentHidden(false)
    const fade = mockAnimation()
    const wrapper = mountBlockView(false, undefined, true)
    const animateSpy = vi.spyOn(wrapper.element as HTMLElement, 'animate').mockReturnValueOnce(fade.animation)

    await wrapper.setProps({ leaving: true })
    await nextTick()

    expect(animateSpy).toHaveBeenCalledTimes(1)
    expect(animateSpy.mock.calls[0]?.[0]).toEqual([
      { opacity: 1, transform: 'translateY(0px)' },
      { opacity: 0, transform: 'translateY(8px)' },
    ])
    expect(wrapper.emitted('gone')).toBeUndefined()

    fade.resolve()
    await Promise.resolve()
    await nextTick()
    expect(animateSpy).toHaveBeenCalledTimes(1)
    expect(wrapper.emitted('gone')).toHaveLength(1)
    wrapper.unmount()
  })

  it('emits gone immediately without animating when fadeOnly is true and document.hidden is true', async () => {
    setDocumentHidden(true)
    const wrapper = mountBlockView(false, undefined, true)
    const animateSpy = vi.spyOn(wrapper.element as HTMLElement, 'animate')

    await wrapper.setProps({ leaving: true })
    await nextTick()

    expect(animateSpy).not.toHaveBeenCalled()
    expect(wrapper.emitted('gone')).toHaveLength(1)
    wrapper.unmount()
  })
})

describe('BlockView session-message spacing', () => {
  function makeUserBlock(source: 'human' | 'peer' | 'spawn' | 'reminder' | 'shell'): Block {
    return {
      kind: 'user',
      key: `u:${source}`,
      messageId: 'm1',
      stale: false,
      streaming: false,
      text: 'hello',
      source,
      senderId: source === 'peer' || source === 'spawn' ? 's0' : undefined,
      senderName: source === 'peer' || source === 'spawn' ? 'parent' : undefined,
      peerMessageId: undefined,
      opensTurn: false,
      time: 1000,
      copyable: true,
      images: [],
    }
  }

  function makeCompactionBlock(): Block {
    const text = 'summary'
    return {
      kind: 'compaction',
      key: 'c:1',
      messageId: 'm2',
      stale: false,
      streaming: false,
      text,
      get displayText(): string {
        return text
      },
      time: 1000,
      last: true,
    }
  }

  it('applies session-message on peer/spawn and compaction on compaction blocks only', () => {
    for (const source of ['peer', 'spawn'] as const) {
      const wrapper = mount(BlockView, {
        props: { block: makeUserBlock(source), fresh: false, leaving: false },
        global: { stubs: { UserBlock: true } },
      })
      expect(wrapper.classes()).toContain('session-message')
      expect(wrapper.classes()).not.toContain('compaction')
      wrapper.unmount()
    }

    const compactionWrapper = mount(BlockView, {
      props: { block: makeCompactionBlock(), fresh: false, leaving: false },
      global: { stubs: { CompactionBlock: true } },
    })
    expect(compactionWrapper.classes()).toContain('compaction')
    expect(compactionWrapper.classes()).not.toContain('session-message')
    compactionWrapper.unmount()

    for (const source of ['human', 'reminder', 'shell'] as const) {
      const wrapper = mount(BlockView, {
        props: { block: makeUserBlock(source), fresh: false, leaving: false },
        global: { stubs: { UserBlock: true } },
      })
      expect(wrapper.classes()).not.toContain('session-message')
      expect(wrapper.classes()).not.toContain('compaction')
      expect(wrapper.classes()).not.toContain('instructions')
      wrapper.unmount()
    }
  })

  it('routes instructions blocks to InstructionsBlock with instructions spacing class', () => {
    const block: Block = {
      kind: 'instructions',
      key: 'i:1',
      messageId: 'm3',
      stale: false,
      streaming: false,
      paths: ['/repo/src/AGENTS.md'],
      text: '<instructions path="/repo/src/AGENTS.md">\nRule\n</instructions>',
      time: 1000,
    }
    const wrapper = mount(BlockView, {
      props: { block, fresh: false, leaving: false },
      global: { stubs: { InstructionsBlock: true, UserBlock: true } },
    })
    expect(wrapper.classes()).toContain('instructions')
    expect(wrapper.classes()).not.toContain('session-message')
    expect(wrapper.classes()).not.toContain('compaction')
    expect(wrapper.findComponent({ name: 'InstructionsBlock' }).exists()).toBe(true)
    expect(wrapper.findComponent({ name: 'UserBlock' }).exists()).toBe(false)
    wrapper.unmount()
  })
})
