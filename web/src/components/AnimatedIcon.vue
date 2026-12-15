<script lang="ts">
export type AnimatedIconName =
  | 'sidebar'
  | 'sidebar-close'
  | 'split'
  | 'tile-expand'
  | 'tile-collapse'
  | 'plus'
  | 'minus'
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
// Hand-crafted multi-part animated SVG icons mirroring GUI IconButton.qml / SessionPane.qml micro-motions.
// Driven by host button pointer/click listeners + rAF physics and CSS spring variables, honoring prefers-reduced-motion.
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'

const MAX_STASH_COUNT = 9

const props = defineProps<{
  name: AnimatedIconName
  size?: 14 | 16 | 20
  count?: number
  active?: boolean
}>()

const rootEl = ref<HTMLElement | null>(null)
const hovered = ref(false)
const pressed = ref(false)
const pointerNormX = ref(0)
const retryTurns = ref(0)

const instanceUid = useId()
const bellMaskId = `ai-bell-mask-${instanceUid}`
const folderClipId = `ai-folder-clip-${instanceUid}`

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

// --- Math & Animation Helpers ---
interface SpringState {
  value: number
  velocity: number
}

interface TweenState {
  active: boolean
  from: number
  to: number
  elapsedMs: number
  durationMs: number
  easing: (t: number) => number
}

function createTween(easing: (t: number) => number): TweenState {
  return { active: false, from: 0, to: 0, elapsedMs: 0, durationMs: 0, easing }
}

function linear(t: number): number {
  return t
}

function easeInOutCubic(t: number): number {
  return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2
}

function easeOutCubic(t: number): number {
  return 1 - Math.pow(1 - t, 3)
}

function smoothstep(edge0: number, edge1: number, x: number): number {
  const t = Math.max(0, Math.min(1, (x - edge0) / (edge1 - edge0)))
  return t * t * (3 - 2 * t)
}

function scheduleRaf(cb: (ts: number) => void): number {
  if (typeof requestAnimationFrame === 'function') {
    return requestAnimationFrame(cb)
  }
  return window.setTimeout(() => cb(Date.now()), 16)
}

function cancelRaf(id: number | null): void {
  if (id === null) return
  if (typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(id)
    return
  }
  if (typeof clearTimeout === 'function') {
    clearTimeout(id)
  }
}

function stepSpring(
  state: SpringState,
  target: number,
  spring: number,
  damping: number,
  epsilon: number,
  dtSec: number,
): boolean {
  const omega = spring * 4.2
  const zeta = damping * 1.9
  const stiffness = omega * omega
  const dampingCoeff = 2 * zeta * omega

  let remaining = Math.min(dtSec, 0.064)
  const maxStep = 0.004
  while (remaining > 0) {
    const h = Math.min(remaining, maxStep)
    const accel = stiffness * (target - state.value) - dampingCoeff * state.velocity
    state.velocity += accel * h
    state.value += state.velocity * h
    remaining -= h
  }

  if (Math.abs(target - state.value) <= epsilon && Math.abs(state.velocity) <= epsilon * 10) {
    state.value = target
    state.velocity = 0
    return false
  }
  return true
}

function startTween(tween: TweenState, from: number, to: number, durationMs: number): void {
  tween.from = from
  tween.to = to
  tween.elapsedMs = 0
  tween.durationMs = durationMs
  tween.active = durationMs > 0 && from !== to
}

function stepTween(tween: TweenState, dtMs: number): { value: number; running: boolean } {
  if (!tween.active) return { value: tween.to, running: false }
  tween.elapsedMs += dtMs
  const raw = tween.durationMs <= 0 ? 1 : Math.min(1, Math.max(0, tween.elapsedMs / tween.durationMs))
  const value = tween.from + (tween.to - tween.from) * tween.easing(raw)
  if (raw >= 1) {
    tween.active = false
    return { value: tween.to, running: false }
  }
  return { value, running: true }
}
// --- 1. Bell / Bell-Off Physics State ---
const bellIsMuted = computed(() => props.name === 'bell-off')
const bellMuteProgress = ref(bellIsMuted.value ? 1 : 0)
const bellRingPhase = ref(1)
const bellHoverVal = ref(0)

const bellMuteTween = createTween(easeInOutCubic)
bellMuteTween.to = bellMuteProgress.value
const bellRingTween = createTween(linear)
bellRingTween.to = 1
const bellHoverSpring: SpringState = { value: 0, velocity: 0 }

function bellHoverTarget(): number {
  if (pressed.value) return -0.2
  return hovered.value ? 1 : 0
}

function bellWaveArcPath(r: number, startAngle: number, endAngle: number): string {
  const x1 = 10 + r * Math.cos(startAngle)
  const y1 = 9 + r * Math.sin(startAngle)
  const x2 = 10 + r * Math.cos(endAngle)
  const y2 = 9 + r * Math.sin(endAngle)
  return `M${x1.toFixed(3)} ${y1.toFixed(3)}A${r.toFixed(3)} ${r.toFixed(3)} 0 0 1 ${x2.toFixed(3)} ${y2.toFixed(3)}`
}

const bellActiveRing = computed(() => bellRingPhase.value < 1 && bellMuteProgress.value < 0.99)
const bellAngle = computed(() => {
  if (!bellActiveRing.value) return 0
  const t = bellRingPhase.value
  const weight = 1 - bellMuteProgress.value
  return Math.sin(3 * Math.PI * t) * Math.pow(1 - t, 1.5) * 20 * weight
})
const bellClapperX = computed(() => {
  if (!bellActiveRing.value) return 0
  const ct = Math.max(0, (bellRingPhase.value - 0.06) / 0.94)
  const weight = 1 - bellMuteProgress.value
  return Math.sin(3 * Math.PI * ct) * Math.pow(1 - ct, 1.4) * 1.4 * weight
})
const bellWaveOpacity = computed(() => {
  if (!bellActiveRing.value) return 0
  return Math.sin(Math.PI * bellRingPhase.value) * (1 - bellMuteProgress.value)
})
const bellWaveRadius = computed(() => 7.2 + (8.6 - 7.2) * bellRingPhase.value)
const bellLeftWavePath = computed(() => bellWaveArcPath(bellWaveRadius.value, Math.PI * 0.86, Math.PI * 1.14))
const bellRightWavePath = computed(() =>
  bellWaveArcPath(bellWaveRadius.value, -Math.PI * 0.14, Math.PI * 0.14),
)
const bellBodyAlpha = computed(() => {
  const mp = Math.max(0, Math.min(1, bellMuteProgress.value))
  const hv = Math.max(0, bellHoverVal.value)
  return Math.max(0, Math.min(1, 1 - 0.35 * mp + 0.15 * mp * hv))
})
const bellSlashFrac = computed(() => {
  const mp = Math.max(0, Math.min(1, bellMuteProgress.value))
  const hv = Math.max(0, bellHoverVal.value)
  return mp * (1 - 0.18 * mp * hv)
})
const bellSlashEndX = computed(() => 3.6 + (16.4 - 3.6) * bellSlashFrac.value)
const bellSlashEndY = computed(() => 3.6 + (16.4 - 3.6) * bellSlashFrac.value)
const isBellRinging = computed(
  () => (props.name === 'bell' || props.name === 'bell-off') && !bellIsMuted.value && bellRingPhase.value < 1,
)

