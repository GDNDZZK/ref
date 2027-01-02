// Context-menu state and export lifecycle for rendered bitmaps and diagrams.

import { getActivePinia } from 'pinia'
import { onScopeDispose, ref, shallowRef } from 'vue'
import type { Ref, ShallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import type { MenuItem } from '../components/ContextMenu.vue'
import { useNoticesStore } from '../stores/notices.ts'
import {
  exportImage,
  exportImageErrorCode,
  ImageExportError,
  isAbortError,
  type ExportImage,
  type ImageAction,
  type ImageExportErrorCode,
} from './imageExport.ts'

export interface ImageMenuState {
  x: number
  y: number
  items: MenuItem[]
}

export interface ImageMenuController {
  menu: ShallowRef<ImageMenuState | undefined>
  errorText: Ref<string>
  open(event: MouseEvent, image: ExportImage, isCurrent: () => boolean): void
  close(): void
  cancel(): void
}

function errorKeyFor(code: ImageExportErrorCode): string {
  switch (code) {
    case 'insecure':
      return 'chat.imageExport.insecure'
    case 'denied':
      return 'chat.imageExport.denied'
    case 'expired':
      return 'chat.imageExport.expired'
    case 'limit':
      return 'chat.imageExport.limit'
    default:
      return 'chat.imageExport.failed'
  }
}

function guardImage(image: ExportImage, isCurrent: () => boolean): ExportImage {
  if (image.kind !== 'bitmap') return image
  const { name, read } = image
  return {
    kind: 'bitmap',
    name,
    async read(signal: AbortSignal): Promise<Blob> {
      if (!isCurrent()) throw new ImageExportError('expired')
      const blob = await read(signal)
      if (!signal.aborted && !isCurrent()) throw new ImageExportError('expired')
      return blob
    },
  }
}

export function useImageMenu(): ImageMenuController {
  const { t } = useI18n()
  const menu = shallowRef<ImageMenuState | undefined>(undefined)
  const errorText = ref('')
  let activeController: AbortController | undefined
  let disposed = false

  function reportError(code: ImageExportErrorCode): void {
    if (disposed) return
    const message = t(errorKeyFor(code))
    errorText.value = message
    if (getActivePinia()) {
      useNoticesStore().push('error', message)
    }
  }

  function runAction(image: ExportImage, action: ImageAction, isCurrent: () => boolean): void {
    if (disposed) return
    if (!isCurrent()) {
      reportError('expired')
      return
    }
    activeController?.abort()
    const controller = new AbortController()
    activeController = controller
    errorText.value = ''

    const guarded = guardImage(image, isCurrent)
    // Invoke exportImage synchronously inside the click stack so clipboard copy keeps user activation.
    let task: Promise<void>
    try {
      task = exportImage(guarded, action, controller.signal)
    } catch (error) {
      if (!controller.signal.aborted) controller.abort()
      if (activeController === controller) activeController = undefined
      if (!disposed && !isAbortError(error)) {
        const code: ImageExportErrorCode = !isCurrent() ? 'expired' : exportImageErrorCode(error)
        reportError(code)
      }
      return
    }
    void task
      .catch((error: unknown) => {
        if (disposed || controller.signal.aborted || isAbortError(error)) return
        const code: ImageExportErrorCode = !isCurrent() ? 'expired' : exportImageErrorCode(error)
        reportError(code)
      })
      .finally(() => {
        if (!controller.signal.aborted) controller.abort()
        if (activeController === controller) activeController = undefined
      })
  }

  function open(event: MouseEvent, image: ExportImage, isCurrent: () => boolean): void {
    if (disposed || !isCurrent()) return
    event.preventDefault()
    event.stopPropagation()
    errorText.value = ''

    const captured = image
    const items: MenuItem[] =
      captured.kind === 'bitmap'
        ? [
            { label: t('chat.imageExport.copy'), run: () => runAction(captured, 'copy', isCurrent) },
            { label: t('chat.imageExport.save'), run: () => runAction(captured, 'original', isCurrent) },
          ]
        : [
            { label: t('chat.imageExport.copy'), run: () => runAction(captured, 'copy', isCurrent) },
            { label: t('chat.imageExport.savePng'), run: () => runAction(captured, 'png', isCurrent) },
            { label: t('chat.imageExport.saveSvg'), run: () => runAction(captured, 'svg', isCurrent) },
          ]

    menu.value = { x: event.clientX, y: event.clientY, items }
  }

  function close(): void {
    menu.value = undefined
  }

  function cancel(): void {
    menu.value = undefined
    errorText.value = ''
    activeController?.abort()
    activeController = undefined
  }

  onScopeDispose(() => {
    disposed = true
    cancel()
  })

  return { menu, errorText, open, close, cancel }
}
