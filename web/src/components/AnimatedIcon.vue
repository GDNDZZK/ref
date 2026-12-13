<script lang="ts">
export type AnimatedIconName =
  | 'sidebar'
  | 'sidebar-close'
  | 'split'
  | 'tile-expand'
  | 'tile-collapse'
  | 'plus'
  | 'chat-plus'
  | 'stash'
  | 'folder'
  | 'folder-open'
  | 'bell'
  | 'bell-off'
  | 'unstash'
  | 'retry'
  | 'file-text'
  | 'sliders'
  | 'pencil'
  | 'lock'
  | 'trash'
  | 'close'
  | 'pin'
  | 'arrow-down'

const NATIVE_16_ICONS = new Set<AnimatedIconName>([
  'chat-plus',
  'file-text',
  'pencil',
  'lock',
  'trash',
  'pin',
])
</script>

<script setup lang="ts">
// Hand-crafted multi-part animated SVG icons mirroring GUI IconButton.qml micro-motions.
// Triggered by self-hover or parent interactive containers (.circle, .icon-button, .stash-btn,
// .folder, .icon-btn, .new, .zoom, button) and fully honors prefers-reduced-motion.
import { computed, ref } from 'vue'

const MAX_STASH_COUNT = 9

const props = defineProps<{
  name: AnimatedIconName
  size?: 14 | 16 | 20
  count?: number
  active?: boolean
}>()

const retryTurns = ref(0)

const resolvedSize = computed<14 | 16 | 20>(() => {
  if (props.size) return props.size
  return NATIVE_16_ICONS.has(props.name) ? 16 : 20
})

const hasCount = computed(() => props.name === 'stash' && (props.count ?? 0) > 0)
const countLabel = computed(() => {
  const n = props.count ?? 0
  return n > MAX_STASH_COUNT ? `${MAX_STASH_COUNT}+` : String(n)
})

const dataIcon = computed(() => {
  if (props.name === 'stash' && hasCount.value) return `stash-count-${resolvedSize.value}`
  return `${props.name}-${resolvedSize.value}`
})

// Keep optical stroke crisp at both 16px (1.5px physical) and 20px (2px physical).
const sw20 = computed(() => (resolvedSize.value <= 16 ? 1.85 : 2))
const sw16 = computed(() => (resolvedSize.value >= 20 ? 1.6 : 1.5))

function onClick(): void {
  if (props.name === 'retry') retryTurns.value += 1
}
</script>