function startBellRing(): void {
  if (bellIsMuted.value) return
  if (prefersReducedMotion()) {
    bellRingTween.active = false
    bellRingTween.to = 1
    bellRingPhase.value = 1
    return
  }
  bellRingPhase.value = 0
  startTween(bellRingTween, 0, 1, 680)
  scheduleAnimation()
}
// --- 2. Pin Physics State ---
const isPinActive = computed(() => props.name === 'pin' && Boolean(props.active))
const pinJustUnpinned = ref(false)
const pinJustPinned = ref(false)
const pinProgress = ref(isPinActive.value ? 1 : 0)
const pinAimT = ref(isPinActive.value ? 1 : 0)
const pinHoverVal = ref(0)
const pinPullPreviewT = ref(0)
const pinTiltX = ref(0)

const pinProgressTween = createTween(linear)
pinProgressTween.to = pinProgress.value
const pinAimSpring: SpringState = { value: pinAimT.value, velocity: 0 }
const pinHoverSpring: SpringState = { value: 0, velocity: 0 }
const pinPullSpring: SpringState = { value: 0, velocity: 0 }
const pinTiltSpring: SpringState = { value: 0, velocity: 0 }

function pinAimTarget(): number {
  return isPinActive.value || (hovered.value && !pinJustUnpinned.value) ? 1 : 0
}

function pinHoverTarget(): number {
  if (pressed.value) return -0.4
  return hovered.value ? 1 : 0
}

function pinPullPreviewTarget(): number {
  return isPinActive.value && hovered.value && !pinJustPinned.value ? 1 : 0
}

function pinTiltTarget(): number {
  return isPinActive.value && hovered.value && !pinJustPinned.value ? pointerNormX.value : 0
}

const pinEmbedT = computed(() => {
  const p = Math.max(0, Math.min(1, pinProgress.value))
  return isPinActive.value ? smoothstep(0.08, 0.88, p) : smoothstep(0.42, 1.0, p)
})
const pinSlotT = computed(() => {
  const p = Math.max(0, Math.min(1, pinProgress.value))
  return isPinActive.value ? smoothstep(0.24, 0.9, p) : smoothstep(0.5, 0.96, p)
})
const pinSlotOpacity = computed(() => (pinSlotT.value > 0.01 ? 0.78 * pinSlotT.value : 0))
const pinSlotPath = computed(() => {
  const w = 6 * pinSlotT.value
  return `M${(8 - w * 0.5).toFixed(3)} 14.15H${(8 + w * 0.5).toFixed(3)}`
})
const pinDy = computed(() => {
  const p = Math.max(0, Math.min(1, pinProgress.value))
  const embed = pinEmbedT.value
  const aim = Math.max(0, Math.min(1.2, pinAimT.value))
  const pull = Math.max(0, Math.min(1.2, pinPullPreviewT.value))
  const impulseY = isPinActive.value
    ? 0.35 * Math.sin(Math.PI * smoothstep(0.62, 1.0, p))
    : -1.7 * Math.sin(Math.PI * smoothstep(0.18, 0.88, 1 - p))
  const aimLiftY = -0.8 * aim * (1 - embed)
  const pinnedHoverY = -1.1 * embed * pull * Math.max(0, pinHoverVal.value)
  return 0.75 * embed + impulseY + aimLiftY + pinnedHoverY
})
const pinAngleDeg = computed(() => {
  const p = Math.max(0, Math.min(1, pinProgress.value))
  const aim = Math.max(0, Math.min(1.2, pinAimT.value))
  const embed = pinEmbedT.value
  const pull = Math.max(0, Math.min(1.2, pinPullPreviewT.value))
  const rotT = isPinActive.value ? smoothstep(0.0, 0.35, p) : smoothstep(0.0, 0.62, p)
  const effectiveRotT = Math.min(1, Math.max(rotT, aim))
  return -45 * effectiveRotT + 14 * pinTiltX.value * embed * pull
})
const pinTipPull = computed(() => {
  const pull = Math.max(0, Math.min(1.2, pinPullPreviewT.value))
  return pinEmbedT.value * pull * Math.max(0, pinHoverVal.value) * 0.65
})
const pinTipX = computed(() => 2.25 + (4.2 - 2.25) * pinEmbedT.value - pinTipPull.value)
const pinTipY = computed(() => 13.75 + (11.8 - 13.75) * pinEmbedT.value + pinTipPull.value)

// --- 3. Folder / Folder-Open Physics State ---
const folderOpen = ref(0)
const folderOpenSpring: SpringState = { value: 0, velocity: 0 }

function folderOpenTarget(): number {
  if (pressed.value) return 0.35
  return hovered.value ? 1 : 0
}

interface Pt {
  x: number
  y: number
}

