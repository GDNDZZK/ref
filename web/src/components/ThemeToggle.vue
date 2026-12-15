<script setup lang="ts">
// Sun / moon toggle (ThemeToggle.qml). Hovering anticipates the next theme: dark mode tilts the
// moon, drifts two stars out, and lights a lower-left dawn rim; light mode contracts/dims the sun
// rays and sweeps an upper-right lunar eclipse shadow across the face. Switching plays a
// two-stage sunrise (580ms) or sunset (540ms) morph.
import type { ComponentPublicInstance } from 'vue'
import { onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { toggleTheme, useTheme } from '../composables/useTheme.ts'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'
import CircleButton from './CircleButton.vue'

type MorphPhase = 'idle' | 'sunrise' | 'sunset'

const RAY_COUNT = 8
const RAY_STEP_DEGREES = 360 / RAY_COUNT
const SUNRISE_DURATION_MS = 580
const SUNSET_DURATION_MS = 540

const { t } = useI18n()
const { isDark } = useTheme()
const buttonRef = useTemplateRef<ComponentPublicInstance>('buttonRef')
const phase = ref<MorphPhase>('idle')
let phaseTimer: ReturnType<typeof setTimeout> | undefined

function clearPhaseTimer(): void {
  if (phaseTimer === undefined) return
  clearTimeout(phaseTimer)
  phaseTimer = undefined
}

watch(isDark, (nextDark) => {
  clearPhaseTimer()
  if (prefersReducedMotion()) {
    phase.value = 'idle'
    return
  }
  const nextPhase: MorphPhase = nextDark ? 'sunset' : 'sunrise'
  const duration = nextDark ? SUNSET_DURATION_MS : SUNRISE_DURATION_MS
  phase.value = nextPhase
  phaseTimer = setTimeout(() => {
    phase.value = 'idle'
    phaseTimer = undefined
  }, duration)
})

onBeforeUnmount(clearPhaseTimer)

function onToggleClick(): void {
  const el = buttonRef.value?.$el as HTMLElement | undefined
  const rect = el?.getBoundingClientRect()
  const origin = rect ? { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 } : undefined
  toggleTheme(origin)
}
</script>

<template>
  <CircleButton
    ref="buttonRef"
    class="theme-toggle"
    :class="[{ dark: isDark }, phase !== 'idle' ? `morph-${phase}` : undefined]"
    :label="isDark ? t('theme.switchToLight') : t('theme.switchToDark')"
    :rim-bias-angle="isDark ? 140.4 : -45"
    @click="onToggleClick"
  >
    <span class="glyph">
      <span
        v-for="index in RAY_COUNT"
        :key="index"
        class="spoke"
        :style="{ rotate: `${(index - 1) * RAY_STEP_DEGREES}deg` }"
      >
        <span class="ray" />
      </span>
      <span class="disc" />
      <span class="bite" />
      <span class="star star-1" aria-hidden="true" />
      <span class="star star-2" aria-hidden="true" />
    </span>
  </CircleButton>
</template>

<style scoped>
.theme-toggle {
  --circle-rim: rgb(41 46 92);
  --circle-rim-core: rgb(15 20 46);
  --circle-rim-opacity: 0.45;
  --circle-rim-press-opacity: 0.58;
  --move: var(--motion-slow) var(--motion-emphasis-ease);
  --glyph-light-rot: 0deg;
  --glyph-light-scale: 1;
  --glyph-dark-rot: 0deg;
  --glyph-dark-scale: 1;
  --ray-light-y: 0px;
  --ray-light-opacity: 1;
  --star-opacity-1: 0;
  --star-opacity-2: 0;
  --star-scale: 0;
  view-transition-name: theme-toggle;
}

.theme-toggle.dark {
  --circle-rim: rgb(194 224 255);
  --circle-rim-core: rgb(250 252 255);
  --circle-rim-opacity: 0.82;
  --circle-rim-press-opacity: 0.95;
}

.theme-toggle:not(:disabled):hover {
  --glyph-light-rot: -22deg;
  --glyph-light-scale: 0.96;
  --glyph-dark-rot: -12deg;
  --glyph-dark-scale: 1.08;
  --ray-light-y: 2.5px;
  --ray-light-opacity: 0.52;
  --star-opacity-1: 0.88;
  --star-opacity-2: 0.68;
  --star-scale: 1;
}

.theme-toggle :deep(.glyph-host) {
  position: relative;
  z-index: 2;
}

/* Upper-right lunar eclipse shadow sweep inside the button face on light-mode hover. */
.theme-toggle :deep(.face)::after {
  content: '';
  position: absolute;
  inset: 0;
  z-index: 0;
  border-radius: 50%;
  pointer-events: none;
  opacity: 0;
  transform: translate(18%, -18%) scale(0.85);
  background:
    radial-gradient(circle at 82% 18%, rgb(15 20 46 / 0.42) 0%, rgb(41 46 92 / 0.22) 45%, transparent 78%),
    radial-gradient(circle, transparent 46%, rgb(15 20 46 / 0.16) 100%);
  transition:
    opacity var(--motion-standard) var(--motion-ease),
    transform var(--motion-standard) var(--motion-ease);
}

.theme-toggle.morph-sunrise :deep(.face)::before,
.theme-toggle.morph-sunset :deep(.face)::before {
  opacity: 0;
}

.theme-toggle:not(.dark):not(.morph-sunrise):not(:disabled):hover :deep(.face) {
  box-shadow:
    inset 0 0 0 1px color-mix(in srgb, rgb(41 46 92) 52%, var(--border)),
    1.2px -1.2px 0 0 rgb(15 20 46 / 0.22),
    2.5px -2.5px 9px -2px rgb(41 46 92 / 0.24);
}

.theme-toggle:not(.dark):not(.morph-sunrise):not(:disabled):hover :deep(.face)::after {
  opacity: 1;
  transform: translate(0, 0) scale(1);
}

/* Lower-left cool-white dawn rim glow on dark-mode hover. */
.theme-toggle.dark:not(.morph-sunset):not(:disabled):hover :deep(.face) {
  box-shadow:
    inset 0 0 0 1px color-mix(in srgb, rgb(194 224 255) 46%, var(--border)),
    -1.2px 1.2px 0 0.5px rgb(250 252 255 / 0.52),
    -3px 3px 8px -1px rgb(194 224 255 / 0.48),
    -5px 5px 14px -2px rgb(194 224 255 / 0.28);
}

.glyph {
  position: relative;
  width: 16px;
  height: 16px;
  rotate: var(--glyph-light-rot);
  scale: var(--glyph-light-scale);
  transition:
    rotate 340ms var(--motion-emphasis-ease),
    scale 320ms var(--motion-emphasis-ease);
}

.dark .glyph {
  rotate: var(--glyph-dark-rot);
  scale: var(--glyph-dark-scale);
}

.spoke {
  position: absolute;
  inset: 0;
}

.ray {
  position: absolute;
  left: 7px;
  top: -1px;
  width: 2px;
  height: 4px;
  border-radius: 1px;
  background: var(--text);
  translate: 0 var(--ray-light-y);
  opacity: var(--ray-light-opacity);
  transition:
    translate 320ms var(--motion-emphasis-ease),
    opacity var(--motion-standard) var(--motion-ease);
}

.dark .ray {
  translate: 0 7px;
  opacity: 0;
}

.disc {
  position: absolute;
  left: 50%;
  top: 50%;
  width: 8px;
  height: 8px;
  translate: -50% -50%;
  border-radius: 50%;
  background: var(--text);
  transition:
    width var(--move),
    height var(--move);
}

.dark .disc {
  width: 14px;
  height: 14px;
}

/* Painted in the button's own color, so it reads as a cut-out. */
.bite {
  position: absolute;
  left: 0;
  top: 0;
  width: 11px;
  height: 11px;
  border-radius: 50%;
  background: var(--face);
  translate: 13px -9px;
  scale: 0;
  transition:
    translate var(--move),
    scale var(--move);
}

.dark .bite {
  translate: 6px -2px;
  scale: 1;
}

.star {
  position: absolute;
  left: 0;
  top: 0;
  rotate: 45deg;
  background: var(--text);
  pointer-events: none;
  scale: 0;
  opacity: 0;
  transition:
    translate 320ms var(--motion-emphasis-ease),
    scale var(--motion-standard) var(--motion-ease),
    opacity var(--motion-standard) var(--motion-ease);
}

.star-1 {
  width: 2.8px;
  height: 2.8px;
  border-radius: 0.6px;
  translate: 10.6px 2.2px;
}

.star-2 {
  width: 2px;
  height: 2px;
  border-radius: 0.5px;
  translate: 13px 6px;
}

.theme-toggle.dark:not(:disabled):hover .star-1 {
  translate: 12.2px 0.8px;
  scale: 1;
  opacity: 0.88;
}

.theme-toggle.dark:not(:disabled):hover .star-2 {
  translate: 14.5px 4.8px;
  scale: 1;
  opacity: 0.68;
}

/* Two-stage sunrise (dark -> light, 580ms) and sunset (light -> dark, 540ms). */
.morph-sunrise .glyph,
.morph-sunrise .ray,
.morph-sunrise .disc,
.morph-sunrise .bite,
.morph-sunrise .star,
.morph-sunset .glyph,
.morph-sunset .ray,
.morph-sunset .disc,
.morph-sunset .bite,
.morph-sunset .star {
  transition: none;
}

.morph-sunrise .glyph {
  animation: sunrise-glyph 580ms linear both;
}

.morph-sunrise .ray {
  animation: sunrise-ray 580ms linear both;
}

.morph-sunrise .disc {
  animation: sunrise-disc 580ms linear both;
}

.morph-sunrise .bite {
  animation: sunrise-bite 580ms linear both;
}

.morph-sunrise .star-1 {
  animation: sunrise-star-1 580ms linear both;
}

.morph-sunrise .star-2 {
  animation: sunrise-star-2 580ms linear both;
}

.morph-sunset .glyph {
  animation: sunset-glyph 540ms linear both;
}

.morph-sunset .ray {
  animation: sunset-ray 540ms linear both;
}

.morph-sunset .disc {
  animation: sunset-disc 540ms linear both;
}

.morph-sunset .bite {
  animation: sunset-bite 540ms linear both;
}

.morph-sunset .star-1 {
  animation: sunset-star-1 540ms linear both;
}

.morph-sunset .star-2 {
  animation: sunset-star-2 540ms linear both;
}

@keyframes sunrise-glyph {
  0% {
    rotate: var(--glyph-dark-rot);
    scale: var(--glyph-dark-scale);
  }
  24% {
    rotate: 10.4deg;
    scale: 1;
  }
  46% {
    rotate: 18deg;
    scale: 1;
  }
  72% {
    rotate: calc(12.2deg + var(--glyph-light-rot) * 0.48);
    scale: calc(1 + (var(--glyph-light-scale) - 1) * 0.48);
  }
  100% {
    rotate: var(--glyph-light-rot);
    scale: var(--glyph-light-scale);
  }
}

@keyframes sunrise-ray {
  0%,
  18% {
    translate: 0 7px;
    opacity: 0;
  }
  27% {
    translate: 0 5.7px;
    opacity: calc(var(--ray-light-opacity) * 0.5);
  }
  36% {
    translate: 0 1.7px;
    opacity: var(--ray-light-opacity);
  }
  48% {
    translate: 0 -1.8px;
    opacity: var(--ray-light-opacity);
  }
  72% {
    translate: 0 calc(var(--ray-light-y) * 0.55 - 1.2px);
    opacity: var(--ray-light-opacity);
  }
  100% {
    translate: 0 var(--ray-light-y);
    opacity: var(--ray-light-opacity);
  }
}

@keyframes sunrise-disc {
  0%,
  20% {
    width: 14px;
    height: 14px;
  }
  34% {
    width: 11px;
    height: 11px;
  }
  48%,
  100% {
    width: 8px;
    height: 8px;
  }
}

@keyframes sunrise-bite {
  0% {
    translate: 6px -2px;
    scale: 1;
  }
  12% {
    translate: 9.5px -5.5px;
    scale: 0.5;
  }
  24%,
  100% {
    translate: 13px -9px;
    scale: 0;
  }
}

@keyframes sunrise-star-1 {
  0% {
    translate: 12.2px 0.8px;
    scale: var(--star-scale);
    opacity: var(--star-opacity-1);
  }
  14%,
  100% {
    translate: 12.2px 0.8px;
    scale: 0;
    opacity: 0;
  }
}

@keyframes sunrise-star-2 {
  0% {
    translate: 14.5px 4.8px;
    scale: var(--star-scale);
    opacity: var(--star-opacity-2);
  }
  14%,
  100% {
    translate: 14.5px 4.8px;
    scale: 0;
    opacity: 0;
  }
}

@keyframes sunset-glyph {
  0%,
  15% {
    rotate: var(--glyph-light-rot);
    scale: var(--glyph-light-scale);
  }
  45% {
    rotate: calc((var(--glyph-light-rot) + var(--glyph-dark-rot)) * 0.5);
    scale: calc((var(--glyph-light-scale) + var(--glyph-dark-scale)) * 0.5);
  }
  75%,
  100% {
    rotate: var(--glyph-dark-rot);
    scale: var(--glyph-dark-scale);
  }
}

@keyframes sunset-ray {
  0% {
    translate: 0 var(--ray-light-y);
    opacity: var(--ray-light-opacity);
  }
  15% {
    translate: 0 calc(var(--ray-light-y) * 0.5 + 3.5px);
    opacity: calc(var(--ray-light-opacity) * 0.5);
  }
  30%,
  100% {
    translate: 0 7px;
    opacity: 0;
  }
}

@keyframes sunset-disc {
  0% {
    width: 8px;
    height: 8px;
  }
  15% {
    width: 11px;
    height: 11px;
  }
  30%,
  100% {
    width: 14px;
    height: 14px;
  }
}

@keyframes sunset-bite {
  0%,
  24% {
    translate: 13px -9px;
    scale: 0;
  }
  46% {
    translate: 9.5px -5.5px;
    scale: 0.5;
  }
  68%,
  100% {
    translate: 6px -2px;
    scale: 1;
  }
}

@keyframes sunset-star-1 {
  0%,
  55% {
    translate: 10.6px 2.2px;
    scale: 0;
    opacity: 0;
  }
  100% {
    translate: 12.2px 0.8px;
    scale: var(--star-scale);
    opacity: var(--star-opacity-1);
  }
}

@keyframes sunset-star-2 {
  0%,
  55% {
    translate: 13px 6px;
    scale: 0;
    opacity: 0;
  }
  100% {
    translate: 14.5px 4.8px;
    scale: var(--star-scale);
    opacity: var(--star-opacity-2);
  }
}

@media (prefers-reduced-motion: reduce) {
  .theme-toggle:not(:disabled):hover {
    --glyph-light-rot: 0deg;
    --glyph-light-scale: 1;
    --glyph-dark-rot: 0deg;
    --glyph-dark-scale: 1;
    --ray-light-y: 0px;
    --ray-light-opacity: 1;
    --star-opacity-1: 0;
    --star-opacity-2: 0;
    --star-scale: 0;
  }

  .theme-toggle.dark:not(:disabled):hover .star-1,
  .theme-toggle.dark:not(:disabled):hover .star-2 {
    scale: 0;
    opacity: 0;
  }

  .theme-toggle :deep(.face)::after {
    transform: none;
  }

  .theme-toggle .glyph,
  .theme-toggle .ray,
  .theme-toggle .disc,
  .theme-toggle .bite,
  .theme-toggle .star {
    animation: none;
    transition: none;
  }
}
</style>