<template>
  <span
    class="icon animated-icon"
    :class="[`size-${resolvedSize}`, `name-${name}`, { 'is-active': active, 'has-count': hasCount }]"
    :style="name === 'retry' ? { '--retry-turns': `${retryTurns * 360}deg` } : undefined"
    :data-icon="dataIcon"
    aria-hidden="true"
    @click="onClick"
  >
    <!-- 1. Sidebar (expand preview: divider glides right + persistent '>' glides right) -->
    <svg
      v-if="name === 'sidebar'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <rect
        class="sidebar-fill sidebar-fill-expand"
        x="3.5"
        y="4.5"
        width="3.5"
        height="11"
        rx="1.2"
        stroke="none"
      />
      <rect x="3" y="4" width="14" height="12" rx="2" />
      <path class="sidebar-divider-expand" d="M7 4v12" />
      <path class="sidebar-cue-expand" d="M11 8l2 2-2 2" />
    </svg>

    <!-- 2. Sidebar-Close (collapse preview: wider open panel + '<' glides left) -->
    <svg
      v-else-if="name === 'sidebar-close'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <rect
        class="sidebar-fill sidebar-fill-close"
        x="3.5"
        y="4.5"
        width="5.5"
        height="11"
        rx="1.2"
        stroke="none"
      />
      <rect x="3" y="4" width="14" height="12" rx="2" />
      <path class="sidebar-divider-close" d="M9 4v12" />
      <path class="sidebar-cue-close" d="M14 8l-2 2 2 2" />
    </svg>

    <!-- 3. Split (4 independent tiles spreading outward, or pulling inward when active) -->
    <svg
      v-else-if="name === 'split'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20 * 0.9"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <rect class="split-tile split-tl" x="2.8" y="2.8" width="6.2" height="6.2" rx="1.7" />
      <rect class="split-tile split-tr" x="11" y="2.8" width="6.2" height="6.2" rx="1.7" />
      <rect class="split-tile split-bl" x="2.8" y="11" width="6.2" height="6.2" rx="1.7" />
      <rect class="split-tile split-br" x="11" y="11" width="6.2" height="6.2" rx="1.7" />
    </svg>

    <!-- 4. Tile-Expand (opposing outward diagonal arrows spreading cleanly along 45°) -->
    <svg
      v-else-if="name === 'tile-expand'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="tile-arrow tile-expand-tr">
        <path d="M13 3h4v4M17 3l-5 5" />
      </g>
      <g class="tile-arrow tile-expand-bl">
        <path d="M7 17H3v-4M3 17l5-5" />
      </g>
    </svg>

    <!-- 5. Tile-Collapse (opposing inward diagonal arrows converging toward center) -->
    <svg
      v-else-if="name === 'tile-collapse'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="tile-arrow tile-collapse-tr">
        <path d="M12 4v4h4M17 3l-5 5" />
      </g>
      <g class="tile-arrow tile-collapse-bl">
        <path d="M4 12h4v4M3 17l5-5" />
      </g>
    </svg>

    <!-- 6. Plus (rotates +90° and blooms softly in creation green) -->
    <svg
      v-else-if="name === 'plus'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="plus-glyph">
        <path d="M10 4v12M4 10h12" />
      </g>
    </svg>

    <!-- 7. Chat-Plus (bubble lifts gently; inner '+' rotates +90° and lights up in creation green) -->
    <svg
      v-else-if="name === 'chat-plus'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw16"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="chat-plus-bubble">
        <path
          d="M3.75 2.25h8.5a1.5 1.5 0 0 1 1.5 1.5v6a1.5 1.5 0 0 1-1.5 1.5H8.25l-2.5 2.5v-2.5H3.75a1.5 1.5 0 0 1-1.5-1.5v-6a1.5 1.5 0 0 1 1.5-1.5z"
        />
        <g class="chat-plus-cross">
          <path d="M8.25 4.75v4M6.25 6.75h4" />
        </g>
      </g>
    </svg>

    <!-- 8. Stash (3-layer sandwich tray; embeds count badge when count > 0, capped at 9+) -->
    <svg
      v-else-if="name === 'stash'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20 * 0.9"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <!-- Layer 1: back trapezoidal rim -->
      <path class="stash-stroke" d="M3 11V7l2-4h10l2 4v4" />
      <!-- Layer 2: sandwiched lifting card (session sheet when empty, or numbered card when count > 0) -->
      <g v-if="!hasCount" class="stash-empty-card">
        <rect class="stash-card-bg" x="5.7" y="10.8" width="8.6" height="6.4" rx="1.4" stroke-width="1.45" />
        <path class="stash-card-line" d="M7.7 13.3h4.6" stroke-width="1.25" />
      </g>
      <g v-else class="stash-count-card">
        <rect
          class="stash-count-card-frame"
          :x="countLabel.length > 1 ? 4.4 : 5.2"
          y="5.8"
          :width="countLabel.length > 1 ? 11.2 : 9.6"
          height="9.4"
          rx="1.6"
          stroke-width="1.45"
        />
        <text
          class="stash-count"
          x="10"
          y="10.9"
          text-anchor="middle"
          dominant-baseline="central"
          stroke="none"
          :font-size="countLabel.length > 1 ? 7.2 : 8.4"
          v-text="countLabel"
        />
      </g>
      <!-- Layer 3: front U-notched pocket wall masking lower half of rising card -->
      <path
        v-if="!hasCount"
        class="stash-front-wall stash-stroke"
        d="M3 11h4l1 2h4l1-2h4v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"
      />
      <template v-else>
        <path class="stash-emerging-wall" d="M3 11h4l1 2h4l1-2h4v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />
        <path class="stash-stroke" d="M3 11v4a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-4" />
      </template>
    </svg>

    <!-- 9. Folder / Folder-Open (3-layer physical sandwich: back plate -> rising sheet -> hinged front flap) -->
    <svg
      v-else-if="name === 'folder' || name === 'folder-open'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20 * 0.9"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <!-- Layer 1: tabbed back contour -->
      <path
        class="folder-back"
        d="M3 14.8V5.8A1.8 1.8 0 0 1 4.8 4H8l1.8 2h5.4A1.8 1.8 0 0 1 17 7.8v7a1.8 1.8 0 0 1-1.8 1.8H4.8A1.8 1.8 0 0 1 3 14.8z"
      />
      <!-- Layer 2: rising document sheet -->
      <g class="folder-sheet">
        <rect
          class="folder-sheet-bg"
          x="5.3"
          y="10.2"
          width="9.4"
          height="7.2"
          rx="1.4"
          stroke-width="1.45"
        />
        <path class="folder-sheet-line" d="M7.3 12.6h5.4" stroke-width="1.25" />
        <path class="folder-sheet-line-2" d="M7.3 14.4h3.6" stroke-width="1.25" />
      </g>
      <!-- Layer 3: hinged front flap -->
      <path
        class="folder-flap"
        :class="{ 'is-open-rest': name === 'folder-open' }"
        d="M2.2 10.6h15.6l-1 5a1.5 1.5 0 0 1-1.5 1H4.7a1.5 1.5 0 0 1-1.5-1z"
      />
    </svg>

    <!-- 10. Bell (damped-sine ring + clapper lag + warm amber soundwave arcs) -->
    <svg
      v-else-if="name === 'bell'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20 * 0.94"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="bell-waves" stroke-width="1.35">
        <path d="M2.5 6.4a6.6 6.6 0 0 0 0 5.2" />
        <path d="M17.5 6.4a6.6 6.6 0 0 1 0 5.2" />
      </g>
      <path class="bell-clapper" d="M8 17c1.2.4 2.8.4 4 0" />
      <g class="bell-dome">
        <path d="M5 14V9a5 5 0 0 1 10 0v5M3 14h14" />
      </g>
    </svg>

    <!-- 11. Bell-Off (muted bell + cutout diagonal slash retracting slightly on hover) -->
    <svg
      v-else-if="name === 'bell-off'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20 * 0.94"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="bell-off-body">
        <path d="M5 14V9a5 5 0 0 1 10 0v5M3 14h14M8 17h4" />
      </g>
      <path class="bell-slash-cutout" d="M3.4 3.4l13.2 13.2" :stroke-width="sw20 + 2.1" />
      <path class="bell-slash" d="M3.4 3.4l13.2 13.2" />
    </svg>

    <!-- 12. Unstash (rock-solid open stash tray + buoyant upward restore arrow) -->
    <svg
      v-else-if="name === 'unstash'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <path class="unstash-tray" d="M4 10l-1 2v3a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-3l-1-2" />
      <g class="unstash-arrow">
        <path d="M10 13V3M6 7l4-4 4 4" />
      </g>
    </svg>

    <!-- 13. Retry (circular refresh arrow rotating +45° on hover and +360° on click) -->
    <svg
      v-else-if="name === 'retry'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="retry-glyph">
        <path d="M16 11a6 6 0 1 1-6-6h2" />
        <path d="M10 3l2 2-2 2" />
      </g>
    </svg>

    <!-- 14. File-Text (folded document lifting subtly + staggered config lines breathing) -->
    <svg
      v-else-if="name === 'file-text'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw16"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="file-text-page">
        <path
          d="M3.25 12.25V3.75a1.5 1.5 0 0 1 1.5-1.5h4.5l3.5 3.5v6.5a1.5 1.5 0 0 1-1.5 1.5h-6.5a1.5 1.5 0 0 1-1.5-1.5z"
        />
        <path d="M9.25 2.25v3.5h3.5" />
        <path class="file-line file-line-1" d="M5.75 8.25h4.5" />
        <path class="file-line file-line-2" d="M5.75 10.75h4.5" />
      </g>
    </svg>

    <!-- 15. Sliders (3 staggered spring faders gliding cleanly along rails) -->
    <svg
      v-else-if="name === 'sliders'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20 * 0.9"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <path d="M3 5h14M3 10h14M3 15h14" />
      <circle class="slider-knob slider-knob-1" cx="7" cy="5" r="2" />
      <circle class="slider-knob slider-knob-2" cx="13" cy="10" r="2" />
      <circle class="slider-knob slider-knob-3" cx="7" cy="15" r="2" />
    </svg>

    <!-- 16. Pencil (tilts gently to anticipate renaming + subtle baseline stroke) -->
    <svg
      v-else-if="name === 'pencil'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw16"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <path class="pencil-line" d="M8.5 13.75h5" />
      <path class="pencil-body" d="M9.75 3.25l3 3-7.5 7.5H2.25v-3z" />
    </svg>

    <!-- 17. Lock (padlock shackle lifts slightly when locked+hovered, engages when unlocked+hovered) -->
    <svg
      v-else-if="name === 'lock'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw16"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <path class="lock-shackle" d="M5.75 7.25V5.5a2.25 2.25 0 0 1 4.5 0v1.75" />
      <rect class="lock-body" x="3.75" y="7.25" width="8.5" height="6.5" rx="1.5" />
    </svg>

    <!-- 18. Trash (hinged lid pivoting open -24° on hover in danger red) -->
    <svg
      v-else-if="name === 'trash'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw16 * 0.92"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <path class="trash-body" d="M4.25 4.25v8a1.5 1.5 0 0 0 1.5 1.5h4.5a1.5 1.5 0 0 0 1.5-1.5v-8" />
      <path class="trash-body" d="M6.75 7.25v3.5M9.25 7.25v3.5" />
      <path class="trash-rim" d="M4.25 4.25h7.5" stroke-width="1.2" />
      <g class="trash-lid">
        <path d="M3.25 4.25h9.5M6.25 4.25v-1.5a.75.75 0 0 1 .75-.75h2a.75.75 0 0 1 .75.75v1.5" />
      </g>
    </svg>

    <!-- 19. Close (crossing bars rotating +90° and snapping crisply in danger red) -->
    <svg
      v-else-if="name === 'close'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="close-glyph">
        <path d="M5 5l10 10M15 5l-10 10" />
      </g>
    </svg>

    <!-- 20. Pin (diagonal pushpin rotating upright -45° on hover; embeds into landing slot when active) -->
    <svg
      v-else-if="name === 'pin'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw16"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <path class="pin-slot" d="M5 14.15h6" stroke-width="1.35" />
      <g class="pin-body">
        <path class="pin-needle" d="M6.5 9.5l-4.25 4.25" />
        <path d="M9.75 2.25l4 4-2 1-2.5 2.5v2.5l-5.5-5.5h2.5l2.5-2.5z" />
      </g>
    </svg>

    <!-- 21. Arrow-Down (smooth downward glide for jump-to-latest scroll button) -->
    <svg
      v-else-if="name === 'arrow-down'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <g class="arrow-down-glyph">
        <path d="M10 4v12M5 11l5 5 5-5" />
      </g>
    </svg>
  </span>
