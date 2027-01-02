<script setup lang="ts">
// Modal preview of a goal file recorded in a create_session / resume_session call's meta.
// Read fresh from disk on every open and retry; never cached.
import { computed, onBeforeUnmount, onMounted, ref, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import type { ExportImage } from '../../composables/imageExport.ts'
import { useImageMenu } from '../../composables/useImageMenu.ts'
import { describeError } from '../../errorMessage.ts'
import type { CodeBlock as CodeBlockModel } from '../../model/blocks.ts'
import { formatBytes } from '../../model/format.ts'
import { localImageReader } from '../../model/imagePreviews.ts'
import type { GoalFileContent } from '../../proto/generated'
import { useDialogsStore } from '../../stores/dialogs.ts'
import { useWorkspaceStore } from '../../stores/workspace.ts'
import CodeBlock from '../CodeBlock.vue'
import ContextMenu from '../ContextMenu.vue'
import DialogButton from '../DialogButton.vue'
import ImageLightbox, { type LightboxItem } from '../ImageLightbox.vue'
import ModalDialog from '../ModalDialog.vue'
import RichContent from '../RichContent.vue'

type Phase = 'loading' | 'ready' | 'error'

const MARKDOWN_EXTENSIONS: ReadonlySet<string> = new Set(['md', 'markdown'])

function baseName(path: string): string {
  const parts = path.split(/[\\/]/)
  return parts[parts.length - 1] || path
}

function fileExtension(name: string): string {
  const dot = name.lastIndexOf('.')
  if (dot <= 0 || dot === name.length - 1) return ''
  return name.slice(dot + 1).toLowerCase()
}

const props = defineProps<{
  sessionId: string
  messageId: string
  callId: string
  path: string
}>()

const { t } = useI18n()
const dialogs = useDialogsStore()
const workspace = useWorkspaceStore()

const fileName = computed(() => baseName(props.path))
const extension = computed(() => fileExtension(fileName.value))
const isMarkdown = computed(() => MARKDOWN_EXTENSIONS.has(extension.value))

const phase = ref<Phase>('loading')
const error = ref('')
const file = shallowRef<GoalFileContent | undefined>(undefined)
const imageLoaded = ref(false)
const imageFailed = ref(false)
const lightboxOpen = ref(false)
const lightboxEverOpened = ref(false)
const {
  menu: imageMenu,
  open: openImageMenu,
  close: closeImageMenu,
  cancel: cancelImageMenu,
} = useImageMenu()

let attempt = 0
let unmounted = false

const codeBlock = computed<CodeBlockModel | undefined>(() => {
  const current = file.value
  if (!current || current.type !== 'text' || isMarkdown.value) return undefined
  return {
    key: `goal-file:${props.callId}:${props.path}`,
    kind: 'code',
    messageId: '',
    streaming: false,
    stale: false,
    language: extension.value,
    text: current.text,
  }
})

const dataUrl = computed(() => {
  const current = file.value
  if (!current || current.type !== 'image') return ''
  return `data:${current.image.mime};base64,${current.image.data}`
})

const caption = computed(() => {
  const current = file.value
  if (!current) return ''
  return t('goal.file.onDisk', { size: formatBytes(current.bytes) })
})

const imageExport = computed<ExportImage | undefined>(() => {
  const current = file.value
  if (phase.value !== 'ready' || !current || current.type !== 'image' || imageFailed.value) return undefined
  const { mime, data } = current.image
  if (!mime || !data) return undefined
  return {
    kind: 'bitmap',
    name: fileName.value,
    read: localImageReader({ mime, data }),
  }
})

const lightboxImages = computed<readonly LightboxItem[]>(() => {
  if (!dataUrl.value || !imageExport.value) return []
  return [
    {
      url: dataUrl.value,
      caption: fileName.value,
      exportImage: imageExport.value,
    },
  ]
})

async function load(): Promise<void> {
  const mine = ++attempt
  phase.value = 'loading'
  error.value = ''
  file.value = undefined
  imageLoaded.value = false
  imageFailed.value = false
  lightboxOpen.value = false
  cancelImageMenu()
  try {
    const loaded = await workspace.chat(props.sessionId).goalFile(props.messageId, props.callId, props.path)
    if (unmounted || mine !== attempt) return
    file.value = loaded
    phase.value = 'ready'
  } catch (err) {
    if (unmounted || mine !== attempt) return
    error.value = describeError(err)
    phase.value = 'error'
  }
}

function openLightbox(): void {
  if (!dataUrl.value || imageFailed.value) return
  cancelImageMenu()
  lightboxEverOpened.value = true
  lightboxOpen.value = true
}

function onImageLoad(): void {
  if (file.value?.type === 'image' && !imageFailed.value) {
    imageLoaded.value = true
  }
}

function onImageError(): void {
  imageLoaded.value = false
  imageFailed.value = true
  lightboxOpen.value = false
  cancelImageMenu()
  error.value = t('goal.file.imageDecodeFailed')
  phase.value = 'error'
}

function onImageMenu(event: MouseEvent): void {
  const currentFile = file.value
  const descriptor = imageExport.value
  if (!currentFile || currentFile.type !== 'image' || !descriptor) return
  const img = (event.currentTarget as HTMLElement | null)?.querySelector('img')
  const ready = imageLoaded.value || Boolean(img?.complete && img.naturalWidth > 0)
  if (!ready) return
  const currentAttempt = attempt
  openImageMenu(
    event,
    descriptor,
    () =>
      !unmounted &&
      attempt === currentAttempt &&
      phase.value === 'ready' &&
      !imageFailed.value &&
      file.value === currentFile,
  )
}

onMounted(() => {
  void load()
})

onBeforeUnmount(() => {
  unmounted = true
  cancelImageMenu()
})
</script>

<template>
  <ModalDialog :title="fileName" width="wide" @close="dialogs.close()">
    <div class="goal-file">
      <p class="path">{{ path }}</p>
      <p v-if="phase === 'ready' && file" class="caption">{{ caption }}</p>

      <p v-if="phase === 'loading'" class="loading">{{ t('goal.file.loading') }}</p>

      <div v-else-if="phase === 'error'" class="error" role="alert">
        <div class="error-title">{{ t('goal.file.failed') }}</div>
        <p class="error-message">{{ error }}</p>
      </div>

      <template v-else-if="file">
        <RichContent
          v-if="file.type === 'text' && isMarkdown"
          :text="file.text"
          :key-prefix="`goal-file:${callId}:${path}`"
        />
        <CodeBlock v-else-if="codeBlock" :block="codeBlock" />
        <button
          v-else-if="file.type === 'image'"
          type="button"
          class="image-button"
          :aria-label="t('goal.file.openImage', { name: fileName })"
          @click="openLightbox"
          @contextmenu="onImageMenu"
        >
          <img class="image" :src="dataUrl" :alt="fileName" @load="onImageLoad" @error="onImageError" />
        </button>
      </template>
    </div>

    <ImageLightbox
      v-if="lightboxEverOpened"
      :open="lightboxOpen"
      :images="lightboxImages"
      @close="lightboxOpen = false"
    />
    <ContextMenu
      v-if="imageMenu"
      :x="imageMenu.x"
      :y="imageMenu.y"
      :items="imageMenu.items"
      @close="closeImageMenu"
    />

    <template #footer>
      <DialogButton v-if="phase === 'error'" :label="t('goal.file.retry')" @click="load" />
      <DialogButton kind="primary" :label="t('dialog.close')" @click="dialogs.close()" />
    </template>
  </ModalDialog>
</template>

<style scoped>
.goal-file {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

.path {
  margin: 0;
  color: var(--text-muted);
  font: var(--small-font-size) / 1.4 var(--font-mono);
  overflow-wrap: anywhere;
  user-select: text;
}

.caption {
  margin: -4px 0 0;
  color: var(--text-muted);
  font-size: var(--small-font-size);
}

.loading {
  margin: 24px 0;
  color: var(--text-muted);
  text-align: center;
}

.error {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 12px 14px;
  border: 1px solid var(--warning-border);
  border-radius: var(--radius-small);
  background: var(--warning-surface);
  color: var(--warning-text);
}

.error-title {
  font-weight: 600;
}

.error-message {
  margin: 0;
  font-size: var(--small-font-size);
  line-height: 1.45;
  overflow-wrap: anywhere;
  user-select: text;
}

.image-button {
  display: flex;
  justify-content: center;
  width: 100%;
  padding: 0;
  border: 0;
  background: none;
  cursor: zoom-in;
}

.image-button:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
  border-radius: var(--radius-small);
}

.image {
  display: block;
  max-width: 100%;
  max-height: 60vh;
  object-fit: contain;
  border-radius: var(--radius-small);
}
</style>
