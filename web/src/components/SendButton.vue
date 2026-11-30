<script setup lang="ts">
// Round send button that morphs into stop while a reply is running (SendButton.qml).
// Stemmed upward send arrow floats gently on hover to anticipate launch, and smoothly morphs
// into a rounded stop square while a reply is running.
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'

const props = defineProps<{ busy: boolean; canSend: boolean }>()
defineEmits<{ click: [] }>()

const { t } = useI18n()
const active = computed(() => props.busy || props.canSend)

const pointerX = ref(0)
const pointerY = ref(0)

function onPointerMove(event: PointerEvent): void {
  if (!active.value) return
  const target = event.currentTarget as HTMLElement | null
  if (!target) return
  const rect = target.getBoundingClientRect()
  if (rect.width <= 0 || rect.height <= 0) return
  const nx = ((event.clientX - rect.left) / rect.width) * 2 - 1
  const ny = ((event.clientY - rect.top) / rect.height) * 2 - 1
  pointerX.value = Math.max(-1, Math.min(1, nx))
  pointerY.value = Math.max(-1, Math.min(1, ny))
}

function onPointerLeave(): void {
  pointerX.value = 0
  pointerY.value = 0
}

const buttonStyle = computed(() => ({
  '--mx': `${pointerX.value.toFixed(3)}px`,
  '--my': `${pointerY.value.toFixed(3)}px`,
}))
</script>

<template>
  <button
    type="button"
    class="send"
    :class="{ busy, active }"
    :style="buttonStyle"
    :aria-label="busy ? t('composer.stop') : t('composer.send')"
    :aria-disabled="!active"
    @pointermove="onPointerMove"
    @pointerleave="onPointerLeave"
    @click="active && $emit('click')"
  >
    <span class="face">
      <span class="glyph-host">
        <span class="arrow" aria-hidden="true">
          <svg
            width="16"
            height="16"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
          >
            <path class="arrow-stem" d="M8 12.2V4.4" />
            <path class="arrow-head" d="M4.2 8.2L8 4.4l3.8 3.8" />
          </svg>
        </span>
        <span class="stop" aria-hidden="true" />
      </span>
    </span>
  </button>
</template>

<style scoped>
.send {
  --mx: 0px;
  --my: 0px;
  --spring: cubic-bezier(0.22, 1.38, 0.36, 1);
  width: 32px;
  height: 32px;
  flex: none;
  border-radius: 50%;
  cursor: default;
}

.send.active {
  cursor: pointer;
}

.face {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  height: 100%;
  border-radius: 50%;
  background: var(--surface-hover);
  color: var(--text-muted);
  transition:
    background-color var(--motion-standard) var(--motion-ease),
    color var(--motion-standard) var(--motion-ease),
    box-shadow var(--motion-quick) var(--motion-ease),
    scale 260ms var(--spring),
    translate 200ms var(--motion-ease);
}

/* Shell mode sets --send-active to its amber. */
.active .face {
  background: var(--send-active, var(--accent));
  color: var(--on-accent);
}

.active:hover .face {
  scale: 1.08;
  translate: calc(var(--mx) * 1.2) calc(var(--my) * 1.2);
  box-shadow:
    0 0 0 1px color-mix(in srgb, var(--send-active, var(--accent)) 28%, transparent),
    0 3px 10px -2px color-mix(in srgb, var(--send-active, var(--accent)) 42%, transparent);
}

.active.busy:hover .face {
  background: var(--danger);
  box-shadow:
    0 0 0 1px color-mix(in srgb, var(--danger) 30%, transparent),
    0 3px 10px -2px color-mix(in srgb, var(--danger) 46%, transparent);
}

.active:active .face {
  scale: 0.88;
  transition-duration: var(--motion-quick);
  transition-timing-function: var(--motion-ease);
}

.glyph-host {
  position: relative;
  width: 16px;
  height: 16px;
  transition: translate 200ms var(--motion-ease);
}

.active:hover .glyph-host {
  translate: calc(var(--mx) * 1.1) calc(var(--my) * 1.1);
}

.arrow,
.stop {
  position: absolute;
  left: 50%;
  top: 50%;
  transition:
    opacity var(--motion-quick) var(--motion-exit-ease),
    scale 280ms var(--spring),
    rotate 280ms var(--spring),
    translate 280ms var(--spring),
    border-radius 240ms var(--motion-ease);
}

.arrow {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  translate: -50% -50%;
}

.arrow svg {
  display: block;
  overflow: visible;
}

.arrow-stem {
  transform-origin: 8px 4.4px;
  transition: transform 280ms var(--spring);
}

.active:not(.busy):hover .arrow {
  translate: -50% calc(-50% - 2px);
  scale: 1.08;
}

.active:not(.busy):hover .arrow-stem {
  transform: scaleY(1.16);
}

.active:not(.busy):active .arrow {
  translate: -50% calc(-50% + 1px);
  scale: 0.92;
}

.stop {
  width: 10px;
  height: 10px;
  margin: -5px 0 0 -5px;
  border-radius: 2.5px;
  background: var(--on-accent);
  opacity: 0;
  scale: 0.5;
  rotate: -90deg;
}

.busy .arrow,
.busy .stop {
  transition-duration: var(--motion-standard);
  transition-timing-function: var(--motion-ease);
}

.busy .arrow {
  opacity: 0;
  scale: 0.5;
  rotate: 45deg;
  translate: -50% calc(-50% - 4px);
}

.busy .stop {
  opacity: 1;
  scale: 1;
  rotate: 0deg;
}

.busy:hover .stop {
  border-radius: 1.5px;
  scale: 1.12;
}

.busy:active .stop {
  scale: 0.88;
}

@media (prefers-reduced-motion: reduce) {
  .active:hover .face,
  .active:active .face,
  .active:hover .glyph-host,
  .active:not(.busy):hover .arrow,
  .active:not(.busy):active .arrow,
  .busy:hover .stop,
  .busy:active .stop {
    scale: 1;
    translate: 0 0;
  }

  .arrow,
  .active:not(.busy):hover .arrow,
  .active:not(.busy):active .arrow {
    translate: -50% -50%;
  }

  .active:not(.busy):hover .arrow-stem {
    transform: none;
  }
}
</style>