</template>

<style scoped>
.animated-icon {
  --hover: 0;
  --ai-accent: currentColor;
  --ai-info: currentColor;
  --ai-success: currentColor;
  --ai-danger: currentColor;
  --ai-warning: currentColor;
  --spring: cubic-bezier(0.22, 1.38, 0.36, 1);
  display: inline-flex;
  flex: none;
  align-items: center;
  justify-content: center;
  line-height: 0;
}

.size-14 {
  width: 14px;
  height: 14px;
}

.size-16 {
  width: 16px;
  height: 16px;
}
.size-20 {
  width: 20px;
  height: 20px;
}

.animated-icon svg {
  display: block;
  overflow: visible;
}

/* --- 1 & 2. Sidebar / Sidebar-Close --- */
.sidebar-fill {
  fill: currentColor;
  transform-box: fill-box;
  transform-origin: left center;
  transition:
    transform 280ms var(--spring),
    opacity var(--motion-standard) var(--motion-ease),
    fill var(--motion-quick) var(--motion-ease);
}

.sidebar-fill-expand {
  fill: var(--ai-accent);
  opacity: calc(0.08 + var(--hover) * 0.14);
  transform: scaleX(calc(1 + var(--hover) * 0.68));
}

.sidebar-fill-close {
  opacity: calc(0.16 - var(--hover) * 0.1);
  transform: scaleX(calc(1 - var(--hover) * 0.5));
}