function roundedPolygonPath(pts: readonly Pt[], radii: readonly number[]): string {
  const n = pts.length
  const t1: Pt[] = []
  const t2: Pt[] = []
  const sweeps: number[] = []
  for (let i = 0; i < n; i++) {
    const prev = pts[(i + n - 1) % n]!
    const curr = pts[i]!
    const next = pts[(i + 1) % n]!
    const r = radii[i]!
    const inDx = prev.x - curr.x
    const inDy = prev.y - curr.y
    const inLen = Math.hypot(inDx, inDy)
    const outDx = next.x - curr.x
    const outDy = next.y - curr.y
    const outLen = Math.hypot(outDx, outDy)
    const ux = inLen > 0 ? inDx / inLen : 0
    const uy = inLen > 0 ? inDy / inLen : 0
    const vx = outLen > 0 ? outDx / outLen : 0
    const vy = outLen > 0 ? outDy / outLen : 0
    const cosAngle = Math.max(-1, Math.min(1, ux * vx + uy * vy))
    const tanHalf = Math.tan(Math.acos(cosAngle) * 0.5)
    const dist = tanHalf > 1e-6 ? Math.min(r / tanHalf, inLen * 0.49, outLen * 0.49) : 0
    t1.push({ x: curr.x + ux * dist, y: curr.y + uy * dist })
    t2.push({ x: curr.x + vx * dist, y: curr.y + vy * dist })
    const cross = (curr.x - prev.x) * (next.y - curr.y) - (curr.y - prev.y) * (next.x - curr.x)
    sweeps.push(cross >= 0 ? 1 : 0)
  }
  const cmds: string[] = [`M${t1[0]!.x.toFixed(3)} ${t1[0]!.y.toFixed(3)}`]
  for (let i = 0; i < n; i++) {
    const r = radii[i]!
    if (i > 0) cmds.push(`L${t1[i]!.x.toFixed(3)} ${t1[i]!.y.toFixed(3)}`)
    cmds.push(`A${r} ${r} 0 0 ${sweeps[i]!} ${t2[i]!.x.toFixed(3)} ${t2[i]!.y.toFixed(3)}`)
  }
  cmds.push('Z')
  return cmds.join('')
}

const folderOv = computed(() => Math.max(0, Math.min(1.25, folderOpen.value)))
const folderSheetAlpha = computed(() => smoothstep(0.14, 0.42, folderOv.value))
const folderSheetY = computed(() => 10.6 + (4.2 - 10.6) * folderOv.value)
const folderSheetRot = computed(() => -3 * folderOv.value)
const folderSheetCenterY = computed(() => folderSheetY.value + 7.6 * 0.5)

const folderFlapTopAlpha = computed(() => smoothstep(0.0, 0.1, folderOv.value))
const folderFlapFillAlpha = computed(() => smoothstep(0.1, 0.24, folderOv.value))
const folderFlapTintPct = computed(() => (10 * Math.min(1, folderOv.value)).toFixed(1))
const folderFlapPath = computed(() => {
  const ov = folderOv.value
  const flR = 1.5
  const fbR = 1.8
  const topY = 8.2 + (10.4 - 8.2) * ov
  if (ov <= 0.1) {
    return (
      `M3 ${(topY + flR).toFixed(3)}` +
      `A${flR} ${flR} 0 0 1 ${(3 + flR).toFixed(3)} ${topY.toFixed(3)}` +
      `H${(17 - flR).toFixed(3)}` +
      `A${flR} ${flR} 0 0 1 17 ${(topY + flR).toFixed(3)}`
    )
  }
  const flare = (1.15 * Math.max(0, ov - 0.1)) / 0.9
  const tlX = 3 - flare
  const trX = 17 + flare
  return roundedPolygonPath(
    [
      { x: tlX, y: topY },
      { x: trX, y: topY },
      { x: 17, y: 16.6 },
      { x: 3, y: 16.6 },
    ],
    [flR, flR, fbR, fbR],
  )
})

// --- 4. Arrow-Down Landing Bar Physics ---
const arrowLandingWidth = ref(2)
const arrowLandingTween = createTween(easeOutCubic)
arrowLandingTween.to = 2

function arrowLandingTarget(): number {
  if (pressed.value) return 13
  return hovered.value ? 11 : 2
}

// --- Unified rAF Animation Driver ---
let rafId: number | null = null
let lastFrameMs: number | null = null

function snapReducedMotionState(): void {
  const muted = bellIsMuted.value
  bellMuteTween.active = false
  bellMuteTween.to = muted ? 1 : 0
  bellMuteProgress.value = bellMuteTween.to
  bellRingTween.active = false
  bellRingTween.to = 1
  bellRingPhase.value = 1
  const bhTarget = bellHoverTarget()
  bellHoverSpring.value = bhTarget
  bellHoverSpring.velocity = 0
  bellHoverVal.value = bhTarget

  const pTarget = isPinActive.value ? 1 : 0
  pinProgressTween.active = false
  pinProgressTween.to = pTarget
  pinProgress.value = pTarget

  const aimTarget = pinAimTarget()
  pinAimSpring.value = aimTarget
  pinAimSpring.velocity = 0
  pinAimT.value = aimTarget

  const phTarget = pinHoverTarget()
  pinHoverSpring.value = phTarget
  pinHoverSpring.velocity = 0
  pinHoverVal.value = phTarget

  const pullTarget = pinPullPreviewTarget()
  pinPullSpring.value = pullTarget
  pinPullSpring.velocity = 0
  pinPullPreviewT.value = pullTarget

  const tiltTarget = pinTiltTarget()
  pinTiltSpring.value = tiltTarget
  pinTiltSpring.velocity = 0
  pinTiltX.value = tiltTarget

  const foTarget = folderOpenTarget()
  folderOpenSpring.value = foTarget
  folderOpenSpring.velocity = 0
  folderOpen.value = foTarget

  const alTarget = arrowLandingTarget()
  arrowLandingTween.active = false
  arrowLandingTween.to = alTarget
  arrowLandingWidth.value = alTarget
}

