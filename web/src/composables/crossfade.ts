import { nextTick } from 'vue'
import { prefersReducedMotion } from '../motion/reducedMotion.ts'

export interface RadialReveal {
  x: number
  y: number
  expand: boolean
}

let fadeToken = 0

function fadeMode(speed: 'slow' | 'standard', radial?: RadialReveal): string {
  if (!radial) return speed
  return radial.expand ? 'radial-expand' : 'radial-shrink'
}

function clearFade(token: number): void {
  if (token === fadeToken) delete document.documentElement.dataset['fade']
}

function isSkipError(error: unknown): boolean {
  return error instanceof DOMException && (error.name === 'AbortError' || error.name === 'InvalidStateError')
}

// Runs `change` under a snapshot of the old look and either fades the snapshot out (base.css) or
// reveals the new look via a circular clip-path wave around `radial`. Without view transitions or
// under reduced motion the change applies at once.
export async function crossfade(
  change: () => void,
  speed: 'slow' | 'standard' = 'slow',
  radial?: RadialReveal,
): Promise<void> {
  if (!document.startViewTransition || prefersReducedMotion()) {
    change()
    return
  }
  const token = ++fadeToken
  document.documentElement.dataset['fade'] = fadeMode(speed, radial)

  let changed = false
  let hasChangeError = false
  let changeError: unknown
  const applyChange = (): void => {
    if (changed) return
    changed = true
    try {
      change()
    } catch (error) {
      hasChangeError = true
      changeError = error
      throw error
    }
  }

  let transition: ViewTransition
  try {
    transition = document.startViewTransition(async () => {
      applyChange()
      await nextTick() // the new DOM must be in place when the snapshot is taken
    })
  } catch (error) {
    clearFade(token)
    if (!changed) applyChange()
    if (hasChangeError) throw changeError
    if (!isSkipError(error)) throw error
    return
  }

  let updateFailed = false
  let reportedAsyncError = false
  const handleAsyncError = (error: unknown): void => {
    clearFade(token)
    if (hasChangeError || updateFailed || isSkipError(error) || reportedAsyncError) return
    reportedAsyncError = true
    console.error('View transition failed:', error)
  }

  // Register updateCallbackDone before ready/finished so update failures are not reported twice.
  const updateOutcome = transition.updateCallbackDone.then(
    () => undefined,
    (error: unknown) => {
      updateFailed = true
      return { error }
    },
  )

  // An aborted transition (timeout, viewport resize) rejects `ready` and `finished` alike.
  if (radial) {
    void transition.ready
      .then(() => {
        if (token !== fadeToken) return
        const maxR = Math.hypot(
          Math.max(radial.x, window.innerWidth - radial.x),
          Math.max(radial.y, window.innerHeight - radial.y),
        )
        const start = radial.expand
          ? `circle(0px at ${radial.x}px ${radial.y}px)`
          : `circle(${maxR}px at ${radial.x}px ${radial.y}px)`
        const end = radial.expand
          ? `circle(${maxR}px at ${radial.x}px ${radial.y}px)`
          : `circle(0px at ${radial.x}px ${radial.y}px)`
        document.documentElement.animate(
          { clipPath: [start, end] },
          {
            duration: 460,
            easing: 'cubic-bezier(0.65, 0, 0.35, 1)',
            fill: 'both',
            pseudoElement: radial.expand ? '::view-transition-new(root)' : '::view-transition-old(root)',
          },
        )
      })
      .catch(handleAsyncError)
  } else {
    void transition.ready.catch(handleAsyncError)
  }
  void transition.finished.catch(handleAsyncError).finally(() => clearFade(token))

  const failed = await updateOutcome
  if (failed) {
    clearFade(token)
    if (!changed) applyChange()
    if (hasChangeError) throw changeError
    if (!isSkipError(failed.error)) throw failed.error
  }
}