.sidebar-divider-expand {
  transform: translateX(calc(var(--hover) * 2.4px));
  transition: transform 280ms var(--spring);
}

.sidebar-divider-close {
  transform: translateX(calc(var(--hover) * -2.8px));
  transition: transform 280ms var(--spring);
}

.sidebar-cue-expand {
  stroke: var(--ai-accent);
  transform: translateX(calc(var(--hover) * 1.1px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.sidebar-cue-close {
  stroke: var(--ai-accent);
  transform: translateX(calc(var(--hover) * -1.5px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 3. Split --- */
.split-tile {
  transform-box: fill-box;
  transform-origin: center;
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.split-tl {
  transform: translate(calc(var(--hover) * -1.3px), calc(var(--hover) * -1.3px))
    scale(calc(1 + var(--hover) * 0.05));
}

.split-tr {
  transform: translate(calc(var(--hover) * 1.3px), calc(var(--hover) * -1.3px))
    scale(calc(1 + var(--hover) * 0.05));
}

.split-bl {
  transform: translate(calc(var(--hover) * -1.3px), calc(var(--hover) * 1.3px))
    scale(calc(1 + var(--hover) * 0.05));
}

.split-br {
  transform: translate(calc(var(--hover) * 1.3px), calc(var(--hover) * 1.3px))
    scale(calc(1 + var(--hover) * 0.05));
}

.is-active .split-tl {
  transform: translate(calc(var(--hover) * 0.95px), calc(var(--hover) * 0.95px))
    scale(calc(1 - var(--hover) * 0.04));
}

.is-active .split-tr {
  transform: translate(calc(var(--hover) * -0.95px), calc(var(--hover) * 0.95px))
    scale(calc(1 - var(--hover) * 0.04));
}

.is-active .split-bl {
  transform: translate(calc(var(--hover) * 0.95px), calc(var(--hover) * -0.95px))
    scale(calc(1 - var(--hover) * 0.04));
}

.is-active .split-br {
  transform: translate(calc(var(--hover) * -0.95px), calc(var(--hover) * -0.95px))
    scale(calc(1 - var(--hover) * 0.04));
}

/* --- 4 & 5. Tile-Expand / Tile-Collapse --- */
.tile-arrow {
  stroke: var(--ai-accent);
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.tile-expand-tr {
  transform: translate(calc(var(--hover) * 1.4px), calc(var(--hover) * -1.4px));
}

.tile-expand-bl {
  transform: translate(calc(var(--hover) * -1.4px), calc(var(--hover) * 1.4px));
}

.tile-collapse-tr {
  transform: translate(calc(var(--hover) * -1px), calc(var(--hover) * 1px));
}

.tile-collapse-bl {
  transform: translate(calc(var(--hover) * 1px), calc(var(--hover) * -1px));
}

/* --- 6. Plus --- */
.plus-glyph {
  transform-origin: 10px 10px;
  stroke: var(--ai-success);
  transform: rotate(calc(var(--hover) * 90deg)) scale(calc(1 + var(--hover) * 0.1));
  transition:
    transform 300ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 7. Chat-Plus --- */
.chat-plus-bubble {
  transform-origin: 8px 7.5px;
  transform: translateY(calc(var(--hover) * -0.6px)) scale(calc(1 + var(--hover) * 0.06));
  transition: transform 280ms var(--spring);
}

.chat-plus-cross {
  transform-origin: 8.25px 6.75px;
  stroke: var(--ai-success);
  transform: rotate(calc(var(--hover) * 90deg)) scale(calc(1 + var(--hover) * 0.14));
  transition:
    transform 300ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 8. Stash --- */
.stash-stroke {
  stroke: var(--ai-info);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.stash-empty-card {
  transform-origin: 10px 13px;
  opacity: var(--hover);
  transform: translateY(calc(var(--hover) * -6.4px)) rotate(calc(var(--hover) * -2deg));
  transition:
    transform 300ms var(--spring),
    opacity var(--motion-quick) var(--motion-ease);
}

.stash-card-bg {
  fill: color-mix(in srgb, var(--info) 14%, var(--face, var(--surface)));
  stroke: var(--ai-info);
}

.stash-card-line {
  stroke: var(--ai-info);
  opacity: 0.72;
}

.stash-count-card {
  transform-origin: 10px 10.5px;
  transform: translateY(calc(var(--hover) * -3.5px)) rotate(calc(var(--hover) * -2deg));
  transition: transform 300ms var(--spring);
}

.stash-count-card-frame {
  fill: color-mix(in srgb, var(--info) 14%, var(--face, var(--surface)));
  stroke: var(--ai-info);
  opacity: var(--hover);
  transition:
    opacity var(--motion-standard) var(--motion-ease),
    stroke var(--motion-quick) var(--motion-ease);
}

.stash-count {
  fill: var(--text);
  font-family: var(--font-sans);
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  transition: fill var(--motion-quick) var(--motion-ease);
}

.stash-front-wall {
  fill: var(--face, var(--surface));
}

.stash-emerging-wall {
  fill: var(--face, var(--surface));
  stroke: var(--ai-info);
  opacity: var(--hover);
  transition:
    opacity var(--motion-standard) var(--motion-ease),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 9. Folder / Folder-Open --- */
.folder-back {
  fill: var(--face, var(--surface));
  stroke: var(--ai-info);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.folder-sheet {
  transform-origin: 10px 13px;
  opacity: var(--hover);
  transform: translateY(calc(var(--hover) * -5.8px)) rotate(calc(var(--hover) * -3deg));
  transition:
    transform 300ms var(--spring),
    opacity var(--motion-standard) var(--motion-ease);
}

.folder-sheet-bg {
  fill: color-mix(in srgb, var(--info) 15%, var(--face, var(--surface)));
  stroke: var(--ai-info);
}

.folder-sheet-line {
  stroke: var(--ai-info);
  opacity: 0.78;
}

.folder-sheet-line-2 {
  stroke: var(--ai-info);
  opacity: 0.56;
}

.folder-flap {
  transform-origin: 10px 16.6px;
  fill: var(--face, var(--surface));
  stroke: var(--ai-info);
  opacity: var(--hover);
  transform: scaleX(calc(0.95 + var(--hover) * 0.08)) scaleY(calc(0.88 + var(--hover) * 0.12));
  transition:
    transform 300ms var(--spring),
    opacity var(--motion-quick) var(--motion-ease),
    stroke var(--motion-quick) var(--motion-ease),
    fill var(--motion-quick) var(--motion-ease);
}

.folder-flap.is-open-rest {
  opacity: 1;
  transform: scaleX(calc(0.96 + var(--hover) * 0.08)) scaleY(calc(0.96 + var(--hover) * 0.04));
}

/* --- 10 & 11. Bell / Bell-Off --- */
.bell-dome {
  transform-origin: 10px 4px;
  stroke: var(--ai-warning);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.bell-clapper {
  stroke: var(--ai-warning);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.bell-waves {
  stroke: var(--warning-text);
  opacity: 0;
  transform-origin: 10px 9px;
}

.bell-off-body {
  opacity: calc(0.65 + var(--hover) * 0.16);
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.bell-slash-cutout {
  stroke: var(--face, var(--surface));
  stroke-dasharray: 20;
  stroke-dashoffset: calc(var(--hover) * 3.6);
  transition: stroke-dashoffset 260ms var(--motion-ease);
}

.bell-slash {
  stroke-dasharray: 20;
  stroke-dashoffset: calc(var(--hover) * 3.6);
  transition: stroke-dashoffset 260ms var(--motion-ease);
}

/* --- 12. Unstash --- */
.unstash-tray {
  fill: color-mix(in srgb, var(--info) calc(var(--hover) * 12%), transparent);
  transition: fill var(--motion-quick) var(--motion-ease);
}

.unstash-arrow {
  stroke: var(--ai-info);
  transform: translateY(calc(var(--hover) * -2.1px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 13. Retry --- */
.retry-glyph {
  transform-origin: 10px 11px;
  stroke: var(--ai-warning);
  transform: rotate(calc(var(--retry-turns, 0deg) + var(--hover) * 45deg))
    scale(calc(1 + var(--hover) * 0.08));
  transition:
    transform 420ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 14. File-Text --- */
.file-text-page {
  transform-origin: 8px 8px;
  transform: translateY(calc(var(--hover) * -0.6px)) rotate(calc(var(--hover) * -3.5deg));
  transition: transform 280ms var(--spring);
}

.file-line {
  stroke: var(--ai-info);
  transform-box: fill-box;
  transform-origin: left center;
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.file-line-1 {
  transform: scaleX(calc(1 + var(--hover) * 0.12));
}

.file-line-2 {
  transform: scaleX(calc(1 - var(--hover) * 0.18));
  transition-delay: 35ms;
}

/* --- 15. Sliders --- */
.slider-knob {
  fill: var(--face, var(--surface));
  stroke: var(--ai-accent);
  transition:
    transform 300ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.slider-knob-1 {
  transform: translateX(calc(var(--hover) * 6px));
}

.slider-knob-2 {
  transform: translateX(calc(var(--hover) * -6px));
  transition-delay: 25ms;
}

.slider-knob-3 {
  transform: translateX(calc(var(--hover) * 5px));
  transition-delay: 50ms;
}

/* --- 16. Pencil --- */
.pencil-body {
  transform-origin: 3.5px 12.5px;
  stroke: var(--ai-accent);
  transform: translate(calc(var(--hover) * 0.5px), calc(var(--hover) * -0.7px))
    rotate(calc(var(--hover) * -8deg));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.pencil-line {
  stroke: var(--ai-accent);
  stroke-dasharray: 6;
  stroke-dashoffset: calc(6 - var(--hover) * 6);
  opacity: var(--hover);
  transition:
    stroke-dashoffset 260ms var(--motion-ease),
    opacity var(--motion-quick) var(--motion-ease);
}

/* --- 17. Lock --- */
.lock-shackle {
  transform-origin: 10.25px 7.25px;
  stroke: var(--ai-accent);
  transform: translateY(calc(var(--hover) * 0.65px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.lock-body {
  stroke: var(--ai-accent);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.is-active .lock-shackle {
  transform: translateY(calc(var(--hover) * -1.35px)) rotate(calc(var(--hover) * -10deg));
}

/* --- 18. Trash --- */
.trash-body {
  stroke: var(--ai-danger);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.trash-rim {
  stroke: var(--ai-danger);
  opacity: calc(var(--hover) * 0.55);
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.trash-lid {
  transform-origin: 3.25px 4.25px;
  stroke: var(--ai-danger);
  transform: translateY(calc(var(--hover) * -0.7px)) rotate(calc(var(--hover) * -24deg));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 19. Close --- */
.close-glyph {
  transform-origin: 10px 10px;
  stroke: var(--ai-danger);
  transform: rotate(calc(var(--hover) * 90deg)) scale(calc(1 + var(--hover) * 0.08));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 20. Pin --- */
.pin-slot {
  transform-origin: 8px 14.15px;
  opacity: 0;
  transform: scaleX(0);
  transition:
    transform 280ms var(--spring),
    opacity var(--motion-quick) var(--motion-ease);
}

.is-active .pin-slot {
  opacity: 0.78;
  transform: scaleX(1);
}

.pin-body {
  transform-origin: 8px 8px;
  transform: translateY(calc(var(--hover) * -0.8px)) rotate(calc(var(--hover) * -45deg));
  transition: transform 300ms var(--spring);
}

.is-active .pin-body {
  transform: translateY(calc(0.75px - var(--hover) * 1.1px)) rotate(-45deg);
}

/* --- 21. Arrow-Down --- */
.arrow-down-glyph {
  stroke: var(--ai-accent);
  transform: translateY(calc(var(--hover) * 2.1px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

@media (prefers-reduced-motion: reduce) {
  .is-active .pin-body {
    transform: translateY(0.75px) rotate(-45deg) !important;
  }
}
</style>

<style>
/* Trigger hover micro-motions from self or parent interactive button containers. */
.animated-icon:hover,
.circle:not(:disabled):hover .animated-icon,
.icon-button:not(:disabled):hover .animated-icon,
.stash-btn:not(:disabled):hover .animated-icon,
.folder:not(:disabled):hover .animated-icon,
.icon-btn:not(:disabled):hover .animated-icon,
.new:not(:disabled):hover .animated-icon,
.zoom:not(:disabled):hover .animated-icon,
.card-action:not(:disabled):hover .animated-icon,
.new-group-zone:not(:disabled):hover .animated-icon,
button:not(:disabled):hover .animated-icon {
  --hover: 1;
  --ai-accent: var(--accent-text);
  --ai-info: var(--info-text);
  --ai-success: var(--success-text);
  --ai-danger: var(--danger-text);
  --ai-warning: var(--warning-text);
}

.animated-icon:hover .stash-count,
.stash-btn:not(:disabled):hover .animated-icon .stash-count,
.circle:not(:disabled):hover .animated-icon .stash-count,
button:not(:disabled):hover .animated-icon .stash-count {
  fill: var(--info-text);
}

@keyframes ai-bell-swing {
  0% {
    transform: rotate(0deg);
  }
  16% {
    transform: rotate(17deg);
  }
  34% {
    transform: rotate(-14deg);
  }
  52% {
    transform: rotate(9deg);
  }
  70% {
    transform: rotate(-5deg);
  }
  86% {
    transform: rotate(2deg);
  }
  100% {
    transform: rotate(0deg);
  }
}

@keyframes ai-bell-clapper {
  0% {
    transform: translateX(0);
  }
  20% {
    transform: translateX(1.7px);
  }
  38% {
    transform: translateX(-1.4px);
  }
  56% {
    transform: translateX(0.9px);
  }
  74% {
    transform: translateX(-0.5px);
  }
  100% {
    transform: translateX(0);
  }
}

@keyframes ai-bell-wave {
  0% {
    opacity: 0;
    transform: scale(0.92);
  }
  35% {
    opacity: 0.85;
    transform: scale(1.06);
  }
  100% {
    opacity: 0;
    transform: scale(1.18);
  }
}

.animated-icon:hover .bell-dome,
.circle:not(:disabled):hover .animated-icon .bell-dome,
.icon-button:not(:disabled):hover .animated-icon .bell-dome,
button:not(:disabled):hover .animated-icon .bell-dome {
  animation: ai-bell-swing 660ms var(--motion-ease) 1;
}

.animated-icon:hover .bell-clapper,
.circle:not(:disabled):hover .animated-icon .bell-clapper,
.icon-button:not(:disabled):hover .animated-icon .bell-clapper,
button:not(:disabled):hover .animated-icon .bell-clapper {
  animation: ai-bell-clapper 660ms var(--motion-ease) 1;
}

.animated-icon:hover .bell-waves,
.circle:not(:disabled):hover .animated-icon .bell-waves,
.icon-button:not(:disabled):hover .animated-icon .bell-waves,
button:not(:disabled):hover .animated-icon .bell-waves {
  animation: ai-bell-wave 640ms var(--motion-ease) 1;
}

@media (prefers-reduced-motion: reduce) {
  .animated-icon * {
    animation: none !important;
    transition: none !important;
    transform: none !important;
  }
}
</style>
