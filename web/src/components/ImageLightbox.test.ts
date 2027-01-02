import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { nextTick, shallowReactive } from 'vue'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { Block } from '../model/blocks.ts'
import type { ChatSession } from '../model/chatSession.ts'
import type { ExportImage } from '../composables/imageExport.ts'
import ChatView from './ChatView.vue'
import ImageLightbox, { type LightboxItem } from './ImageLightbox.vue'

describe('ImageLightbox', () => {
  afterEach(() => {
    document.body.innerHTML = ''
    vi.unstubAllGlobals()
  })

  it('retry selected image', async () => {
    const images = [
      { url: '', caption: 'a' },
      { url: '', caption: 'b', error: 'Image unavailable' },
    ]
    const wrapper = mount(ImageLightbox, {
      props: { images, index: 1 },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    const retry = document.body.querySelector<HTMLButtonElement>('.preview-error button')!
    retry.click()
    expect(wrapper.emitted('retry')).toEqual([[1]])
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft' }))
    await nextTick()
    expect(document.body.querySelector('.loading-placeholder')).not.toBeNull()
    wrapper.unmount()
  })

  it('distinguishes selection identity from standalone position', async (): Promise<void> => {
    const item = { url: `${location.origin}/a`, caption: 'a' }
    const selected: LightboxItem = { ...item, selectionId: 0 }
    const wrapper = mount(ImageLightbox, {
      props: { images: [selected], index: 0 },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    const picture = () => document.querySelector('.scrim img')!
    async function zoom() {
      document.querySelector<HTMLButtonElement>('.zoom-in')!.click()
      await nextTick()
      expect(picture().classList.contains('zoomed')).toBe(true)
      return picture()
    }
    function replaced(old: Element) {
      expect(old.isConnected).toBe(false)
      expect(picture()).not.toBe(old)
      expect(picture().classList.contains('zoomed')).toBe(false)
    }
    try {
      const original = await zoom()
      await wrapper.setProps({ images: [item, selected], index: 1 })
      expect(picture()).toBe(original)
      expect(original.isConnected).toBe(true)
      expect(original.classList.contains('zoomed')).toBe(true)
      expect(document.querySelector('.counter')?.textContent?.trim()).toBe('2 / 2')

      // Selection 0 and standalone index 0 are distinct even at the same URL.
      await wrapper.setProps({ images: [item, item], index: 0 })
      replaced(original)
      const standalone = await zoom()
      await wrapper.setProps({ index: 1 })
      replaced(standalone)
      const second = await zoom()
      await wrapper.setProps({ images: [item, { ...item, selectionId: 1 }] })
      replaced(second)
      const failed = { ...selected, url: '', error: 'Image unavailable' }
      await wrapper.setProps({ images: [failed, item], index: 0 })
      document.querySelector<HTMLButtonElement>('.preview-error button')!.click()
      expect(wrapper.emitted('retry')).toEqual([[0]])
    } finally {
      wrapper.unmount()
    }
  })

  it('keeps pan on selection reindex and resets on local navigation', async (): Promise<void> => {
    const url = `${location.origin}/a`
    const left = { url, caption: 'left' }
    const selected: LightboxItem = { url, caption: 'selected', selectionId: 7 }
    const right = { url, caption: 'right' }
    const wrapper = mount(ImageLightbox, {
      props: { images: [left, selected, right], index: 1 },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    const picture = () => document.querySelector<HTMLImageElement>('.scrim img')!
    const text = (selector: string) => document.querySelector(selector)?.textContent?.trim()
    try {
      const original = picture()
      original.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))
      await nextTick()
      expect(text('.zoom-reset')).toBe('200%')
      original.dispatchEvent(
        new PointerEvent('pointerdown', { button: 0, pointerId: 1, clientX: 100, clientY: 100 }),
      )
      await nextTick()
      original.dispatchEvent(new PointerEvent('pointermove', { pointerId: 1, clientX: 140, clientY: 125 }))
      await nextTick()
      original.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, clientX: 140, clientY: 125 }))
      await nextTick()
      const transform = original.style.transform
      expect(transform).toBe('translate3d(40px, 25px, 0) scale(2)')
      expect(text('.counter')).toBe('2 / 3')

      await wrapper.setProps({ images: [{ ...selected }, right], index: 0 })
      expect(text('.counter')).toBe('1 / 2')
      expect(text('.caption')).toBe('selected')
      expect(picture()).toBe(original)
      expect(original.isConnected).toBe(true)
      expect(text('.zoom-reset')).toBe('200%')
      expect(original.style.transform).toBe(transform)
      expect(wrapper.emitted('update:index')).toBeUndefined()

      document.querySelector<HTMLButtonElement>('.nav.next')!.click()
      await nextTick()
      expect(wrapper.emitted('update:index')).toEqual([[1]])
      expect(text('.counter')).toBe('2 / 2')
      expect(text('.caption')).toBe('right')
      expect(original.isConnected).toBe(false)
      expect(picture()).not.toBe(original)
      expect(text('.zoom-reset')).toBe('100%')
      expect(picture().style.transform).toBe('translate3d(0px, 0px, 0) scale(1)')
    } finally {
      wrapper.unmount()
    }
  })

  it.each([
    { selectionId: 1, object: 'b' },
    { selectionId: 2, object: 'a' },
  ])('old image error cannot poison same index %#', async ({ selectionId, object }) => {
    const first = { url: `${location.origin}/a`, caption: 'a', selectionId: 1, decodeFailed: vi.fn() }
    const next = { url: `${location.origin}/${object}`, caption: 'b', selectionId, decodeFailed: vi.fn() }
    const wrapper = mount(ImageLightbox, {
      props: { images: [first] },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    try {
      const old = document.querySelector('.scrim img')!
      document.querySelector<HTMLButtonElement>('.zoom-in')!.click()
      await nextTick()
      expect(old.classList.contains('zoomed')).toBe(true)
      await wrapper.setProps({ images: [next] })
      old.dispatchEvent(new Event('error'))
      expect(first.decodeFailed).not.toHaveBeenCalled()
      expect(next.decodeFailed).not.toHaveBeenCalled()
      expect(old.isConnected).toBe(false)
      const current = document.querySelector('.scrim img')!
      expect(current.classList.contains('zoomed')).toBe(false)
      current.dispatchEvent(new Event('error'))
      expect(next.decodeFailed).toHaveBeenCalledOnce()
    } finally {
      wrapper.unmount()
    }
  })

  it('prevents wheel events on the lightbox scrim and image from scrolling behind it and zooms', async () => {
    const wrapper = mount(ImageLightbox, {
      props: { url: 'https://example.invalid/pic.png', caption: 'pic' },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })

    const scrim = document.body.querySelector('.scrim') as HTMLElement
    const picture = document.body.querySelector('.picture') as HTMLElement

    const scrimWheel = new WheelEvent('wheel', { deltaY: 80, bubbles: true, cancelable: true })
    scrim.dispatchEvent(scrimWheel)
    expect(scrimWheel.defaultPrevented).toBe(true)
    await nextTick()
    expect(document.body.querySelector('.zoom-reset')?.textContent?.trim()).toBe('87%')

    const pictureWheel = new WheelEvent('wheel', { deltaY: -80, bubbles: true, cancelable: true })
    picture.dispatchEvent(pictureWheel)
    expect(pictureWheel.defaultPrevented).toBe(true)
    await nextTick()
    expect(document.body.querySelector('.zoom-reset')?.textContent?.trim()).toBe('100%')

    wrapper.unmount()
  })

  it('supports prev/next buttons, ArrowLeft/ArrowRight keys, counter, and resets zoom on switch', async () => {
    const wrapper = mount(ImageLightbox, {
      props: {
        images: [
          { url: 'https://example.invalid/one.png', caption: 'one' },
          { url: 'https://example.invalid/two.png', caption: 'two' },
        ],
        index: 0,
      },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })

    const prevBtn = () => document.body.querySelector('button.nav.prev') as HTMLButtonElement
    const nextBtn = () => document.body.querySelector('button.nav.next') as HTMLButtonElement
    const counter = () => document.body.querySelector('.counter')?.textContent?.trim()

    expect(counter()).toBe('1 / 2')
    expect(prevBtn().disabled).toBe(true)
    expect(nextBtn().disabled).toBe(false)

    // Zoom in first, then switch to next image -> zoom resets to 100%.
    ;(document.body.querySelector('button.zoom-in') as HTMLButtonElement).click()
    await nextTick()
    expect(document.body.querySelector('.zoom-reset')?.textContent?.trim()).toBe('125%')

    nextBtn().click()
    await nextTick()
    expect(counter()).toBe('2 / 2')
    expect(prevBtn().disabled).toBe(false)
    expect(nextBtn().disabled).toBe(true)
    expect(document.body.querySelector('.caption')?.textContent?.trim()).toBe('two')
    expect(document.body.querySelector('.zoom-reset')?.textContent?.trim()).toBe('100%')

    // ArrowLeft navigates back.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true, cancelable: true }))
    await nextTick()
    expect(counter()).toBe('1 / 2')
    expect(document.body.querySelector('.caption')?.textContent?.trim()).toBe('one')

    // ArrowRight navigates forward.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
    await nextTick()
    expect(counter()).toBe('2 / 2')

    wrapper.unmount()
  })

  it('supports zoom controls, keyboard shortcuts, double-click zoom, pan drag, and Escape/scrim close', async () => {
    const wrapper = mount(ImageLightbox, {
      props: { url: 'https://example.invalid/pic.png', caption: 'pic' },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })

    const zoomReset = document.body.querySelector('button.zoom-reset') as HTMLButtonElement
    const picture = document.body.querySelector('img.picture') as HTMLElement

    // Double-click toggles 100% <-> 200%.
    picture.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))
    await nextTick()
    expect(zoomReset.textContent?.trim()).toBe('200%')
    expect(picture.classList.contains('zoomed')).toBe(true)

    // Pointer drag pans while zoomed and does not close on scrim click right after.
    picture.dispatchEvent(
      new PointerEvent('pointerdown', { button: 0, pointerId: 1, clientX: 100, clientY: 100 }),
    )
    await nextTick()
    expect(picture.classList.contains('dragging')).toBe(true)
    picture.dispatchEvent(new PointerEvent('pointermove', { pointerId: 1, clientX: 140, clientY: 125 }))
    await nextTick()
    expect(picture.style.transform).toContain('translate3d(40px, 25px, 0) scale(2)')
    picture.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, clientX: 140, clientY: 125 }))
    await nextTick()
    expect(picture.classList.contains('dragging')).toBe(false)
    // A click immediately following a drag does not close the lightbox.
    ;(document.body.querySelector('.scrim') as HTMLElement).click()
    expect(wrapper.emitted('close')).toBeUndefined()

    // Keyboard '+' zooms in, '-' zooms out, '0' resets to 100%.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: '+', bubbles: true, cancelable: true }))
    await nextTick()
    expect(zoomReset.textContent?.trim()).toBe('225%')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: '-', bubbles: true, cancelable: true }))
    await nextTick()
    expect(zoomReset.textContent?.trim()).toBe('200%')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: '0', bubbles: true, cancelable: true }))
    await nextTick()
    expect(zoomReset.textContent?.trim()).toBe('100%')
    expect(picture.style.transform).toContain('translate3d(0px, 0px, 0) scale(1)')
    // Modifier combos (browser zoom, Alt+ArrowLeft) are not swallowed; Escape still closes.
    const ctrlZero = new KeyboardEvent('keydown', {
      key: '0',
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    })
    window.dispatchEvent(ctrlZero)
    expect(ctrlZero.defaultPrevented).toBe(false)
    const altLeft = new KeyboardEvent('keydown', {
      key: 'ArrowLeft',
      altKey: true,
      bubbles: true,
      cancelable: true,
    })
    window.dispatchEvent(altLeft)
    expect(altLeft.defaultPrevented).toBe(false)
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    expect(wrapper.emitted('close')).toHaveLength(1)
    await new Promise((resolve) => setTimeout(resolve, 0))
    ;(document.body.querySelector('.scrim') as HTMLElement).click()
    expect(wrapper.emitted('close')).toHaveLength(2)

    wrapper.unmount()
  })

  it('navigates across images from multiple blocks inside ChatView', async (): Promise<void> => {
    const originalResizeObserver = globalThis.ResizeObserver
    globalThis.ResizeObserver = class {
      observe() {}
      disconnect() {}
    } as unknown as typeof ResizeObserver
    const enter = new Map<Element, () => void>()
    class Observer {
      private readonly callback: (entries: { target: Element; isIntersecting: boolean }[]) => void
      constructor(callback: Observer['callback']) {
        this.callback = callback
      }
      observe(target: Element): void {
        enter.set(target, () => this.callback([{ target, isIntersecting: true }]))
      }
      unobserve(target: Element): void {
        enter.delete(target)
      }
      disconnect() {}
    }
    vi.stubGlobal('IntersectionObserver', Observer)
    try {
      const blocks: Block[] = [
        {
          kind: 'user',
          key: 'm1:0',
          messageId: 'm1',
          streaming: false,
          stale: false,
          text: 'first',
          source: 'human',
          senderId: undefined,
          senderName: undefined,
          peerMessageId: undefined,
          opensTurn: false,
          time: 0,
          copyable: true,
          images: [{ id: 'img_1', name: 'a.png', mime: 'image/png', size: 120 }],
        },
        {
          kind: 'user',
          key: 'm2:0',
          messageId: 'm2',
          streaming: false,
          stale: false,
          text: 'second',
          source: 'human',
          senderId: undefined,
          senderName: undefined,
          peerMessageId: undefined,
          opensTurn: true,
          time: 0,
          copyable: true,
          images: [{ id: 'img_2', name: 'b.png', mime: 'image/png', size: 240 }],
        },
      ]
      const storedUrl = (id: string) =>
        `${location.origin}/api/image/v1/${(id === 'img_1' ? 'b' : 'c').repeat(64)}`
      const session = shallowReactive({
        blocks,
        activity: 'idle',
        busy: false,
        generation: 1,
        moreBefore: false,
        loadingOlder: false,
        olderError: '',
        loadOlder: vi.fn(),
        consumePendingScrollSeq: (): number | undefined => undefined,
        storedImagesEnabled: true,
        storedImageBound: (imageId: string): boolean => imageId === 'img_1' || imageId === 'img_2',
        imageGeneration: 0,
        imageRevision: () => 0,
        storedUrl,
        storedError: vi.fn(),
        imageUrl: vi.fn<(id: string, retry: boolean, signal: AbortSignal) => Promise<string>>((id) =>
          Promise.resolve(storedUrl(id)),
        ),
      })
      const wrapper = mount(ChatView, {
        props: { session: session as unknown as ChatSession, following: true },
        attachTo: document.body,
        global: {
          plugins: [createPinia(), createAppI18n(['en'])],
          provide: { [chatSessionKey as symbol]: session as unknown as ChatSession },
        },
      })
      await flushPromises()
      expect(session.imageUrl).not.toHaveBeenCalled()
      const thumbs = wrapper.findAll('button.thumb')
      expect(thumbs).toHaveLength(2)
      const opener = thumbs[0]!.element as HTMLButtonElement
      enter.get(opener)!()
      await flushPromises()
      opener.focus()
      await thumbs[0]!.trigger('click')
      await flushPromises()
      expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(storedUrl('img_1'))
      const calls = session.imageUrl.mock.calls
      expect(calls.map(([id]) => id)).toEqual(['img_1', 'img_1', 'img_2'])
      expect(calls[0]![2].aborted).toBe(false)
      expect(calls[1]![2].aborted).toBe(false)
      expect(calls[2]![2].aborted).toBe(true)

      expect(document.body.querySelector('.scrim .counter')?.textContent?.trim()).toBe('1 / 2')
      expect(document.body.querySelector('.scrim .caption')?.textContent?.trim()).toContain('a.png')

      ;(document.body.querySelector('.scrim button.nav.next') as HTMLButtonElement).click()
      await flushPromises()
      expect(document.querySelector('.scrim img')?.getAttribute('src')).toBe(storedUrl('img_2'))
      expect(document.body.querySelector('.scrim .counter')?.textContent?.trim()).toBe('2 / 2')
      expect(document.body.querySelector('.scrim .caption')?.textContent?.trim()).toContain('b.png')
      expect(calls[1]![2].aborted).toBe(true)
      expect(calls[3]![2].aborted).toBe(false)
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await flushPromises()
      expect(calls[3]![2].aborted).toBe(true)
      expect(calls[0]![2].aborted).toBe(false)
      expect(document.activeElement).toBe(opener)
      wrapper.unmount()
    } finally {
      globalThis.ResizeObserver = originalResizeObserver
    }
  })

  it('smoothly zooms on ctrl+wheel trackpad pinch without jumping by 1.15x', async () => {
    const wrapper = mount(ImageLightbox, {
      props: { url: 'https://example.invalid/pic.png', caption: 'pic' },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })

    const picture = document.body.querySelector('.picture') as HTMLElement
    const zoomReset = () => document.body.querySelector('.zoom-reset')?.textContent?.trim()

    const makeCtrlWheel = (deltaY: number): WheelEvent => {
      const event = new WheelEvent('wheel', { deltaY, bubbles: true, cancelable: true })
      Object.defineProperty(event, 'ctrlKey', { value: true })
      return event
    }

    const pinchIn = makeCtrlWheel(-4)
    picture.dispatchEvent(pinchIn)
    expect(pinchIn.defaultPrevented).toBe(true)
    await nextTick()
    expect(zoomReset()).toBe('104%')

    picture.dispatchEvent(makeCtrlWheel(-6))
    await nextTick()
    expect(zoomReset()).toBe('110%')

    picture.dispatchEvent(makeCtrlWheel(10))
    await nextTick()
    expect(zoomReset()).toBe('100%')

    wrapper.unmount()
  })

  it('supports 2-finger touchscreen pinch-to-zoom and cleans up on release without closing', async () => {
    const wrapper = mount(ImageLightbox, {
      props: { url: 'https://example.invalid/pic.png', caption: 'pic' },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })

    const scrim = document.body.querySelector('.scrim') as HTMLElement
    const picture = document.body.querySelector('img.picture') as HTMLElement
    const zoomReset = () => document.body.querySelector('.zoom-reset')?.textContent?.trim()

    // Two touch fingers down on the image (bubbles to .stage even at 1x).
    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 11,
        pointerType: 'touch',
        clientX: 100,
        clientY: 100,
        bubbles: true,
      }),
    )
    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 12,
        pointerType: 'touch',
        clientX: 200,
        clientY: 100,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(picture.classList.contains('pinching')).toBe(true)

    // Spread fingers to 2x distance (100px -> 200px) and shift midpoint (+20, +10).
    picture.dispatchEvent(
      new PointerEvent('pointermove', {
        pointerId: 11,
        pointerType: 'touch',
        clientX: 70,
        clientY: 110,
        bubbles: true,
      }),
    )
    picture.dispatchEvent(
      new PointerEvent('pointermove', {
        pointerId: 12,
        pointerType: 'touch',
        clientX: 270,
        clientY: 110,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(zoomReset()).toBe('200%')
    expect(picture.classList.contains('zoomed')).toBe(true)
    expect(picture.style.transform).toContain('translate3d(20px, 10px, 0) scale(2)')

    // Release fingers; immediate click on scrim must not close the lightbox.
    picture.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: 12,
        pointerType: 'touch',
        clientX: 270,
        clientY: 110,
        bubbles: true,
      }),
    )
    picture.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: 11,
        pointerType: 'touch',
        clientX: 70,
        clientY: 110,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(picture.classList.contains('pinching')).toBe(false)

    scrim.click()
    expect(wrapper.emitted('close')).toBeUndefined()

    await new Promise((resolve) => setTimeout(resolve, 0))
    scrim.click()
    expect(wrapper.emitted('close')).toHaveLength(1)

    wrapper.unmount()
  })

  it('cleans up touch pointers on lostpointercapture and clamps ctrl+wheel mouse zoom', async () => {
    const wrapper = mount(ImageLightbox, {
      props: { url: 'https://example.invalid/pic.png', caption: 'pic' },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })

    const stage = document.body.querySelector('.stage') as HTMLElement
    const picture = document.body.querySelector('img.picture') as HTMLElement
    const zoomReset = () => document.body.querySelector('.zoom-reset')?.textContent?.trim()

    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 21,
        pointerType: 'touch',
        clientX: 100,
        clientY: 100,
        bubbles: true,
      }),
    )
    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 22,
        pointerType: 'touch',
        clientX: 200,
        clientY: 100,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(picture.classList.contains('pinching')).toBe(true)

    stage.dispatchEvent(new PointerEvent('lostpointercapture', { pointerId: 22, pointerType: 'touch' }))
    stage.dispatchEvent(new PointerEvent('lostpointercapture', { pointerId: 21, pointerType: 'touch' }))
    await nextTick()
    expect(picture.classList.contains('pinching')).toBe(false)

    // A single subsequent touch does not re-enter pinching (no lingering ghost pointer).
    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 23,
        pointerType: 'touch',
        clientX: 120,
        clientY: 120,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(picture.classList.contains('pinching')).toBe(false)
    picture.dispatchEvent(
      new PointerEvent('pointerup', { pointerId: 23, pointerType: 'touch', bubbles: true }),
    )

    // Mouse Ctrl+wheel (deltaY = -120) is clamped instead of jumping ~3.32x.
    const ctrlMouseWheel = new WheelEvent('wheel', {
      deltaY: -120,
      bubbles: true,
      cancelable: true,
    })
    Object.defineProperty(ctrlMouseWheel, 'ctrlKey', { value: true })
    picture.dispatchEvent(ctrlMouseWheel)
    expect(ctrlMouseWheel.defaultPrevented).toBe(true)
    await nextTick()
    expect(zoomReset()).toBe('149%')

    wrapper.unmount()
  })

  it('supports stage-level touch pinch, 1-finger touch pan without capture loss, and touch double-tap zoom', async () => {
    const wrapper = mount(ImageLightbox, {
      props: {
        url: 'data:image/svg+xml;charset=utf-8,<svg xmlns="http://www.w3.org/2000/svg" width="600" height="80"/>',
        caption: 'mermaid',
      },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })

    const stage = document.body.querySelector('.stage') as HTMLElement
    const picture = document.body.querySelector('img.picture') as HTMLElement
    const zoomReset = () => document.body.querySelector('.zoom-reset')?.textContent?.trim()

    // Track pointer capture to ensure picture and stage never fight over capture.
    const capturedByStage = new Set<number>()
    const stageSetCapture = vi.fn((id: number) => {
      capturedByStage.add(id)
    })
    const pictureSetCapture = vi.fn(() => {
      picture.dispatchEvent(new PointerEvent('lostpointercapture', { pointerId: 31, pointerType: 'touch' }))
    })
    stage.setPointerCapture = stageSetCapture
    stage.hasPointerCapture = (id: number) => capturedByStage.has(id)
    stage.releasePointerCapture = (id: number) => {
      capturedByStage.delete(id)
    }
    picture.setPointerCapture = pictureSetCapture

    // 1. Two-finger pinch starting on .stage (outside a thin SVG) still zooms cleanly.
    stage.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 31,
        pointerType: 'touch',
        clientX: 80,
        clientY: 20,
        bubbles: true,
      }),
    )
    stage.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 32,
        pointerType: 'touch',
        clientX: 180,
        clientY: 20,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(picture.classList.contains('pinching')).toBe(true)
    stage.dispatchEvent(
      new PointerEvent('pointermove', {
        pointerId: 32,
        pointerType: 'touch',
        clientX: 280,
        clientY: 20,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(zoomReset()).toBe('200%')
    stage.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: 32,
        pointerType: 'touch',
        clientX: 280,
        clientY: 20,
        bubbles: true,
      }),
    )
    stage.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: 31,
        pointerType: 'touch',
        clientX: 80,
        clientY: 20,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(picture.classList.contains('pinching')).toBe(false)

    // 2. One-finger touch pan while zoomed captures only on .stage and pans smoothly.
    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 33,
        pointerType: 'touch',
        clientX: 100,
        clientY: 100,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(pictureSetCapture).not.toHaveBeenCalled()
    expect(stageSetCapture).toHaveBeenCalledWith(33)
    expect(picture.classList.contains('dragging')).toBe(true)
    picture.dispatchEvent(
      new PointerEvent('pointermove', {
        pointerId: 33,
        pointerType: 'touch',
        clientX: 135,
        clientY: 120,
        bubbles: true,
      }),
    )
    await nextTick()
    // Step 1's asymmetric pinch shifted midpoint X by +50px; step 2 adds (+35px, +20px).
    expect(picture.style.transform).toContain('translate3d(85px, 20px, 0) scale(2)')
    picture.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: 33,
        pointerType: 'touch',
        clientX: 135,
        clientY: 120,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(picture.classList.contains('dragging')).toBe(false)

    // 3. Touch double-tap toggles zoom back to 100% without closing lightbox.
    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 34,
        pointerType: 'touch',
        clientX: 120,
        clientY: 120,
        bubbles: true,
      }),
    )
    picture.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: 34,
        pointerType: 'touch',
        clientX: 120,
        clientY: 120,
        bubbles: true,
      }),
    )
    picture.dispatchEvent(
      new PointerEvent('pointerdown', {
        pointerId: 35,
        pointerType: 'touch',
        clientX: 122,
        clientY: 121,
        bubbles: true,
      }),
    )
    picture.dispatchEvent(
      new PointerEvent('pointerup', {
        pointerId: 35,
        pointerType: 'touch',
        clientX: 122,
        clientY: 121,
        bubbles: true,
      }),
    )
    await nextTick()
    expect(zoomReset()).toBe('100%')
    expect(wrapper.emitted('close')).toBeUndefined()

    wrapper.unmount()
  })

  it('supports touchpad 2D panning, sticky latching, and pinch without wheel zoom conflict', async () => {
    vi.useFakeTimers()
    try {
      const wrapper = mount(ImageLightbox, {
        props: { url: 'https://example.invalid/pic.png', caption: 'pic' },
        attachTo: document.body,
        global: { plugins: [createAppI18n(['en'])] },
      })

      const picture = document.body.querySelector('img.picture') as HTMLElement
      const zoomReset = () => document.body.querySelector('.zoom-reset')?.textContent?.trim()

      // At 100%, small touchpad scroll does not accidentally zoom or pan.
      const unzoomedScroll = new WheelEvent('wheel', {
        deltaX: 0,
        deltaY: 12,
        deltaMode: 0,
        bubbles: true,
        cancelable: true,
      })
      picture.dispatchEvent(unzoomedScroll)
      expect(unzoomedScroll.defaultPrevented).toBe(true)
      await nextTick()
      expect(zoomReset()).toBe('100%')
      expect(picture.style.transform).toContain('translate3d(0px, 0px, 0) scale(1)')
      expect(picture.classList.contains('wheel-panning')).toBe(false)

      // Advance past sticky gesture window before zooming in.
      vi.advanceTimersByTime(200)

      // Double-click to 200%.
      picture.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))
      await nextTick()
      expect(zoomReset()).toBe('200%')

      // Diagonal touchpad 2-finger pan updates both axes without changing zoom.
      picture.dispatchEvent(
        new WheelEvent('wheel', { deltaX: 24, deltaY: -18, deltaMode: 0, bubbles: true, cancelable: true }),
      )
      await nextTick()
      expect(zoomReset()).toBe('200%')
      expect(picture.classList.contains('wheel-panning')).toBe(true)
      expect(picture.style.transform).toContain('translate3d(-24px, 18px, 0) scale(2)')

      // Purely horizontal touchpad swipe continues panning smoothly.
      picture.dispatchEvent(
        new WheelEvent('wheel', { deltaX: 16, deltaY: 0, deltaMode: 0, bubbles: true, cancelable: true }),
      )
      await nextTick()
      expect(zoomReset()).toBe('200%')
      expect(picture.style.transform).toContain('translate3d(-40px, 18px, 0) scale(2)')

      // Fast vertical touchpad momentum frame within sticky window stays in pan mode instead of zooming.
      picture.dispatchEvent(
        new WheelEvent('wheel', { deltaX: 0, deltaY: 60, deltaMode: 0, bubbles: true, cancelable: true }),
      )
      await nextTick()
      expect(zoomReset()).toBe('200%')
      expect(picture.style.transform).toContain('translate3d(-40px, -42px, 0) scale(2)')

      // Trackpad pinch (ctrlKey: true) clears sticky pan mode and zooms smoothly without fighting subsequent pan.
      const pinchEvent = new WheelEvent('wheel', {
        deltaY: -20,
        deltaMode: 0,
        bubbles: true,
        cancelable: true,
      })
      Object.defineProperty(pinchEvent, 'ctrlKey', { value: true })
      picture.dispatchEvent(pinchEvent)
      await nextTick()
      expect(zoomReset()).toBe('244%')
      expect(picture.classList.contains('wheel-panning')).toBe(false)

      // Immediate touchpad pan after pinch works cleanly at the new scale.
      picture.dispatchEvent(
        new WheelEvent('wheel', { deltaX: -10, deltaY: 8, deltaMode: 0, bubbles: true, cancelable: true }),
      )
      await nextTick()
      expect(zoomReset()).toBe('244%')
      expect(picture.classList.contains('wheel-panning')).toBe(true)
      expect(picture.style.transform).toContain('translate3d(-30px, -50px, 0) scale(2.44)')

      // Once sticky gesture timer expires, wheel-panning clears and mouse wheel zooms again.
      vi.advanceTimersByTime(200)
      await nextTick()
      expect(picture.classList.contains('wheel-panning')).toBe(false)
      picture.dispatchEvent(
        new WheelEvent('wheel', { deltaX: 0, deltaY: -80, deltaMode: 0, bubbles: true, cancelable: true }),
      )
      await nextTick()
      expect(zoomReset()).toBe('281%')

      wrapper.unmount()
    } finally {
      vi.useRealTimers()
    }
  })

  it('clips zoomed content at the scrim and floats the caption pill above the stage', () => {
    const source = readFileSync(resolve(process.cwd(), 'src/components/ImageLightbox.vue'), 'utf8')
    expect(source).toMatch(/\.scrim\s*\{[^}]*overflow:\s*hidden;/s)
    expect(source).toMatch(/\.stage\s*\{[^}]*overflow:\s*visible;/s)
    expect(source).toMatch(
      /\.caption\s*\{[^}]*position:\s*absolute;[^}]*z-index:\s*2;[^}]*pointer-events:\s*none;/s,
    )

    const wrapper = mount(ImageLightbox, {
      props: { url: 'https://example.invalid/pic.png', caption: '' },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    expect(document.body.querySelector('.caption')).toBeNull()
    wrapper.unmount()
  })

  it('applies a diagram backdrop only to the selected SVG', async (): Promise<void> => {
    const images: LightboxItem[] = [
      { url: 'blob:svg-light', caption: 'svg-light', svgBackdrop: 'light' },
      { url: 'blob:svg-dark', caption: 'svg-dark', svgBackdrop: 'dark' },
      { url: 'https://example.invalid/photo.png', caption: 'photo' },
    ]
    const wrapper = mount(ImageLightbox, {
      props: { images, index: 0 },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    await nextTick()

    let picture = document.body.querySelector('.scrim img.picture') as HTMLImageElement
    expect(picture.classList.contains('svg-backdrop-light')).toBe(true)
    expect(picture.classList.contains('svg-backdrop-dark')).toBe(false)

    await wrapper.setProps({ index: 1 })
    await nextTick()
    picture = document.body.querySelector('.scrim img.picture') as HTMLImageElement
    expect(picture.classList.contains('svg-backdrop-light')).toBe(false)
    expect(picture.classList.contains('svg-backdrop-dark')).toBe(true)

    await wrapper.setProps({ index: 2 })
    await nextTick()
    picture = document.body.querySelector('.scrim img.picture') as HTMLImageElement
    expect(picture.classList.contains('svg-backdrop-light')).toBe(false)
    expect(picture.classList.contains('svg-backdrop-dark')).toBe(false)

    wrapper.unmount()
  })

  it('opens over-lightbox menu on ready picture, handles two-step Esc, and shows error status', async () => {
    const read = vi.fn().mockRejectedValue(new Error('boom'))
    const exportImg: ExportImage = { kind: 'bitmap', name: 'sample.png', read }
    const images: LightboxItem[] = [
      { url: 'https://example.invalid/one.png', caption: 'one', exportImage: exportImg },
      { url: 'https://example.invalid/two.png', caption: 'two' },
    ]
    const wrapper = mount(ImageLightbox, {
      props: { images, index: 0 },
      attachTo: document.body,
      global: { plugins: [createAppI18n(['en'])] },
    })
    try {
      const picture = document.body.querySelector('.scrim img.picture') as HTMLImageElement
      // Before load, context menu does not open.
      const beforeLoad = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
      picture.dispatchEvent(beforeLoad)
      await nextTick()
      expect(beforeLoad.defaultPrevented).toBe(false)
      expect(document.body.querySelector('.menu')).toBeNull()

      // After load, context menu opens above lightbox scrim with over-lightbox class.
      picture.dispatchEvent(new Event('load'))
      const onPic = new MouseEvent('contextmenu', {
        clientX: 80,
        clientY: 90,
        bubbles: true,
        cancelable: true,
      })
      picture.dispatchEvent(onPic)
      await nextTick()
      expect(onPic.defaultPrevented).toBe(true)
      const menu = document.body.querySelector('.menu') as HTMLElement | null
      expect(menu).not.toBeNull()
      expect(menu?.classList.contains('over-lightbox')).toBe(true)
      expect(menu?.querySelectorAll('button[role="menuitem"]')).toHaveLength(2)

      // First Escape closes only the context menu; second Escape closes the lightbox.
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
      await nextTick()
      expect(document.body.querySelector('.menu')).toBeNull()
      expect(wrapper.emitted('close')).toBeUndefined()

      // Reopen and trigger Save -> rejected read updates local role="status" banner.
      picture.dispatchEvent(
        new MouseEvent('contextmenu', { clientX: 80, clientY: 90, bubbles: true, cancelable: true }),
      )
      await nextTick()
      const buttons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
      buttons[1]!.click()
      await flushPromises()
      expect(read).toHaveBeenCalledOnce()
      const status = document.body.querySelector('.scrim .export-error[role="status"]')
      expect(status?.textContent?.trim()).toBeTruthy()

      // Navigating to an item without exportImage clears error and does not infer export type.
      await wrapper.setProps({ index: 1 })
      await nextTick()
      expect(document.body.querySelector('.scrim .export-error')).toBeNull()
      const nextPic = document.body.querySelector('.scrim img.picture') as HTMLImageElement
      nextPic.dispatchEvent(new Event('load'))
      const noExport = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
      nextPic.dispatchEvent(noExport)
      await nextTick()
      expect(noExport.defaultPrevented).toBe(false)
      expect(document.body.querySelector('.menu')).toBeNull()

      // Second Escape closes lightbox.
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
      await nextTick()
      expect(wrapper.emitted('close')).toHaveLength(1)
    } finally {
      wrapper.unmount()
    }
  })
})
