<script setup lang="ts">
// Round surface button; the glyph is the slot (CircleButton.qml). Only the face scales and tracks
// the cursor while the root stays fixed for reliable hit-testing.
// `--face` is a registered color (base.css), so glyphs painted with it follow the hover fade.
import { computed, ref } from 'vue'

export type CircleButtonTone = 'accent' | 'success' | 'danger' | 'warning' | 'info' | 'neutral'

const props = withDefaults(
  defineProps<{
    label: string
    active?: boolean
    tone?: CircleButtonTone
    size?: number
  }>(),
  {
    tone: 'accent',
    size: 34,
  },
)
defineEmits<{ click: [] }>()

const pointerX = ref(0)
const pointerY = ref(0)

function onPointerMove(event: PointerEvent): void {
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
  '--circle-size': `${props.size}px`,
  '--mx': `${pointerX.value.toFixed(3)}px`,
  '--my': `${pointerY.value.toFixed(3)}px`,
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
  --mx: 0px;
  --my: 0px;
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
}

.circle.tone-danger {
  --circle-rim: var(--danger);
}

.circle.tone-warning {
  --circle-rim: var(--warning);
}

.circle.tone-info {
  --circle-rim: var(--info);
}

.circle.tone-neutral {
  --circle-rim: var(--text-muted);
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

.circle:not(:disabled):hover .face {
  scale: 1.06;
  translate: calc(var(--mx) * 1.4) calc(var(--my) * 1.4);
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
  display: flex;
  align-items: center;
  justify-content: center;
  transition:
    scale 260ms var(--motion-emphasis-ease),
    translate 200ms var(--motion-ease);
}

.circle:not(:disabled):hover .glyph-host {
  scale: 1.05;
  translate: calc(var(--mx) * 1.2) calc(var(--my) * 1.2);
}

.circle:not(:disabled):active .glyph-host {
  scale: 0.94;
}

@media (prefers-reduced-motion: reduce) {
  .circle:not(:disabled):hover .face,
  .circle:not(:disabled):active .face,
  .circle:not(:disabled):hover .glyph-host,
  .circle:not(:disabled):active .glyph-host {
    scale: 1;
    translate: 0 0;
  }
}
</style>