function tickFrame(now: number): void {
  rafId = null
  const dtMs = lastFrameMs === null ? 16 : Math.max(1, Math.min(64, now - lastFrameMs))
  lastFrameMs = now
  const dtSec = dtMs / 1000

  if (prefersReducedMotion()) {
    snapReducedMotionState()
    lastFrameMs = null
    return
  }

  let running = false

  if (props.name === 'bell' || props.name === 'bell-off') {
    const muteSample = stepTween(bellMuteTween, dtMs)
    bellMuteProgress.value = muteSample.value
    running = running || muteSample.running

    const ringSample = stepTween(bellRingTween, dtMs)
    bellRingPhase.value = ringSample.value
    running = running || ringSample.running

    const hoverBusy = stepSpring(bellHoverSpring, bellHoverTarget(), 5.0, 0.3, 0.005, dtSec)
    bellHoverVal.value = bellHoverSpring.value
    running = running || hoverBusy
  } else if (props.name === 'pin') {
    const pSample = stepTween(pinProgressTween, dtMs)
    pinProgress.value = pSample.value
    running = running || pSample.running

    const aimBusy = stepSpring(pinAimSpring, pinAimTarget(), 4.8, 0.28, 0.004, dtSec)
    pinAimT.value = pinAimSpring.value
    running = running || aimBusy

    const hoverBusy = stepSpring(pinHoverSpring, pinHoverTarget(), 5.0, 0.3, 0.005, dtSec)
    pinHoverVal.value = pinHoverSpring.value
    running = running || hoverBusy

    const pullBusy = stepSpring(pinPullSpring, pinPullPreviewTarget(), 4.8, 0.3, 0.005, dtSec)
    pinPullPreviewT.value = pinPullSpring.value
    running = running || pullBusy

    const tiltBusy = stepSpring(pinTiltSpring, pinTiltTarget(), 4.5, 0.3, 0.005, dtSec)
    pinTiltX.value = pinTiltSpring.value
    running = running || tiltBusy
  } else if (props.name === 'folder' || props.name === 'folder-open') {
    const foBusy = stepSpring(folderOpenSpring, folderOpenTarget(), 4.5, 0.3, 0.004, dtSec)
    folderOpen.value = folderOpenSpring.value
    running = running || foBusy
  } else if (props.name === 'arrow-down') {
    const alSample = stepTween(arrowLandingTween, dtMs)
    arrowLandingWidth.value = alSample.value
    running = running || alSample.running
  }

  if (running) {
    rafId = scheduleRaf(tickFrame)
  } else {
    lastFrameMs = null
  }
}

function scheduleAnimation(): void {
  if (prefersReducedMotion()) {
    snapReducedMotionState()
    return
  }
  if (rafId !== null) return
  rafId = scheduleRaf(tickFrame)
}

function updateArrowLandingTarget(): void {
  if (props.name !== 'arrow-down') return
  const target = arrowLandingTarget()
  if (prefersReducedMotion()) {
    arrowLandingTween.active = false
    arrowLandingTween.to = target
    arrowLandingWidth.value = target
    return
  }
  if (arrowLandingTween.to !== target || (!arrowLandingTween.active && arrowLandingWidth.value !== target)) {
    startTween(arrowLandingTween, arrowLandingWidth.value, target, 260)
    scheduleAnimation()
  }
}

watch(bellIsMuted, (muted) => {
  if (props.name !== 'bell' && props.name !== 'bell-off') return
  const target = muted ? 1 : 0
  if (prefersReducedMotion()) {
    snapReducedMotionState()
    return
  }
  const dist = Math.abs(target - bellMuteProgress.value)
  startTween(bellMuteTween, bellMuteProgress.value, target, Math.max(1, dist * 280))
  if (muted) {
    bellRingTween.active = false
    bellRingTween.to = 1
    bellRingPhase.value = 1
  } else {
    startBellRing()
  }
  scheduleAnimation()
})

watch(isPinActive, (pinning) => {
  if (props.name !== 'pin') return
  if (!pinning && hovered.value) {
    pinJustUnpinned.value = true
    pinJustPinned.value = false
  } else if (pinning) {
    pinJustUnpinned.value = false
    if (hovered.value) pinJustPinned.value = true
  }
  const target = pinning ? 1 : 0
  if (prefersReducedMotion()) {
    snapReducedMotionState()
    return
  }
  const dist = Math.abs(target - pinProgress.value)
  const duration = Math.max(1, dist * (pinning ? 340 : 420))
  startTween(pinProgressTween, pinProgress.value, target, duration)
  scheduleAnimation()
})
const isBellFamily = (n: AnimatedIconName | undefined): boolean => n === 'bell' || n === 'bell-off'
const isFolderFamily = (n: AnimatedIconName | undefined): boolean => n === 'folder' || n === 'folder-open'

watch(
  () => props.name,
  (nextName, prevName) => {
    if (nextName === 'pin' && prevName !== 'pin') {
      const pTarget = props.active ? 1 : 0
      pinProgressTween.active = false
      pinProgressTween.to = pTarget
      pinProgress.value = pTarget
      pinAimSpring.value = pTarget
      pinAimSpring.velocity = 0
      pinAimT.value = pTarget
    }
    if (isBellFamily(nextName) && !isBellFamily(prevName)) {
      const mTarget = nextName === 'bell-off' ? 1 : 0
      bellMuteTween.active = false
      bellMuteTween.to = mTarget
      bellMuteProgress.value = mTarget
    }
    if (isFolderFamily(nextName) && !isFolderFamily(prevName)) {
      const foTarget = folderOpenTarget()
      folderOpenSpring.value = foTarget
      folderOpenSpring.velocity = 0
      folderOpen.value = foTarget
    }
    updateArrowLandingTarget()
    scheduleAnimation()
  },
)

// --- Host Button Event Binding ---
let hostEl: HTMLElement | null = null
let windowListening = false

function isHostDisabled(): boolean {
  if (!hostEl) return false
  if (hostEl instanceof HTMLButtonElement) return hostEl.disabled
  return hostEl.hasAttribute('disabled')
}

function setHovered(next: boolean): void {
  if (next && isHostDisabled()) return
  if (hovered.value === next) return
  hovered.value = next
  if (!next) {
    pinJustUnpinned.value = false
    pinJustPinned.value = false
    pointerNormX.value = 0
  } else if ((props.name === 'bell' || props.name === 'bell-off') && !bellIsMuted.value) {
    startBellRing()
  }
  updateArrowLandingTarget()
  scheduleAnimation()
}

function removeWindowPointerListeners(): void {
  if (!windowListening || typeof window === 'undefined') return
  window.removeEventListener('pointerup', onWindowPointerEnd)
  window.removeEventListener('pointercancel', onWindowPointerEnd)
  windowListening = false
}

function setPressed(next: boolean): void {
  if (pressed.value === next) return
  pressed.value = next
  if (next && !windowListening && typeof window !== 'undefined') {
    window.addEventListener('pointerup', onWindowPointerEnd)
    window.addEventListener('pointercancel', onWindowPointerEnd)
    windowListening = true
  } else if (!next) {
    removeWindowPointerListeners()
  }
  updateArrowLandingTarget()
  scheduleAnimation()
}

function onHostPointerEnter(): void {
  if (isHostDisabled()) return
  setHovered(true)
}

function onHostPointerLeave(): void {
  setHovered(false)
}

function onHostPointerMove(event: PointerEvent): void {
  if (isHostDisabled()) {
    setHovered(false)
    setPressed(false)
    return
  }
  if (!hovered.value) setHovered(true)
  if (props.name !== 'pin' || !hostEl) return
  const rect = hostEl.getBoundingClientRect()
  if (rect.width <= 0 || rect.height <= 0) return
  const nx = ((event.clientX - rect.left) / rect.width) * 2 - 1
  pointerNormX.value = Math.max(-1, Math.min(1, nx))
  scheduleAnimation()
}

