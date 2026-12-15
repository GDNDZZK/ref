<script setup lang="ts">
// Round surface button; the glyph is the slot (CircleButton.qml). Only the face scales and tracks
// the cursor while the root stays fixed for reliable hit-testing.
// `--face` is a registered color (base.css), so glyphs painted with it follow the hover fade.
import { computed, ref, watch } from 'vue'

export type CircleButtonTone = 'accent' | 'success' | 'danger' | 'warning' | 'info' | 'neutral'

const DEFAULT_GLOW_ANGLE = 135

const props = withDefaults(
  defineProps<{
    label: string
    active?: boolean
    tone?: CircleButtonTone
    size?: number
    rimBiasAngle?: number
  }>(),
  {
    tone: 'accent',
    size: 34,
    rimBiasAngle: undefined,
  },
)
defineEmits<{ click: [] }>()

function initialGlowAngle(): number {
  return props.rimBiasAngle !== undefined && Number.isFinite(props.rimBiasAngle)
    ? props.rimBiasAngle
    : DEFAULT_GLOW_ANGLE
}

function shortestAngleDelta(fromDeg: number, toDeg: number): number {
  let delta = toDeg - fromDeg
  while (delta > 180) delta -= 360
  while (delta < -180) delta += 360
  return delta
}

const pointerX = ref(0)
const pointerY = ref(0)
const glowAngle = ref(initialGlowAngle())

function updateGlowAngle(nx: number, ny: number, hovered: boolean): void {
  const mag2 = nx * nx + ny * ny
  let target: number
  if (props.rimBiasAngle !== undefined && Number.isFinite(props.rimBiasAngle)) {
    if (!hovered || mag2 <= 0.01) {
      target = props.rimBiasAngle
    } else {
      const cursorDeg = (Math.atan2(ny, nx) * 180) / Math.PI
      target = props.rimBiasAngle + shortestAngleDelta(props.rimBiasAngle, cursorDeg) * 0.28
    }
  } else {
    if (!hovered || mag2 <= 0.01) return
    target = (Math.atan2(ny, nx) * 180) / Math.PI
  }
  glowAngle.value += shortestAngleDelta(glowAngle.value, target)
}

watch(
  () => props.rimBiasAngle,
  (bias) => {
    if (bias !== undefined && Number.isFinite(bias)) {
      glowAngle.value += shortestAngleDelta(glowAngle.value, bias)
    }
  },
)

function onPointerMove(event: PointerEvent): void {
  const target = event.currentTarget as HTMLElement | null
  if (!target || (target instanceof HTMLButtonElement && target.disabled)) return
  const rect = target.getBoundingClientRect()
  if (rect.width <= 0 || rect.height <= 0) return
  const nx = Math.max(-1, Math.min(1, ((event.clientX - rect.left) / rect.width) * 2 - 1))
  const ny = Math.max(-1, Math.min(1, ((event.clientY - rect.top) / rect.height) * 2 - 1))
  pointerX.value = nx
  pointerY.value = ny
  updateGlowAngle(nx, ny, true)
}

function onPointerLeave(): void {
  pointerX.value = 0
  pointerY.value = 0
  updateGlowAngle(0, 0, false)
}

const buttonStyle = computed(() => ({
  '--circle-size': `${props.size}px`,
  '--mx': `${pointerX.value.toFixed(3)}px`,
  '--my': `${pointerY.value.toFixed(3)}px`,
  '--glow-angle': `${glowAngle.value.toFixed(1)}deg`,
}))
</script>

<template>
  <button
    type="button"
    class="circle"
    :class="[{ active }, `tone-${tone}`]"
    :style="buttonStyle"
    :aria-label="label"
    :aria-pressed="active"
    :title="label"
    @pointermove="onPointerMove"
    @pointerleave="onPointerLeave"
    @click="$emit('click')"
  >
    <span class="face">
      <span class="glyph-host"><slot /></span>
    </span>
  </button>
</template>

