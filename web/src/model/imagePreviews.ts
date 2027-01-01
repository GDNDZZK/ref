import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex } from '@noble/hashes/utils.js'
import { shallowReactive } from 'vue'
import type { RefApi } from '../net/api.ts'
import { RefError } from '../net/connection.ts'
import type { ImageLink } from '../net/imageGet.ts'

const MIB = 1024 * 1024
const MAX_ACTIVE = 2
const TRANSIENT_BACKOFF_MS = [1_500, 3_000, 6_000] as const

function isTransientFailure(code: string): boolean {
  return code === 'preview_busy' || code === 'preview_timeout'
}

export function markdownImageId(messageId: string, partIndex: number, src: string): string {
  const digest = bytesToHex(sha256(new TextEncoder().encode(src)))
  return `${messageId}:m${partIndex}:${digest}`
}

// All visible tiles on one connection share the same two slots.
class Queue {
  private active = 0
  private waiting = new Set<() => void>()

  run(load: () => Promise<ImageLink>, signal: AbortSignal): Promise<ImageLink> {
    return new Promise((resolve, reject) => {
      const start = () => {
        signal.removeEventListener('abort', cancel)
        this.waiting.delete(start)
        this.active++
        load()
          .then(resolve, reject)
          .finally(() => {
            this.active--
            this.waiting.values().next().value?.()
          })
      }
      const cancel = () => {
        this.waiting.delete(start)
        reject(signal.reason)
      }
      if (this.active < MAX_ACTIVE) start()
      else {
        this.waiting.add(start)
        signal.addEventListener('abort', cancel, { once: true })
      }
    })
  }
}

const queues = new WeakMap<RefApi, Queue>()

interface Failure {
  code: string
  attempts: number
  retryAfter?: number
}

interface Pending {
  controller: AbortController
  promise: Promise<ImageLink>
  retry: boolean
  priorFailure?: Failure
  viewers: number
  started: boolean
}

export class ImagePreviews {
  private readonly pending = new Map<string, Pending>()
  private readonly links = shallowReactive(new Map<string, ImageLink>())
  private readonly failures = shallowReactive(new Map<string, Failure>())
  private readonly active = new Map<string, Set<AbortSignal>>()
  private readonly capacity: number
  private readonly maxBytes: number
  private bytes = 0

  constructor(kind: 'markdown' | 'stored' = 'markdown') {
    this.capacity = (kind === 'markdown' ? 48 : 96) * MIB
    this.maxBytes = (kind === 'markdown' ? 20 : 48) * MIB
  }

  url(id: string): string | undefined {
    // Existing nodes can keep displaying an expired lease. New viewers must call load.
    return this.links.get(id)?.url
  }

  error(id: string): string | undefined {
    return this.failures.get(id)?.code
  }

  decodeFailed(id: string, url: string): void {
    if (this.url(id) !== url) return
    this.removeLink(id)
    this.failures.set(id, { code: 'preview_unavailable', attempts: 1 })
  }

  retainViewer(id: string, signal: AbortSignal): boolean {
    if (signal.aborted) return false
    const cached = this.links.get(id)
    if (!cached || performance.now() >= cached.expiresAt) return false
    this.retain(id, signal)
    return true
  }

  private retain(id: string, signal: AbortSignal): void {
    const viewers = this.active.get(id) ?? new Set<AbortSignal>()
    if (viewers.has(signal)) return
    this.active.set(id, viewers)
    viewers.add(signal)
    signal.addEventListener(
      'abort',
      () => {
        viewers.delete(signal)
        if (!viewers.size && this.active.get(id) === viewers) {
          this.active.delete(id)
          this.cancelUnused(id, this.pending.get(id))
        }
      },
      { once: true },
    )
  }

  private cancelUnused(id: string, job: Pending | undefined): void {
    // Settled viewers still need renewals; direct calls have no signal in active.
    if (!job || this.pending.get(id) !== job || job.started) return
    if (job.viewers !== 0 || this.active.has(id)) return
    this.pending.delete(id)
    job.controller.abort()
    if (job.priorFailure !== undefined && !this.pending.has(id) && !this.failures.has(id)) {
      this.failures.set(id, job.priorFailure)
    }
  }

