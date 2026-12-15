<script setup lang="ts">
// Round send button that morphs into stop while a reply is running (SendButton.qml).
// Bare upward chevron rests at center; when sendable, hover/press extends a launch stem and
// lights a directional crescent rim. Morphs smoothly into a rounded stop square while busy.
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

const DEFAULT_GLOW_ANGLE = -90

const props = defineProps<{ busy: boolean; canSend: boolean }>()
defineEmits<{ click: [] }>()

const { t } = useI18n()
const active = computed(() => props.busy || props.canSend)

const pointerX = ref(0)
const pointerY = ref(0)
const glowAngle = ref(DEFAULT_GLOW_ANGLE)

function shortestAngleDelta(fromDeg: number, toDeg: number): number {
  let delta = toDeg - fromDeg
  while (delta > 180) delta -= 360
  while (delta < -180) delta += 360
  return delta
}

watch(active, (isActive) => {
  if (!isActive) {
    pointerX.value = 0
    pointerY.value = 0
  }
})

function onPointerMove(event: PointerEvent): void {
  if (!active.value) return
  const target = event.currentTarget as HTMLElement | null
  if (!target) return
  const rect = target.getBoundingClientRect()
  if (rect.width <= 0 || rect.height <= 0) return
  const nx = Math.max(-1, Math.min(1, ((event.clientX - rect.left) / rect.width) * 2 - 1))
  const ny = Math.max(-1, Math.min(1, ((event.clientY - rect.top) / rect.height) * 2 - 1))
  pointerX.value = nx
  pointerY.value = ny
  if (nx * nx + ny * ny > 0.01) {
    const rawDeg = (Math.atan2(ny, nx) * 180) / Math.PI
    glowAngle.value += shortestAngleDelta(glowAngle.value, rawDeg)
  }
}

function onPointerLeave(): void {
  pointerX.value = 0
  pointerY.value = 0
}

const buttonStyle = computed(() => ({
  '--mx': `${pointerX.value.toFixed(3)}px`,
  '--my': `${pointerY.value.toFixed(3)}px`,
  '--glow-angle': `${glowAngle.value.toFixed(1)}deg`,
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
            <path class="arrow-head" d="M3.2 10.4L8 5.6l4.8 4.8" />
          </svg>
          <span class="arrow-stem" />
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
  --glow-angle: -90deg;
  --send-rim: var(--send-active, var(--accent));
  --send-rim-core: var(--send-active, var(--accent));
  --send-rim-opacity: 0.42;
  --send-rim-press-opacity: 0.54;
  --spring: cubic-bezier(0.22, 1.38, 0.36, 1);
  width: 32px;
  height: 32px;
  flex: none;
  border-radius: 50%;
  cursor: default;
}

.send.busy {
  --send-rim: var(--danger);
  --send-rim-core: var(--danger-text);
  --send-rim-opacity: 0.56;
  --send-rim-press-opacity: 0.72;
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

/* Directional crescent rim-light peeking around the active face edge (SendButton.qml rimCanvas). */
.face::before {
  content: '';
  position: absolute;
  inset: -1.5px;
  padding: 2px;
  border-radius: 50%;
  pointer-events: none;
  z-index: 1;
  opacity: 0;
  rotate: var(--glow-angle);
  background: conic-gradient(
    from -90deg,
    transparent 0deg 95deg,
    color-mix(in srgb, var(--send-rim) 28%, transparent) 132deg,
    color-mix(in srgb, var(--send-rim) 68%, transparent) 162deg,
    color-mix(in srgb, var(--send-rim-core) 92%, transparent) 180deg,
    color-mix(in srgb, var(--send-rim) 68%, transparent) 198deg,
    color-mix(in srgb, var(--send-rim) 28%, transparent) 228deg,
    transparent 265deg 360deg
  );
  -webkit-mask:
    linear-gradient(#000 0 0) content-box,
    linear-gradient(#000 0 0);
  -webkit-mask-composite: xor;
  mask:
    linear-gradient(#000 0 0) content-box,
    linear-gradient(#000 0 0);
  mask-composite: exclude;
  transition:
    opacity var(--motion-standard) var(--motion-ease),
    rotate 220ms var(--motion-ease);
}

.active:hover .face::before {
  opacity: var(--send-rim-opacity);
}

.active:active .face::before {
  opacity: var(--send-rim-press-opacity);
  transition-duration: var(--motion-quick);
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
  z-index: 2;
  width: 16px;
  height: 16px;
  transition: translate 200ms var(--motion-ease);
}

.active:hover .glyph-host {
  translate: calc(var(--mx) * 1.5) calc(var(--my) * 1.5);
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

/* Short launch stem aligned to the chevron tip cap at (8, 5.6); hidden at rest and extends on hover/press. */
.arrow-stem {
  position: absolute;
  left: 50%;
  top: 4.6px;
  width: 2px;
  height: 0;
  margin-left: -1px;
  border-radius: 1px;
  background: currentColor;
  opacity: 0;
  pointer-events: none;
  transition:
    height 220ms var(--motion-ease),
    opacity var(--motion-quick) var(--motion-ease);
}

.active:not(.busy):hover .arrow {
  translate: -50% calc(-50% - 2.2px);
  scale: 1.08;
}

.active:not(.busy):hover .arrow-stem {
  height: 10.6px;
  opacity: 1;
  transition:
    height 280ms var(--spring),
    opacity var(--motion-quick) var(--motion-ease);
}

.active:not(.busy):active .arrow {
  translate: -50% calc(-50% + 1px);
  scale: 0.9;
}

.active:not(.busy):active .arrow-stem {
  height: 8.6px;
  opacity: 1;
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
  .face::before {
    transition: none;
  }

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

  .active:not(.busy):hover .arrow-stem,
  .active:not(.busy):active .arrow-stem {
    height: 0;
    opacity: 0;
  }
}
</style>
