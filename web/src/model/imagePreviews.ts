import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex } from '@noble/hashes/utils.js'
import { shallowReactive } from 'vue'
import type { RefApi } from '../net/api.ts'
import { RefError } from '../net/connection.ts'

const MAX_BYTES = 20 * 1024 * 1024
const CACHE_CHARS = 64 * 1024 * 1024
const MAX_ACTIVE = 2
const MIMES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp'])
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/

export function markdownImageId(messageId: string, partIndex: number, src: string): string {
  const digest = bytesToHex(sha256(new TextEncoder().encode(src)))
  return `${messageId}:m${partIndex}:${digest}`
}

function previewUrl({ mime, data }: { mime: string; data: string }): string {
  const padding = Number(data.endsWith('=')) + Number(data.endsWith('=='))
  const bytes = (data.length / 4) * 3 - padding
  if (bytes > MAX_BYTES) throw new RefError('Image too large', 'preview_limit')
  if (!MIMES.has(mime) || data.length % 4 !== 0 || !BASE64.test(data)) {
    throw new RefError('Invalid image', 'preview_invalid_image')
  }
  return `data:${mime};base64,${data}`
}

// All visible tiles on one connection share the same two slots.
class Queue {
  private active = 0
  private waiting = new Set<() => void>()

  run(load: () => Promise<string>, signal: AbortSignal): Promise<string> {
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

interface Pending {
  controller: AbortController
  promise: Promise<string>
  viewers: number
  started: boolean
}

export class ImagePreviews {
  private readonly pending = new Map<string, Pending>()
  private readonly urls = shallowReactive(new Map<string, string>())
  private readonly failures = shallowReactive(new Map<string, string>())
  private chars = 0

  url(id: string): string | undefined {
    return this.urls.get(id)
  }

  error(id: string): string | undefined {
    return this.failures.get(id)
  }

  drop(id: string): void {
    this.pending.get(id)?.controller.abort()
    this.pending.delete(id)
    this.failures.delete(id)
    this.chars -= this.urls.get(id)?.length ?? 0
    this.urls.delete(id)
  }

  clear(): void {
    for (const job of this.pending.values()) job.controller.abort()
    this.pending.clear()
    this.urls.clear()
    this.failures.clear()
    this.chars = 0
  }

  load(api: RefApi, sid: string, id: string, retry: boolean, signal?: AbortSignal): Promise<string> {
    if (signal?.aborted) return Promise.reject(signal.reason)
    if (retry) this.failures.delete(id)
    const failure = this.failures.get(id)
    if (failure) return Promise.reject(new RefError('Preview failed', failure))
    const url = this.urls.get(id)
    if (url) return Promise.resolve(url)

    const job = this.pending.get(id) ?? this.schedule(api, sid, id)
    job.viewers++
    if (!signal) return job.promise
    const leave = () => {
      if (--job.viewers === 0 && this.pending.get(id) === job && !job.started) this.drop(id)
    }
    signal.addEventListener('abort', leave, { once: true })
    return job.promise.finally(() => signal.removeEventListener('abort', leave))
  }

  private schedule(api: RefApi, sid: string, id: string): Pending {
    let queue = queues.get(api)
    if (!queue) {
      queue = new Queue()
      queues.set(api, queue)
    }
    const controller = new AbortController()
    const { signal } = controller
    const state = { controller, viewers: 0, started: false }
    const load = async () => {
      state.started = true
      return previewUrl(await api.getImage(sid, id))
    }
    const promise = queue.run(load, signal).then(
      (url) => {
        signal.throwIfAborted()
        this.pending.delete(id)
        this.urls.set(id, url)
        this.chars += url.length
        while (this.chars > CACHE_CHARS) this.drop(this.urls.keys().next().value!)
        return url
      },
      (error: unknown) => {
        signal.throwIfAborted()
        this.pending.delete(id)
        const code = error instanceof RefError ? error.code : undefined
        this.failures.set(id, code ?? 'preview_unavailable')
        throw error
      },
    )
    const job = Object.assign(state, { promise })
    this.pending.set(id, job)
    return job
  }
}