function onHostPointerDown(event: PointerEvent): void {
  if (isHostDisabled()) return
  if (event.pointerType === 'mouse' && event.button !== 0) return
  setPressed(true)
}

function onHostPointerUp(): void {
  setPressed(false)
}

function onHostPointerCancel(): void {
  setPressed(false)
}

function onWindowPointerEnd(): void {
  setPressed(false)
}

function onHostClick(): void {
  if (isHostDisabled()) return
  if (props.name === 'retry') {
    retryTurns.value += 1
    return
  }
  if (props.name === 'bell' && !bellIsMuted.value) {
    startBellRing()
  }
}

onMounted(() => {
  const root = rootEl.value
  if (!root) return
  hostEl = root.closest('button') ?? root
  hostEl.addEventListener('pointerenter', onHostPointerEnter)
  hostEl.addEventListener('mouseenter', onHostPointerEnter)
  hostEl.addEventListener('pointerleave', onHostPointerLeave)
  hostEl.addEventListener('mouseleave', onHostPointerLeave)
  hostEl.addEventListener('pointermove', onHostPointerMove)
  hostEl.addEventListener('pointerdown', onHostPointerDown)
  hostEl.addEventListener('pointerup', onHostPointerUp)
  hostEl.addEventListener('pointercancel', onHostPointerCancel)
  hostEl.addEventListener('click', onHostClick)
})

onBeforeUnmount(() => {
  cancelRaf(rafId)
  rafId = null
  removeWindowPointerListeners()
  if (hostEl) {
    hostEl.removeEventListener('pointerenter', onHostPointerEnter)
    hostEl.removeEventListener('mouseenter', onHostPointerEnter)
    hostEl.removeEventListener('pointerleave', onHostPointerLeave)
    hostEl.removeEventListener('mouseleave', onHostPointerLeave)
    hostEl.removeEventListener('pointermove', onHostPointerMove)
    hostEl.removeEventListener('pointerdown', onHostPointerDown)
    hostEl.removeEventListener('pointerup', onHostPointerUp)
    hostEl.removeEventListener('pointercancel', onHostPointerCancel)
    hostEl.removeEventListener('click', onHostClick)
    hostEl = null
  }
})
</script>

