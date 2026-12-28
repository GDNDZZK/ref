// Shared lightbox controller provided by ChatView so ImageThumbs can navigate across all images in a session.

import { inject } from 'vue'
import type { InjectionKey } from 'vue'
import type { ImageRef } from '../model/blocks.ts'
import { formatBytes } from '../model/format.ts'

export interface LightboxController {
  readonly isOpen: boolean
  open(image: ImageRef): void
}

export const imageLightboxKey: InjectionKey<LightboxController> = Symbol('imageLightbox')

export function useImageLightbox(): LightboxController | undefined {
  return inject(imageLightboxKey, undefined)
}

export function imageCaption(image: ImageRef): string {
  return [image.name ?? image.mime, image.size === null ? '' : formatBytes(image.size)]
    .filter(Boolean)
    .join(' · ')
}

export function previewErrorKey(code: string): string {
  switch (code) {
    case 'attachment_missing':
    case 'attachment_damaged':
    case 'image_bridge_required':
    case 'preview_permission':
    case 'preview_redirect':
    case 'preview_timeout':
    case 'preview_busy':
    case 'preview_limit':
    case 'preview_invalid_image':
      return `chat.preview.${code}`
    default:
      return 'chat.preview.preview_unavailable'
  }
}
