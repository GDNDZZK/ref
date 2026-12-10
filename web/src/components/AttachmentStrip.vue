<script setup lang="ts">
// Thumbnails of the attached images, above the text in the input box.
import { useI18n } from 'vue-i18n'
import type { Attachment } from '../composer/draft.ts'
import { dataUrl } from '../composer/images.ts'
import AnimatedIcon from './AnimatedIcon.vue'
import Icon from './Icon.vue'

defineProps<{ attachments: readonly Attachment[] }>()
const emit = defineEmits<{ remove: [token: string]; preview: [index: number] }>()

const { t } = useI18n()
</script>

<template>
  <TransitionGroup tag="div" name="thumb" class="strip">
    <div v-for="(attachment, index) in attachments" :key="attachment.token" class="thumb">
      <button
        type="button"
        class="preview-btn"
        :title="attachment.name ?? attachment.token"
        :aria-label="t('composer.attachments.preview', { name: attachment.name ?? attachment.token })"
        @click="emit('preview', index)"
      >
        <img :src="dataUrl(attachment.image)" :alt="attachment.name ?? attachment.token" />
        <span class="hover" aria-hidden="true"><Icon icon="maximize-20" /></span>
      </button>
      <button
        type="button"
        class="remove"
        :title="t('composer.attachments.remove', { name: attachment.name ?? attachment.token })"
        :aria-label="t('composer.attachments.remove', { name: attachment.name ?? attachment.token })"
        @click="emit('remove', attachment.token)"
      >
        <AnimatedIcon name="close" :size="16" class="cross" />
      </button>
    </div>
  </TransitionGroup>
</template>

<style scoped>
.strip {
  --thumb-size: var(--attachment-strip-thumb-size);
  --thumb-gap: var(--attachment-strip-thumb-gap);
  --remove-size: var(--attachment-strip-attachment-remove-size);
  position: relative;
  display: flex;
  gap: var(--thumb-gap);
  overflow-x: auto;
  padding-bottom: var(--thumb-gap);
}

.thumb {
  position: relative;
  flex: none;
  width: var(--thumb-size);
  height: var(--thumb-size);
  border-radius: var(--radius);
  overflow: hidden;
}

.preview-btn {
  position: relative;
  display: block;
  width: 100%;
  height: 100%;
  padding: 0;
  border: 0;
  background: none;
  cursor: zoom-in;
}

.preview-btn::after {
  position: absolute;
  inset: 0;
  background: rgb(0 0 0 / 0.16);
  content: '';
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.hover {
  position: absolute;
  inset: 0;
  z-index: 1;
  display: grid;
  place-items: center;
  color: white;
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.preview-btn:hover::after,
.preview-btn:hover .hover,
.preview-btn:focus-visible::after,
.preview-btn:focus-visible .hover {
  opacity: 1;
}

.preview-btn:focus-visible {
  outline: none;
  box-shadow: inset 0 0 0 2px var(--accent-text);
}

img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.remove {
  position: absolute;
  top: 4px;
  right: 4px;
  z-index: 2;
  display: flex;
  align-items: center;
  justify-content: center;
  width: var(--remove-size);
  height: var(--remove-size);
  border-radius: 50%;
  background: color-mix(
    in srgb,
    var(--background) calc(var(--attachment-strip-remove-background-opacity) * 100%),
    transparent
  );
  color: var(--text);
  opacity: 0;
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.thumb:hover .remove,
.remove:focus-visible {
  opacity: 1;
}

@media (hover: none) {
  .remove {
    opacity: 1;
  }
}

/* A 16px icon drawn at the 8px cross the design asks for. */
.cross {
  scale: 0.5;
}

.thumb-enter-active,
.thumb-move {
  transition:
    opacity var(--motion-standard) var(--motion-ease),
    scale var(--motion-standard) var(--motion-ease),
    translate var(--motion-standard) var(--motion-ease);
}

.thumb-leave-active {
  position: absolute;
  transition:
    opacity var(--motion-quick) var(--motion-ease),
    scale var(--motion-quick) var(--motion-ease);
}

.thumb-enter-from,
.thumb-leave-to {
  opacity: 0;
  scale: var(--attachment-strip-enter-scale);
}
</style>