<template>
  <span
    ref="rootEl"
    class="icon animated-icon"
    :class="[
      `size-${resolvedSize}`,
      `name-${name}`,
      {
        'is-active': active,
        'is-hovered': hovered,
        'is-pressed': pressed,
        'is-muted': bellIsMuted,
        'is-ringing': isBellRinging,
        'has-count': hasCount,
      },
    ]"
    :style="name === 'retry' ? { '--retry-turns': `${retryTurns * 360}deg` } : undefined"
    :data-icon="dataIcon"
    aria-hidden="true"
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

    <!-- 4. Tile-Expand (opposing outward diagonal arrows with differential tip/tail stretch) -->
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
      <path class="tile-arrow tile-expand-tr-tip" d="M13 3h4v4" />
      <path class="tile-arrow tile-expand-tr-tail" d="M17 3l-5 5" />
      <path class="tile-arrow tile-expand-bl-tip" d="M7 17H3v-4" />
      <path class="tile-arrow tile-expand-bl-tail" d="M3 17l5-5" />
    </svg>

    <!-- 5. Tile-Collapse (opposing inward diagonal arrows with differential tip/tail convergence) -->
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
      <path class="tile-arrow tile-collapse-tr-tip" d="M12 4v4h4" />
      <path class="tile-arrow tile-collapse-tr-tail" d="M17 3l-5 5" />
      <path class="tile-arrow tile-collapse-bl-tip" d="M4 12h4v4" />
      <path class="tile-arrow tile-collapse-bl-tail" d="M3 17l5-5" />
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

    <!-- 7. Minus (horizontal bar sliding downward toward the bottom edge on hover, pulling back on press) -->
    <svg
      v-else-if="name === 'minus'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <path class="minus-glyph" d="M3.75 10h12.5" />
    </svg>

    <!-- 8. Chat-Plus (bubble lifts gently; inner '+' rotates +90° and lights up in creation green) -->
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

    <!-- 9. Stash (3-layer sandwich tray; embeds count badge when count > 0, capped at 9+) -->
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

    <!-- 10. Folder / Folder-Open (unified 3-layer physical sandwich with clipPath & trapezoidal perspective flap) -->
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
      <defs>
        <clipPath :id="folderClipId">
          <rect x="-4" y="-4" width="28" height="20.4" />
        </clipPath>
      </defs>
      <!-- Layer 1: tabbed back contour -->
      <path
        class="folder-back"
        d="M3 14.8V5.8A1.8 1.8 0 0 1 4.8 4H8l1.8 2h5.4A1.8 1.8 0 0 1 17 7.8v7a1.8 1.8 0 0 1-1.8 1.8H4.8A1.8 1.8 0 0 1 3 14.8z"
      />
      <!-- Layer 2: rising document sheet clipped strictly above y = 16.4 -->
      <g :clip-path="`url(#${folderClipId})`">
        <g
          v-if="folderSheetAlpha > 0.01"
          class="folder-sheet"
          :opacity="folderSheetAlpha"
          :transform="`rotate(${folderSheetRot.toFixed(3)} 10 ${folderSheetCenterY.toFixed(3)})`"
        >
          <rect
            class="folder-sheet-bg"
            x="5.3"
            :y="folderSheetY"
            width="9.4"
            height="7.6"
            rx="1.4"
            stroke-width="1.45"
          />
          <path
            class="folder-sheet-line"
            :d="`M7.3 ${(folderSheetY + 2.3).toFixed(3)}H12.7`"
            stroke-width="1.25"
          />
          <path
            class="folder-sheet-line-2"
            :d="`M7.3 ${(folderSheetY + 4.1).toFixed(3)}H11.1`"
            stroke-width="1.25"
          />
        </g>
      </g>
      <!-- Layer 3: bottom-hinged perspective trapezoidal front flap -->
      <path
        v-if="folderOv > 0.1 && folderFlapFillAlpha > 0.005"
        class="folder-flap-bg"
        :d="folderFlapPath"
        :style="{
          fill: `color-mix(in srgb, var(--info) ${folderFlapTintPct}%, var(--face, var(--surface)))`,
          fillOpacity: folderFlapFillAlpha,
        }"
        stroke="none"
      />
      <path
        v-if="folderOv > 0.005"
        class="folder-flap"
        :d="folderFlapPath"
        :stroke-opacity="folderOv <= 0.1 ? folderFlapTopAlpha : 1"
        fill="none"
      />
    </svg>

    <!-- 11. Bell / Bell-Off (unified single SVG morph with damped-sine ring, expanding arcs & mask cutout slash) -->
    <svg
      v-else-if="name === 'bell' || name === 'bell-off'"
      :width="resolvedSize"
      :height="resolvedSize"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      :stroke-width="sw20 * 0.94"
      stroke-linecap="round"
      stroke-linejoin="round"
    >
      <defs>
        <mask :id="bellMaskId" maskUnits="userSpaceOnUse" x="-4" y="-4" width="28" height="28">
          <rect x="-4" y="-4" width="28" height="28" fill="white" />
          <line
            v-if="bellMuteProgress > 0.01"
            x1="3.6"
            y1="3.6"
            :x2="bellSlashEndX"
            :y2="bellSlashEndY"
            stroke="black"
            :stroke-width="sw20 * 0.94 + 2.2"
            stroke-linecap="round"
            :stroke-opacity="Math.min(1, bellMuteProgress * 1.4)"
          />
        </mask>
      </defs>
      <g class="bell-waves" stroke-width="1.35" :style="{ opacity: bellWaveOpacity }">
        <path :d="bellLeftWavePath" />
        <path :d="bellRightWavePath" />
      </g>
      <g :mask="bellMuteProgress > 0.01 ? `url(#${bellMaskId})` : undefined" :opacity="bellBodyAlpha">
        <path
          class="bell-clapper"
          d="M8 17c1.2.4 2.8.4 4 0"
          :transform="`translate(${bellClapperX.toFixed(3)} 0)`"
        />
        <g class="bell-dome" :transform="`rotate(${bellAngle.toFixed(3)} 10 3.2)`">
          <path d="M5 14V9a5 5 0 0 1 10 0v5M3 14h14" />
        </g>
      </g>
      <line
        v-if="bellMuteProgress > 0.01"
        class="bell-slash"
        x1="3.6"
        y1="3.6"
        :x2="bellSlashEndX"
        :y2="bellSlashEndY"
        :stroke-opacity="Math.min(1, bellMuteProgress * 1.25)"
      />
    </svg>

    <!-- 12. Unstash (rock-solid open stash tray + buoyant upward restore arrow with differential tip/tail lift) -->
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
      <path class="unstash-arrow-tail" d="M10 13V3" />
      <path class="unstash-arrow-tip" d="M6 7l4-4 4 4" />
    </svg>

    <!-- 13. Retry (circular refresh arrow rotating +45° on hover and +360° on host button click) -->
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

    <!-- 15. Sliders (3 staggered spring faders gliding cleanly along rails, converging on press) -->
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

    <!-- 18. Trash (hinged lid pivoting open -24° on hover, 0.35 on press in danger red) -->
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

    <!-- 19. Close (crossing bars rotating +90° and snapping crisply in danger red; 0.88 scale on press) -->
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

    <!-- 20. Pin (physics-driven diagonal pushpin with justUnpinned hysteresis, needle embed & cursor tilt) -->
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
      <path class="pin-slot" :d="pinSlotPath" stroke-width="1.35" :stroke-opacity="pinSlotOpacity" />
      <g
        class="pin-body"
        :transform="`translate(0 ${pinDy.toFixed(3)}) rotate(${pinAngleDeg.toFixed(3)} 8 8)`"
      >
        <path class="pin-needle" :d="`M6.5 9.5L${pinTipX.toFixed(3)} ${pinTipY.toFixed(3)}`" />
        <path d="M9.75 2.25l4 4-2 1-2.5 2.5v2.5l-5.5-5.5h2.5l2.5-2.5z" />
      </g>
    </svg>

    <!-- 21. Arrow-Down (Chevron + bottom landing touch-down bar mirroring SessionPane.qml jumpToEnd) -->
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
      <path class="arrow-down-glyph" d="M5.2 7.6L10 12.4L14.8 7.6" />
      <rect
        class="arrow-down-landing"
        :x="10 - arrowLandingWidth * 0.5"
        y="16"
        :width="arrowLandingWidth"
        height="2"
        rx="1"
        stroke="none"
      />
    </svg>
  </span>
</template>

<style scoped>
.animated-icon {
  --hover: 0;
  --pressed: 0;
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
  opacity: calc(0.08 + var(--hover) * (1 - var(--pressed)) * 0.14);
  transform: scaleX(calc(1 + var(--pressed) * 0.286 + (1 - var(--pressed)) * var(--hover) * 0.68));
}

.sidebar-fill-close {
  opacity: calc(0.16 - var(--hover) * (1 - var(--pressed)) * 0.1);
  transform: scaleX(calc(1 - var(--pressed) * 0.29 - (1 - var(--pressed)) * var(--hover) * 0.5));
}

.sidebar-divider-expand {
  transform: translateX(calc(var(--pressed) * 1px + (1 - var(--pressed)) * var(--hover) * 2.4px));
  transition: transform 280ms var(--spring);
}

.sidebar-divider-close {
  transform: translateX(calc(var(--pressed) * -1.6px + (1 - var(--pressed)) * var(--hover) * -2.8px));
  transition: transform 280ms var(--spring);
}

