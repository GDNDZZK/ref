import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, h } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import { useNoticesStore } from '../stores/notices.ts'
import { ImageExportError, type ExportImage, type ImageAction } from './imageExport.ts'
import { useImageMenu, type ImageMenuController } from './useImageMenu.ts'

const exportImageSpy = vi.hoisted(() => vi.fn())

vi.mock('./imageExport.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./imageExport.ts')>()
  return {
    ...actual,
    exportImage: (image: ExportImage, action: ImageAction, signal: AbortSignal) =>
      exportImageSpy(image, action, signal),
  }
})

function mountMenuHarness(withPinia = true) {
  let controller!: ImageMenuController
  const Host = defineComponent({
    setup() {
      controller = useImageMenu()
      return () => h('div')
    },
  })
  const plugins = withPinia ? [createPinia(), createAppI18n(['en'])] : [createAppI18n(['en'])]
  const wrapper = mount(Host, { global: { plugins } })
  return { wrapper, controller }
}

function makeMouseEvent(x = 120, y = 240): MouseEvent {
  return new MouseEvent('contextmenu', {
    clientX: x,
    clientY: y,
    bubbles: true,
    cancelable: true,
  })
}

describe('useImageMenu', () => {
  beforeEach(() => {
    exportImageSpy.mockReset()
    exportImageSpy.mockResolvedValue(undefined)
  })

  afterEach(() => {
    setActivePinia(undefined)
    vi.restoreAllMocks()
  })

  it('opens 2 items for bitmaps and 3 for diagrams at client coordinates, skipping unready', () => {
    const { wrapper, controller } = mountMenuHarness()
    const bitmap: ExportImage = { kind: 'bitmap', read: vi.fn() }
    const unreadyEvent = makeMouseEvent(10, 20)
    controller.open(unreadyEvent, bitmap, () => false)
    expect(controller.menu.value).toBeUndefined()
    expect(unreadyEvent.defaultPrevented).toBe(false)

    const bitmapEvent = makeMouseEvent(120, 240)
    controller.open(bitmapEvent, bitmap, () => true)
    expect(bitmapEvent.defaultPrevented).toBe(true)
    expect(controller.menu.value?.x).toBe(120)
    expect(controller.menu.value?.y).toBe(240)
    expect(controller.menu.value?.items).toHaveLength(2)

    const diagram: ExportImage = {
      kind: 'svg',
      svg: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"/>',
      width: 10,
      height: 10,
      background: '#ffffff',
    }
    const diagramEvent = makeMouseEvent(300, 400)
    controller.open(diagramEvent, diagram, () => true)
    expect(controller.menu.value?.items).toHaveLength(3)
    wrapper.unmount()
  })

  it('keeps in-flight export alive on close() and aborts it on cancel() or unmount', async () => {
    const { wrapper, controller } = mountMenuHarness()
    let capturedSignal: AbortSignal | undefined
    exportImageSpy.mockImplementation(
      (_image: ExportImage, _action: ImageAction, signal: AbortSignal) =>
        new Promise<void>(() => {
          capturedSignal = signal
        }),
    )

    const bitmap: ExportImage = { kind: 'bitmap', read: vi.fn() }
    controller.open(makeMouseEvent(), bitmap, () => true)
    const first = controller.menu.value!.items[0]!
    // ContextMenu closes before running the chosen item.
    controller.close()
    first.run()
    expect(controller.menu.value).toBeUndefined()
    expect(capturedSignal?.aborted).toBe(false)

    controller.cancel()
    expect(capturedSignal?.aborted).toBe(true)

    // Unmount also aborts in-flight work.
    controller.open(makeMouseEvent(), bitmap, () => true)
    const item = controller.menu.value!.items[1]!
    controller.close()
    item.run()
    expect(capturedSignal?.aborted).toBe(false)
    wrapper.unmount()
    expect(capturedSignal?.aborted).toBe(true)
  })

  it('reports expired when invalid before run and pushes notice + errorText on failure', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    let controller!: ImageMenuController
    const Host = defineComponent({
      setup() {
        controller = useImageMenu()
        return () => h('div')
      },
    })
    const wrapper = mount(Host, { global: { plugins: [pinia, createAppI18n(['en'])] } })
    const notices = useNoticesStore(pinia)

    let current = true
    const bitmap: ExportImage = { kind: 'bitmap', read: vi.fn() }
    controller.open(makeMouseEvent(), bitmap, () => current)
    const copyItem = controller.menu.value!.items[0]!
    current = false
    controller.close()
    copyItem.run()
    await flushPromises()
    expect(exportImageSpy).not.toHaveBeenCalled()
    expect(controller.errorText.value).toBeTruthy()
    expect(notices.notices).toHaveLength(1)

    let failedSignal: AbortSignal | undefined
    exportImageSpy.mockImplementationOnce(
      (_image: ExportImage, _action: ImageAction, signal: AbortSignal) => {
        failedSignal = signal
        return Promise.reject(new ImageExportError('denied'))
      },
    )
    current = true
    controller.open(makeMouseEvent(), bitmap, () => current)
    controller.menu.value!.items[0]!.run()
    await flushPromises()
    expect(failedSignal?.aborted).toBe(true)
    expect(controller.errorText.value).toBeTruthy()
    expect(notices.notices.length).toBeGreaterThanOrEqual(1)
    wrapper.unmount()
  })

  it('works without Pinia for isolated component tests and updates errorText on failure', async () => {
    const { wrapper, controller } = mountMenuHarness(false)
    exportImageSpy.mockRejectedValueOnce(new ImageExportError('insecure'))
    const bitmap: ExportImage = { kind: 'bitmap', read: vi.fn() }
    controller.open(makeMouseEvent(), bitmap, () => true)
    controller.menu.value!.items[0]!.run()
    await flushPromises()
    expect(controller.errorText.value).toBeTruthy()
    wrapper.unmount()
  })
})
