import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { crossfade } from './crossfade.ts'
import { setTheme } from './useTheme.ts'

interface Deferred<T = void> {
  promise: Promise<T>
  resolve: (value: T | PromiseLike<T>) => void
  reject: (reason?: unknown) => void
}

function deferred<T = void>(): Deferred<T> {
  let resolve!: (value: T | PromiseLike<T>) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function createTransition(updateCallback: () => Promise<void> | void) {
  const ready = deferred<void>()
  const finished = deferred<void>()
  const updateCallbackDone = Promise.resolve().then(() => updateCallback())
  const transition = {
    ready: ready.promise,
    finished: finished.promise,
    updateCallbackDone,
    skipTransition: vi.fn(),
  } as unknown as ViewTransition
  return { transition, ready, finished }
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
}

describe('crossfade', () => {
  const originalStartViewTransition = document.startViewTransition

  beforeEach(() => {
    delete document.documentElement.dataset['fade']
    vi.stubGlobal('matchMedia', () => ({
      matches: false,
      addEventListener: () => {},
      removeEventListener: () => {},
    }))
  })

  afterEach(() => {
    delete document.documentElement.dataset['fade']
    Object.defineProperty(document, 'startViewTransition', {
      configurable: true,
      writable: true,
      value: originalStartViewTransition,
    })
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  function installStartViewTransition(impl: (cb: () => Promise<void> | void) => ViewTransition) {
    const spy = vi.fn(impl)
    Object.defineProperty(document, 'startViewTransition', {
      configurable: true,
      writable: true,
      value: spy,
    })
    return spy
  }

  it('runs change directly without setting data-fade under reduced motion', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('prefers-reduced-motion'),
      addEventListener: () => {},
      removeEventListener: () => {},
    }))
    const startVt = installStartViewTransition(() => {
      throw new Error('should not start transition')
    })
    const change = vi.fn()

    await crossfade(change, 'slow')

    expect(change).toHaveBeenCalledTimes(1)
    expect(startVt).not.toHaveBeenCalled()
    expect(document.documentElement.dataset['fade']).toBeUndefined()
  })

  it('clears data-fade, runs change once, and rethrows on sync startViewTransition error', async () => {
    const boom = new Error('transition engine unavailable')
    installStartViewTransition(() => {
      throw boom
    })
    const change = vi.fn()

    await expect(crossfade(change, 'slow')).rejects.toBe(boom)

    expect(change).toHaveBeenCalledTimes(1)
    expect(document.documentElement.dataset['fade']).toBeUndefined()
  })

  it('clears data-fade and resolves when startViewTransition throws an expected skip error', async () => {
    installStartViewTransition(() => {
      throw new DOMException('document hidden', 'InvalidStateError')
    })
    const change = vi.fn()

    await expect(crossfade(change, 'standard')).resolves.toBeUndefined()

    expect(change).toHaveBeenCalledTimes(1)
    expect(document.documentElement.dataset['fade']).toBeUndefined()
  })

  it('never calls change twice if startViewTransition throws after running the callback', async () => {
    const boom = new Error('post-callback failure')
    installStartViewTransition((cb) => {
      void cb()
      throw boom
    })
    const change = vi.fn()

    await expect(crossfade(change, 'slow')).rejects.toBe(boom)

    expect(change).toHaveBeenCalledTimes(1)
    expect(document.documentElement.dataset['fade']).toBeUndefined()
  })

  it('clears data-fade, does not retry change, and rethrows when the update callback throws', async () => {
    const failure = new Error('state update failed')
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {})
    let readyHandle!: Deferred<void>
    let finishedHandle!: Deferred<void>
    installStartViewTransition((cb) => {
      const created = createTransition(cb)
      readyHandle = created.ready
      finishedHandle = created.finished
      return created.transition
    })
    const change = vi.fn(() => {
      throw failure
    })

    await expect(crossfade(change, 'slow')).rejects.toBe(failure)

    expect(change).toHaveBeenCalledTimes(1)
    expect(document.documentElement.dataset['fade']).toBeUndefined()

    readyHandle.reject(failure)
    finishedHandle.reject(failure)
    await flushMicrotasks()
    expect(errorSpy).not.toHaveBeenCalled()
  })

  it('clears data-fade silently on aborted ready and finished promises', async () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {})
    let readyHandle!: Deferred<void>
    let finishedHandle!: Deferred<void>
    installStartViewTransition((cb) => {
      const created = createTransition(cb)
      readyHandle = created.ready
      finishedHandle = created.finished
      return created.transition
    })
    const change = vi.fn()

    await crossfade(change, 'slow')
    expect(change).toHaveBeenCalledTimes(1)
    expect(document.documentElement.dataset['fade']).toBe('slow')

    const abort = new DOMException('skipped', 'AbortError')
    readyHandle.reject(abort)
    finishedHandle.reject(abort)
    await flushMicrotasks()

    expect(document.documentElement.dataset['fade']).toBeUndefined()
    expect(errorSpy).not.toHaveBeenCalled()
  })

  it('applies change once and clears data-fade when updateCallbackDone aborts early', async () => {
    const abort = new DOMException('skipped before update', 'AbortError')
    const transition = {
      ready: Promise.reject(abort),
      finished: Promise.reject(abort),
      updateCallbackDone: Promise.reject(abort),
      skipTransition: vi.fn(),
    } as unknown as ViewTransition
    installStartViewTransition(() => transition)
    const change = vi.fn()

    await expect(crossfade(change, 'slow')).resolves.toBeUndefined()

    expect(change).toHaveBeenCalledTimes(1)
    expect(document.documentElement.dataset['fade']).toBeUndefined()
  })

  it('only lets the latest overlapping token clear data-fade', async () => {
    const handles: Array<{ ready: Deferred<void>; finished: Deferred<void> }> = []
    installStartViewTransition((cb) => {
      const created = createTransition(cb)
      handles.push({ ready: created.ready, finished: created.finished })
      return created.transition
    })
    const animateSpy = vi.spyOn(document.documentElement, 'animate').mockReturnValue({} as Animation)

    await crossfade(() => {}, 'slow')
    expect(document.documentElement.dataset['fade']).toBe('slow')

    await crossfade(() => {}, 'slow', { x: 20, y: 30, expand: true })
    expect(document.documentElement.dataset['fade']).toBe('radial-expand')

    // First transition aborting must not clear the second transition's data-fade.
    handles[0]!.ready.reject(new DOMException('superseded', 'AbortError'))
    handles[0]!.finished.reject(new DOMException('superseded', 'AbortError'))
    await flushMicrotasks()
    expect(document.documentElement.dataset['fade']).toBe('radial-expand')

    // Second transition runs radial reveal and clears data-fade when finished.
    handles[1]!.ready.resolve()
    await flushMicrotasks()
    expect(animateSpy).toHaveBeenCalledTimes(1)

    handles[1]!.finished.resolve()
    await flushMicrotasks()
    expect(document.documentElement.dataset['fade']).toBeUndefined()
  })

  it('reports unexpected setTheme crossfade failures without unhandled rejections', async () => {
    setActivePinia(createPinia())
    const boom = new Error('unexpected view transition failure')
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {})
    installStartViewTransition(() => {
      throw boom
    })

    setTheme('dark')
    await flushMicrotasks()

    expect(errorSpy).toHaveBeenCalledWith('Theme transition failed:', boom)
    expect(document.documentElement.dataset['fade']).toBeUndefined()
  })
})