<style scoped>
.circle {
  --face: var(--surface);
  --circle-rim: var(--accent);
  --circle-rim-core: var(--accent-text);
  --circle-rim-opacity: 0.36;
  --circle-rim-press-opacity: 0.46;
  --mx: 0px;
  --my: 0px;
  --glow-angle: 135deg;
  position: relative;
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  width: var(--circle-size, 34px);
  height: var(--circle-size, 34px);
  border-radius: 50%;
  color: var(--text-muted);
  transition:
    --face var(--motion-quick) var(--motion-ease),
    color var(--motion-quick) var(--motion-ease);
}

.circle.tone-success {
  --circle-rim: var(--success);
  --circle-rim-core: var(--success-text);
}

.circle.tone-danger {
  --circle-rim: var(--danger);
  --circle-rim-core: var(--danger-text);
}

.circle.tone-warning {
  --circle-rim: var(--warning);
  --circle-rim-core: var(--warning-text);
}

.circle.tone-info {
  --circle-rim: var(--info);
  --circle-rim-core: var(--info-text);
}

.circle.tone-neutral {
  --circle-rim: var(--text-muted);
  --circle-rim-core: var(--text);
}

.circle.active {
  color: var(--accent-text);
}

.circle:not(:disabled):hover {
  --face: var(--surface-hover);
  color: var(--text);
}

.circle.active:not(:disabled):hover {
  color: var(--accent-text);
}

.face {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  height: 100%;
  border-radius: 50%;
  background: var(--face);
  box-shadow:
    inset 0 0 0 1px var(--border),
    0 1px 2px #0000000d;
  transition:
    box-shadow var(--motion-quick) var(--motion-ease),
    scale 260ms var(--motion-emphasis-ease),
    translate 220ms var(--motion-ease);
}

/* Directional crescent rim-light peeking cleanly around the face edge (CircleButton.qml rimCanvas). */
.face::before {
  content: '';
  position: absolute;
  inset: -1px;
  padding: 2px;
  border-radius: 50%;
  pointer-events: none;
  z-index: 1;
  opacity: 0;
  rotate: var(--glow-angle);
  background: conic-gradient(
    from -90deg,
    transparent 0deg 95deg,
    color-mix(in srgb, var(--circle-rim) 28%, transparent) 132deg,
    color-mix(in srgb, var(--circle-rim) 72%, transparent) 162deg,
    color-mix(in srgb, var(--circle-rim-core) 95%, transparent) 180deg,
    color-mix(in srgb, var(--circle-rim) 72%, transparent) 198deg,
    color-mix(in srgb, var(--circle-rim) 28%, transparent) 228deg,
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

.circle:not(:disabled):hover .face::before {
  opacity: var(--circle-rim-opacity);
}

.circle:not(:disabled):active .face::before {
  opacity: var(--circle-rim-press-opacity);
  transition-duration: var(--motion-quick);
}

.circle:not(:disabled):hover .face {
  scale: 1.06;
  translate: calc(var(--mx) * 1.5) calc(var(--my) * 1.5);
  box-shadow:
    inset 0 0 0 1px color-mix(in srgb, var(--circle-rim) 48%, var(--border)),
    0 0 0 1px color-mix(in srgb, var(--circle-rim) 16%, transparent),
    0 3px 10px -2px color-mix(in srgb, var(--circle-rim) 26%, transparent);
}

.circle:not(:disabled):active .face {
  scale: 0.9;
  transition-duration: var(--motion-quick);
  transition-timing-function: var(--motion-ease);
}

.glyph-host {
  position: relative;
  z-index: 2;
  display: flex;
  align-items: center;
  justify-content: center;
  transition:
    scale 260ms var(--motion-emphasis-ease),
    translate 200ms var(--motion-ease);
}

.circle:not(:disabled):hover .glyph-host {
  scale: 1.07;
  translate: calc(var(--mx) * 1.6) calc(var(--my) * 1.6);
}

.circle:not(:disabled):active .glyph-host {
  scale: 0.94;
}

@media (prefers-reduced-motion: reduce) {
  .face::before {
    transition: none;
  }

  .circle:not(:disabled):hover .face,
  .circle:not(:disabled):active .face,
  .circle:not(:disabled):hover .glyph-host,
  .circle:not(:disabled):active .glyph-host {
    scale: 1;
    translate: 0 0;
  }
}
</style>