.sidebar-cue-expand {
  stroke: var(--ai-accent);
  transform: translateX(calc((var(--pressed) * -0.25 + (1 - var(--pressed)) * var(--hover)) * 1.1px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.sidebar-cue-close {
  stroke: var(--ai-accent);
  transform: translateX(calc((var(--pressed) * -0.25 + (1 - var(--pressed)) * var(--hover)) * -1.5px));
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
  transform: translate(calc(var(--hover) * -1.6px), calc(var(--hover) * -1.6px))
    scale(calc(1 + var(--hover) * 0.06));
}

.split-tr {
  transform: translate(calc(var(--hover) * 1.6px), calc(var(--hover) * -1.6px))
    scale(calc(1 + var(--hover) * 0.06));
}

.split-bl {
  transform: translate(calc(var(--hover) * -1.6px), calc(var(--hover) * 1.6px))
    scale(calc(1 + var(--hover) * 0.06));
}

.split-br {
  transform: translate(calc(var(--hover) * 1.6px), calc(var(--hover) * 1.6px))
    scale(calc(1 + var(--hover) * 0.06));
}

.is-active .split-tl {
  transform: translate(calc(var(--hover) * 1.2px), calc(var(--hover) * 1.2px))
    scale(calc(1 - var(--hover) * 0.04));
}

.is-active .split-tr {
  transform: translate(calc(var(--hover) * -1.2px), calc(var(--hover) * 1.2px))
    scale(calc(1 - var(--hover) * 0.04));
}

.is-active .split-bl {
  transform: translate(calc(var(--hover) * 1.2px), calc(var(--hover) * -1.2px))
    scale(calc(1 - var(--hover) * 0.04));
}

.is-active .split-br {
  transform: translate(calc(var(--hover) * -1.2px), calc(var(--hover) * -1.2px))
    scale(calc(1 - var(--hover) * 0.04));
}

/* --- 4 & 5. Tile-Expand / Tile-Collapse --- */
.tile-arrow {
  stroke: var(--ai-accent);
  --tile-hv: calc(var(--pressed) * -0.35 + (1 - var(--pressed)) * var(--hover));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.tile-expand-tr-tip {
  transform: translate(calc(var(--tile-hv) * 1.45px), calc(var(--tile-hv) * -1.45px));
}

.tile-expand-tr-tail {
  transform-origin: 17px 3px;
  transform: translate(calc(var(--tile-hv) * 1.45px), calc(var(--tile-hv) * -1.45px))
    scale(calc(1 + var(--tile-hv) * 0.2));
}

.tile-expand-bl-tip {
  transform: translate(calc(var(--tile-hv) * -1.45px), calc(var(--tile-hv) * 1.45px));
}

.tile-expand-bl-tail {
  transform-origin: 3px 17px;
  transform: translate(calc(var(--tile-hv) * -1.45px), calc(var(--tile-hv) * 1.45px))
    scale(calc(1 + var(--tile-hv) * 0.2));
}

.tile-collapse-tr-tip {
  transform: translate(calc(var(--tile-hv) * -0.95px), calc(var(--tile-hv) * 0.95px));
}

.tile-collapse-tr-tail {
  transform-origin: 12px 8px;
  transform: translate(calc(var(--tile-hv) * -0.95px), calc(var(--tile-hv) * 0.95px))
    scale(calc(1 - var(--tile-hv) * 0.06));
}

.tile-collapse-bl-tip {
  transform: translate(calc(var(--tile-hv) * 0.95px), calc(var(--tile-hv) * -0.95px));
}

.tile-collapse-bl-tail {
  transform-origin: 8px 12px;
  transform: translate(calc(var(--tile-hv) * 0.95px), calc(var(--tile-hv) * -0.95px))
    scale(calc(1 - var(--tile-hv) * 0.06));
}

/* --- 6. Plus --- */
.plus-glyph {
  transform-origin: 10px 10px;
  stroke: var(--ai-success);
  transform: rotate(calc(var(--hover) * 90deg))
    scale(calc(var(--pressed) * 0.92 + (1 - var(--pressed)) * (1 + var(--hover) * 0.14)));
  transition:
    transform 300ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 7. Minus --- */
.minus-glyph {
  transform-origin: 10px 10px;
  transform: translateY(calc((var(--pressed) * -0.25 + (1 - var(--pressed)) * var(--hover)) * 3.5px))
    scaleX(calc(1 - var(--pressed) * 0.08));
  transition: transform 280ms var(--spring);
}

/* --- 8. Chat-Plus --- */
.chat-plus-bubble {
  transform-origin: 8px 7.5px;
  transform: translateY(calc(var(--hover) * (1 - var(--pressed)) * -0.6px))
    scale(calc(var(--pressed) * 0.94 + (1 - var(--pressed)) * (1 + var(--hover) * 0.06)));
  transition: transform 280ms var(--spring);
}

.chat-plus-cross {
  transform-origin: 8.25px 6.75px;
  stroke: var(--ai-success);
  transform: rotate(calc(var(--hover) * 90deg))
    scale(calc(var(--pressed) * 0.92 + (1 - var(--pressed)) * (1 + var(--hover) * 0.14)));
  transition:
    transform 300ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 9. Stash --- */
.animated-icon.name-stash {
  --stash-lift: calc(var(--pressed) * 0.3 + (1 - var(--pressed)) * var(--hover));
}

.stash-stroke {
  stroke: var(--ai-info);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.stash-empty-card {
  transform-origin: 10px 13px;
  opacity: var(--stash-lift);
  transform: translateY(calc(var(--stash-lift) * -6.4px)) rotate(calc(var(--stash-lift) * -2deg));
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
  transform: translateY(calc(var(--stash-lift) * -3.5px)) rotate(calc(var(--stash-lift) * -2deg));
  transition: transform 300ms var(--spring);
}

.stash-count-card-frame {
  fill: color-mix(in srgb, var(--info) 14%, var(--face, var(--surface)));
  stroke: var(--ai-info);
  opacity: var(--stash-lift);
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
  opacity: var(--stash-lift);
  transition:
    opacity var(--motion-standard) var(--motion-ease),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 10. Folder / Folder-Open --- */
.folder-back {
  fill: var(--face, var(--surface));
  stroke: var(--ai-info);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.folder-sheet-bg {
  fill: color-mix(in srgb, var(--info) 16%, var(--face, var(--surface)));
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
  stroke: var(--ai-info);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

/* --- 11. Bell / Bell-Off --- */
.bell-dome {
  stroke: var(--ai-warning);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.bell-clapper {
  stroke: var(--ai-warning);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.is-muted .bell-dome,
.is-muted .bell-clapper {
  stroke: currentColor;
}

.bell-waves {
  stroke: var(--warning-text);
}

.bell-slash {
  stroke: currentColor;
}

/* --- 12. Unstash --- */
.animated-icon.name-unstash {
  --unstash-lift: calc(var(--pressed) * -0.25 + (1 - var(--pressed)) * var(--hover));
}

.unstash-tray {
  fill: color-mix(in srgb, var(--info) calc(var(--hover) * (1 - var(--pressed)) * 12%), transparent);
  transition: fill var(--motion-quick) var(--motion-ease);
}

.unstash-arrow-tip {
  stroke: var(--ai-info);
  transform: translateY(calc(var(--unstash-lift) * -2.1px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.unstash-arrow-tail {
  stroke: var(--ai-info);
  transform-origin: 10px 3px;
  transform: translateY(calc(var(--unstash-lift) * -2.1px)) scaleY(calc(1 + var(--unstash-lift) * 0.065));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 13. Retry --- */
.retry-glyph {
  transform-origin: 10px 11px;
  stroke: var(--ai-warning);
  transform: rotate(calc(var(--retry-turns, 0deg) + var(--hover) * 45deg))
    scale(calc(var(--pressed) * 0.94 + (1 - var(--pressed)) * (1 + var(--hover) * 0.08)));
  transition:
    transform 420ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 14. File-Text --- */
.file-text-page {
  transform-origin: 8px 8px;
  --ft-hv: calc(var(--pressed) * -0.25 + (1 - var(--pressed)) * var(--hover));
  transform: translateY(calc(var(--ft-hv) * -0.6px)) rotate(calc(var(--ft-hv) * -3.5deg));
  transition: transform 280ms var(--spring);
}

.file-line {
  stroke: var(--ai-info);
  transform-box: fill-box;
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.file-line-1 {
  transform-origin: center;
  transform: scaleX(calc(1 + var(--hover) * 0.155));
}

.file-line-2 {
  transform-origin: left center;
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
  transform: translateX(calc(var(--pressed) * 3.5px + (1 - var(--pressed)) * var(--hover) * 6px));
}

.slider-knob-2 {
  transform: translateX(calc(var(--pressed) * -3.5px + (1 - var(--pressed)) * var(--hover) * -6px));
  transition-delay: 25ms;
}

.slider-knob-3 {
  transform: translateX(calc(var(--pressed) * 3px + (1 - var(--pressed)) * var(--hover) * 5px));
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
.animated-icon.name-trash {
  --trash-open: calc(var(--pressed) * 0.35 + (1 - var(--pressed)) * var(--hover));
}

.trash-body {
  stroke: var(--ai-danger);
  transition: stroke var(--motion-quick) var(--motion-ease);
}

.trash-rim {
  stroke: var(--ai-danger);
  opacity: calc(var(--trash-open) * 0.55);
  transition: opacity var(--motion-quick) var(--motion-ease);
}

.trash-lid {
  transform-origin: 3.25px 4.25px;
  stroke: var(--ai-danger);
  transform: translateY(calc(var(--trash-open) * -0.7px)) rotate(calc(var(--trash-open) * -24deg));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 19. Close --- */
.close-glyph {
  transform-origin: 10px 10px;
  stroke: var(--ai-danger);
  transform: rotate(calc(var(--hover) * 90deg))
    scale(calc(var(--pressed) * 0.88 + (1 - var(--pressed)) * (1 + var(--hover) * 0.08)));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

/* --- 20. Arrow-Down --- */
.arrow-down-glyph {
  stroke: var(--ai-accent);
  transform: translateY(calc(var(--pressed) * 3.2px + (1 - var(--pressed)) * var(--hover) * 1.8px));
  transition:
    transform 280ms var(--spring),
    stroke var(--motion-quick) var(--motion-ease);
}

.arrow-down-landing {
  --landing-engaged: max(var(--hover), var(--pressed));
  fill: var(--ai-accent);
  opacity: calc(var(--landing-engaged) * 0.85);
  transform: translateY(calc((1 - var(--landing-engaged)) * 2.5px));
  transition:
    opacity 240ms cubic-bezier(0.4, 0, 0.2, 1),
    transform 240ms cubic-bezier(0.4, 0, 0.2, 1),
    fill var(--motion-quick) var(--motion-ease);
}
</style>

<style>
/* Trigger hover and pressed micro-motions from self or parent interactive button containers. */
.animated-icon:hover,
.animated-icon.is-hovered,
.animated-icon.is-pressed,
.circle:not(:disabled):hover .animated-icon,
.circle:not(:disabled):active .animated-icon,
.icon-button:not(:disabled):hover .animated-icon,
.icon-button:not(:disabled):active .animated-icon,
.stash-btn:not(:disabled):hover .animated-icon,
.stash-btn:not(:disabled):active .animated-icon,
.folder:not(:disabled):hover .animated-icon,
.folder:not(:disabled):active .animated-icon,
.icon-btn:not(:disabled):hover .animated-icon,
.icon-btn:not(:disabled):active .animated-icon,
.new:not(:disabled):hover .animated-icon,
.new:not(:disabled):active .animated-icon,
.zoom:not(:disabled):hover .animated-icon,
.zoom:not(:disabled):active .animated-icon,
.card-action:not(:disabled):hover .animated-icon,
.card-action:not(:disabled):active .animated-icon,
.new-group-zone:not(:disabled):hover .animated-icon,
.new-group-zone:not(:disabled):active .animated-icon,
button:not(:disabled):hover .animated-icon,
button:not(:disabled):active .animated-icon {
  --ai-accent: var(--accent-text);
  --ai-info: var(--info-text);
  --ai-success: var(--success-text);
  --ai-danger: var(--danger-text);
  --ai-warning: var(--warning-text);
}

.animated-icon:hover,
.animated-icon.is-hovered,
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
}

.animated-icon:active,
.animated-icon.is-pressed,
.circle:not(:disabled):active .animated-icon,
.icon-button:not(:disabled):active .animated-icon,
.stash-btn:not(:disabled):active .animated-icon,
.folder:not(:disabled):active .animated-icon,
.icon-btn:not(:disabled):active .animated-icon,
.new:not(:disabled):active .animated-icon,
.zoom:not(:disabled):active .animated-icon,
.card-action:not(:disabled):active .animated-icon,
.new-group-zone:not(:disabled):active .animated-icon,
button:not(:disabled):active .animated-icon {
  --pressed: 1;
}

button:disabled .animated-icon {
  --hover: 0;
  --pressed: 0;
}

.animated-icon.is-ringing {
  --ai-warning: var(--warning-text);
}

.animated-icon:hover .stash-count,
.animated-icon.is-hovered .stash-count,
.stash-btn:not(:disabled):hover .animated-icon .stash-count,
.circle:not(:disabled):hover .animated-icon .stash-count,
button:not(:disabled):hover .animated-icon .stash-count {
  fill: var(--info-text);
}

@media (prefers-reduced-motion: reduce) {
  .animated-icon * {
    animation: none !important;
    transition: none !important;
  }

  .animated-icon *:not([transform]) {
    transform: none !important;
  }
}
</style>
