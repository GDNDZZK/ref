import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick, ref, shallowReactive } from 'vue'
import { chatSessionKey, paneVisibleKey } from '../composables/chatSessionContext.ts'
import type { ExportImage, ImageAction } from '../composables/imageExport.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { Attachment } from '../composer/draft.ts'
import type { ImageRef } from '../model/blocks.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import AttachmentStrip from './AttachmentStrip.vue'
import ImageThumbs from './ImageThumbs.vue'
import InlinePreview from './InlinePreview.vue'
import GoalFileDialog from './dialogs/GoalFileDialog.vue'

const exportImageSpy = vi.hoisted(() => vi.fn())

vi.mock('../composables/imageExport.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../composables/imageExport.ts')>()
  return {
    ...actual,
    exportImage: (image: ExportImage, action: ImageAction, signal: AbortSignal) =>
      exportImageSpy(image, action, signal),
  }
})

const TINY_PNG_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='

class FakeIntersectionObserver {
  static triggers = new Map<Element, (intersecting: boolean) => void>()
  private readonly callback: (entries: { target: Element; isIntersecting: boolean }[]) => void

  constructor(callback: FakeIntersectionObserver['callback']) {
    this.callback = callback
  }

  observe(target: Element): void {
    FakeIntersectionObserver.triggers.set(target, (isIntersecting: boolean) =>
      this.callback([{ target, isIntersecting }]),
    )
  }

  unobserve(target: Element): void {
    FakeIntersectionObserver.triggers.delete(target)
  }

  disconnect(): void {}
}

