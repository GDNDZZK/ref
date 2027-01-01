import { RefError } from './connection.ts'
import type { ServerInfo } from './transport.ts'

export interface ImageLink {
  url: string
  mime: string
  size: number
  stable?: boolean
  revoke?: () => void
}

const HEX = /^[0-9a-f]{64}$/
const MIMES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp'])
const MAX_BYTES = 48 * 1024 * 1024

interface Binding {
  bound: boolean
  pending?: Promise<void>
}

// The sealed info object is unique to one transport, including across reconnects.
const bindings = new WeakMap<ServerInfo, Binding>()

function unavailable(): RefError {
  return new RefError('Image unavailable', 'preview_unavailable')
}

function base(): string {
  const { origin, protocol, host } = location
  if ((protocol !== 'http:' && protocol !== 'https:') || !host || origin !== `${protocol}//${host}`) {
    throw unavailable()
  }
  return `${origin}/api/image/v1/`
}

async function postBinding(code: string): Promise<void> {
  try {
    const response = await fetch(`${base()}bind`, {
      method: 'POST',
      mode: 'same-origin',
      // The page's no-referrer policy would send Origin: null for this same-origin POST.
      referrerPolicy: 'origin',
      credentials: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ bind: code }),
      signal: AbortSignal.timeout(10_000),
    })
    if (response.status === 204) return
  } catch {
    // Neither network errors nor response bodies belong in image error messages.
  }
  throw unavailable()
}

async function bind(info: ServerInfo, code: string, retry: boolean): Promise<void> {
  let binding = bindings.get(info)
  if (!binding) {
    binding = { bound: false }
    bindings.set(info, binding)
  }
  if (!retry && binding.bound) return
  if (binding.pending) {
    await binding.pending
    if (!retry && binding.bound) return
  }
  binding.bound = false
  const pending = postBinding(code)
  binding.pending = pending
  try {
    await pending
    binding.bound = true
  } finally {
    if (binding.pending === pending) binding.pending = undefined
  }
}

function isHex(value: unknown): value is string {
  return typeof value === 'string' && HEX.test(value)
}

export async function acceptLink(info: ServerInfo, value: unknown, retry: boolean): Promise<ImageLink> {
  if (!value || typeof value !== 'object' || Array.isArray(value) || Object.keys(value).length !== 5) {
    throw unavailable()
  }
  const { object, mime, size, bind: code, stable } = value as Record<string, unknown>
  if (!isHex(object) || !isHex(code) || typeof stable !== 'boolean') throw unavailable()
  if (typeof mime !== 'string' || !MIMES.has(mime)) {
    throw new RefError('Invalid image', 'preview_invalid_image')
  }
  if (typeof size !== 'number' || !Number.isSafeInteger(size) || size <= 0) throw unavailable()
  if (size > MAX_BYTES) throw new RefError('Image too large', 'preview_limit')
  await bind(info, code, retry)
  return { url: base() + object, mime, size, stable }
}

export function acceptDirectImage(value: unknown): ImageLink {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw unavailable()
  const { mime, data } = value as Record<string, unknown>
  if (typeof mime !== 'string' || !MIMES.has(mime)) {
    throw new RefError('Invalid image', 'preview_invalid_image')
  }
  if (typeof data !== 'string' || data.length === 0) throw unavailable()
  let binary: string
  try {
    binary = atob(data)
  } catch {
    throw unavailable()
  }
  const size = binary.length
  if (size === 0) throw unavailable()
  if (size > MAX_BYTES) throw new RefError('Image too large', 'preview_limit')
  const bytes = new Uint8Array(size)
  for (let i = 0; i < size; i++) bytes[i] = binary.charCodeAt(i)
  const url = URL.createObjectURL(new Blob([bytes], { type: mime }))
  return {
    url,
    mime,
    size,
    revoke: () => URL.revokeObjectURL(url),
  }
}