  private removeLink(id: string): void {
    const link = this.links.get(id)
    if (!link) return
    this.bytes -= link.size
    this.links.delete(id)
    link.revoke?.()
  }

  private store(id: string, link: ImageLink): void {
    if (link.expiresAt <= performance.now()) throw new RefError('Image expired', 'preview_unavailable')
    if (link.size > this.maxBytes) throw new RefError('Image too large', 'preview_limit')
    // Never evict a visible thumbnail or the current lightbox item.
    for (const candidate of this.links.keys()) {
      if (this.bytes + link.size <= this.capacity) break
      if (!this.active.has(candidate)) this.drop(candidate)
    }
    if (this.bytes + link.size > this.capacity) {
      throw new RefError('Preview cache full', 'preview_limit')
    }
    if (this.links.has(id)) this.removeLink(id)
    this.bytes += link.size
    this.links.set(id, link)
  }

  drop(id: string): void {
    this.pending.get(id)?.controller.abort()
    this.pending.delete(id)
    this.active.delete(id)
    this.failures.delete(id)
    this.removeLink(id)
  }

  clear(): void {
    for (const job of this.pending.values()) job.controller.abort()
    this.pending.clear()
    this.active.clear()
    for (const link of this.links.values()) link.revoke?.()
    this.links.clear()
    this.failures.clear()
    this.bytes = 0
  }

  load(api: RefApi, sid: string, id: string, retry: boolean, signal?: AbortSignal): Promise<string> {
    if (signal?.aborted) return Promise.reject(signal.reason)
    if (signal) this.retain(id, signal)
    const failure = this.failures.get(id)
    const backoffElapsed = failure?.retryAfter !== undefined && performance.now() >= failure.retryAfter
    if (retry || backoffElapsed) this.failures.delete(id)
    else if (failure) return Promise.reject(new RefError('Preview failed', failure.code))
    const cached = this.links.get(id)
    if (!retry && cached && performance.now() < cached.expiresAt) return Promise.resolve(cached.url)
    if (cached) this.removeLink(id)

    const pending = this.pending.get(id)
    if (retry && pending && !pending.retry) {
      pending.controller.abort()
      this.pending.delete(id)
    }
    const priorAttempts = !retry && backoffElapsed && failure ? failure.attempts : 0
    const job = this.pending.get(id) ?? this.schedule(api, sid, id, retry, priorAttempts)
    if ((retry || backoffElapsed) && failure !== undefined && job.priorFailure === undefined) {
      job.priorFailure = failure
    }
    job.viewers++
    const url = job.promise.then((link) => {
      job.controller.signal.throwIfAborted()
      signal?.throwIfAborted()
      return link.url
    })
    if (!signal) return url
    const leave = () => {
      if (--job.viewers === 0) this.cancelUnused(id, job)
    }
    signal.addEventListener('abort', leave, { once: true })
    return url.finally(() => signal.removeEventListener('abort', leave))
  }

  private schedule(api: RefApi, sid: string, id: string, retry: boolean, priorAttempts: number): Pending {
    let queue = queues.get(api)
    if (!queue) {
      queue = new Queue()
      queues.set(api, queue)
    }
    const controller = new AbortController()
    const { signal } = controller
    const state = { controller, retry, viewers: 0, started: false }
    const load = async () => {
      state.started = true
      return api.getImage(sid, id, retry)
    }
    const promise = queue
      .run(load, signal)
      .then((link) => {
        if (signal.aborted) {
          link.revoke?.()
          signal.throwIfAborted()
        }
        try {
          this.store(id, link)
        } catch (error) {
          link.revoke?.()
          throw error
        }
        this.pending.delete(id)
        return link
      })
      .catch((error: unknown) => {
        signal.throwIfAborted()
        this.pending.delete(id)
        const code = (error instanceof RefError ? error.code : undefined) ?? 'preview_unavailable'
        const attempts = priorAttempts + 1
        const delay = TRANSIENT_BACKOFF_MS[Math.min(attempts - 1, TRANSIENT_BACKOFF_MS.length - 1)]!
        const retryAfter = isTransientFailure(code) ? performance.now() + delay : undefined
        this.failures.set(id, { code, attempts, ...(retryAfter !== undefined ? { retryAfter } : {}) })
        throw error
      })
    const job = Object.assign(state, { promise })
    this.pending.set(id, job)
    return job
  }
}