describe('Image context menus', () => {
  beforeEach(() => {
    FakeIntersectionObserver.triggers.clear()
    vi.stubGlobal('IntersectionObserver', FakeIntersectionObserver)
    exportImageSpy.mockReset()
    exportImageSpy.mockImplementation(
      async (image: ExportImage, _action: ImageAction, signal: AbortSignal) => {
        if (image.kind === 'bitmap') {
          await image.read(signal)
        }
      },
    )
  })

  afterEach(() => {
    document.body.innerHTML = ''
    setActivePinia(undefined)
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('opens menu on ready InlinePreview, calls readImageForExport, and ignores action buttons', async () => {
    const id = `m1:m0:${'a'.repeat(64)}`
    const url = `${location.origin}/api/image/v1/${'b'.repeat(64)}`
    const blob = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: 'image/png' })
    const readImageForExport = vi.fn().mockResolvedValue(blob)
    const session = shallowReactive({
      previewGeneration: 1,
      imageRevision: () => 0,
      previewUrl: (targetId: string) => (targetId === id ? url : undefined),
      previewError: () => undefined,
      markdownImageUrl: vi.fn().mockResolvedValue(url),
      retainPreviewImage: () => true,
      previewDecodeFailed: () => false,
      readImageForExport,
    })

    const image: ImageRef = {
      id,
      name: 'inline.png',
      mime: 'image/png',
      size: 64,
      preview: { messageId: 'm1', partIndex: 0, src: 'https://example.invalid/pic.png?token=secret' },
    }
    const wrapper = mount(InlinePreview, {
      props: {
        image,
        anchor: {
          src: 'https://example.invalid/pic.png?token=secret',
          alt: 'pic',
          title: '',
          outerHref: undefined,
        },
      },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: {
          [chatSessionKey as symbol]: session as unknown as ChatSession,
          [paneVisibleKey as symbol]: ref(true),
        },
      },
    })

    const rootEl = wrapper.element
    FakeIntersectionObserver.triggers.get(rootEl)?.(true)
    await flushPromises()

    // Right-clicking the copy-address button does not open the image menu.
    const actionBtn = wrapper.get('.actions button').element
    const actionEvent = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
    actionBtn.dispatchEvent(actionEvent)
    await nextTick()
    expect(actionEvent.defaultPrevented).toBe(false)
    expect(document.body.querySelector('.menu')).toBeNull()

    // Right-clicking the ready preview button opens the bitmap menu and reads original bytes.
    const thumbBtn = wrapper.get('button.preview-thumb').element
    const event = new MouseEvent('contextmenu', { clientX: 50, clientY: 60, bubbles: true, cancelable: true })
    thumbBtn.dispatchEvent(event)
    await nextTick()
    expect(event.defaultPrevented).toBe(true)
    const items = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(items).toHaveLength(2)
    items[1]!.click()
    await flushPromises()
    expect(readImageForExport).toHaveBeenCalledWith(id, url, expect.any(AbortSignal))
    wrapper.unmount()
  })

  it('wires ImageThumbs thumbnails and standalone lightbox with readImageForExport', async () => {
    const id = 'm1:0:0'
    const url = `${location.origin}/api/image/v1/${'c'.repeat(64)}`
    const blob = new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: 'image/png' })
    const readImageForExport = vi.fn().mockResolvedValue(blob)
    const session = shallowReactive({
      storedImagesEnabled: true,
      imageGeneration: 0,
      imageRevision: () => 0,
      storedImageBound: (targetId: string) => targetId === id,
      storedUrl: (targetId: string) => (targetId === id ? url : undefined),
      storedError: () => undefined,
      storedFailed: () => false,
      retainStoredImage: () => true,
      imageUrl: vi.fn().mockResolvedValue(url),
      readImageForExport,
    })

    const wrapper = mount(ImageThumbs, {
      props: { images: [{ id, name: 'thumb.png', mime: 'image/png', size: 100 }] },
      attachTo: document.body,
      global: {
        plugins: [createPinia(), createAppI18n(['en'])],
        provide: {
          [chatSessionKey as symbol]: session as unknown as ChatSession,
          [paneVisibleKey as symbol]: ref(true),
        },
      },
    })

    const thumbBtn = wrapper.get('button.thumb').element
    FakeIntersectionObserver.triggers.get(thumbBtn)?.(true)
    await flushPromises()

    const ctx = new MouseEvent('contextmenu', { clientX: 40, clientY: 50, bubbles: true, cancelable: true })
    thumbBtn.dispatchEvent(ctx)
    await nextTick()
    expect(ctx.defaultPrevented).toBe(true)
    const menuButtons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(menuButtons).toHaveLength(2)
    menuButtons[0]!.click()
    await flushPromises()
    expect(readImageForExport).toHaveBeenCalledWith(id, url, expect.any(AbortSignal))

    // Open standalone lightbox and verify its picture also exports via readImageForExport.
    readImageForExport.mockClear()
    await wrapper.get('button.thumb').trigger('click')
    await flushPromises()
    const picture = document.body.querySelector('.scrim img.picture') as HTMLImageElement
    picture.dispatchEvent(new Event('load'))
    picture.dispatchEvent(
      new MouseEvent('contextmenu', { clientX: 70, clientY: 80, bubbles: true, cancelable: true }),
    )
    await nextTick()
    const lbButtons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(lbButtons).toHaveLength(2)
    lbButtons[1]!.click()
    await flushPromises()
    expect(readImageForExport).toHaveBeenCalledWith(id, url, expect.any(AbortSignal))
    wrapper.unmount()
  })

  it('opens local menu on AttachmentStrip preview button but ignores the remove button', async () => {
    const attachments: Attachment[] = [
      {
        token: '[Image 1]',
        name: 'pasted.png',
        image: { mime: 'image/png', data: TINY_PNG_B64 },
      },
    ]
    const wrapper = mount(AttachmentStrip, {
      props: { attachments },
      attachTo: document.body,
      global: { plugins: [createPinia(), createAppI18n(['en'])] },
    })

    // Right-clicking remove button must not open image menu or emit remove.
    const removeBtn = wrapper.get('button.remove').element
    const onRemove = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
    removeBtn.dispatchEvent(onRemove)
    await nextTick()
    expect(onRemove.defaultPrevented).toBe(false)
    expect(document.body.querySelector('.menu')).toBeNull()

    // Right-clicking preview button opens bitmap menu and reads local PNG blob.
    const previewBtn = wrapper.get('button.preview-btn').element
    const onPreview = new MouseEvent('contextmenu', {
      clientX: 30,
      clientY: 40,
      bubbles: true,
      cancelable: true,
    })
    previewBtn.dispatchEvent(onPreview)
    await nextTick()
    expect(onPreview.defaultPrevented).toBe(true)
    const buttons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(buttons).toHaveLength(2)
    buttons[1]!.click()
    await flushPromises()
    expect(exportImageSpy).toHaveBeenCalledOnce()
    const passedImage = exportImageSpy.mock.calls[0]![0] as ExportImage
    expect(passedImage.kind).toBe('bitmap')
    if (passedImage.kind === 'bitmap') {
      expect(passedImage.name).toBe('pasted.png')
    }
    wrapper.unmount()
  })

  it('wires GoalFileDialog image and lightbox to localImageReader without guessing from URL', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const workspace = useWorkspaceStore(pinia)
    vi.spyOn(workspace, 'chat').mockReturnValue({
      goalFile: vi.fn().mockResolvedValue({
        type: 'image',
        bytes: 67,
        image: { mime: 'image/png', data: TINY_PNG_B64 },
      }),
    } as unknown as ChatSession)

    const wrapper = mount(GoalFileDialog, {
      props: {
        sessionId: 'ses_1',
        messageId: 'm1',
        callId: 'c1',
        path: 'assets/goal.png',
      },
      attachTo: document.body,
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })
    await flushPromises()

    const img = wrapper.get('button.image-button img')
    await img.trigger('load')

    const btn = wrapper.get('button.image-button').element
    const ctx = new MouseEvent('contextmenu', { clientX: 90, clientY: 95, bubbles: true, cancelable: true })
    btn.dispatchEvent(ctx)
    await nextTick()
    expect(ctx.defaultPrevented).toBe(true)
    const buttons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(buttons).toHaveLength(2)
    buttons[1]!.click()
    await flushPromises()
    expect(exportImageSpy).toHaveBeenCalledOnce()

    // Opening GoalFileDialog lightbox passes exportImage via images prop.
    exportImageSpy.mockClear()
    await wrapper.get('button.image-button').trigger('click')
    await nextTick()
    const picture = document.body.querySelector('.scrim img.picture') as HTMLImageElement
    picture.dispatchEvent(new Event('load'))
    picture.dispatchEvent(
      new MouseEvent('contextmenu', { clientX: 100, clientY: 110, bubbles: true, cancelable: true }),
    )
    await nextTick()
    const lbButtons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(lbButtons).toHaveLength(2)
    lbButtons[0]!.click()
    await flushPromises()
    expect(exportImageSpy).toHaveBeenCalledOnce()
    wrapper.unmount()
  })
})
