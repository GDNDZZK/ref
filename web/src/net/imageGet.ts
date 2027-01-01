import { RefError } from './connection.ts'
import type { ServerInfo } from './transport.ts'

export interface ImageLink {
  url: string
  mime: string
  size: number
  expiresAt: number // performance.now() deadline, including a margin for starting the GET
  revoke?: () => void
}

const HEX = /^[0-9a-f]{64}$/
const MIMES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp'])
const MAX_BYTES = 48 * 1024 * 1024
const MAX_TTL_MS = 30_000
const GET_MARGIN_MS = 1_000
const REBIND_AFTER_MS = 120_000 - 40_000

interface Binding {
  scope: string
  renewAt: number
  pending?: Promise<void>
}

// The sealed info object is unique to one transport, including across reconnects.
const bindings = new WeakMap<ServerInfo, Binding>()

function unavailable(): RefError {
  return new RefError('Image unavailable', 'preview_unavailable')
}

function base(scope: string): string {
  const { origin, protocol, host } = location
  if ((protocol !== 'http:' && protocol !== 'https:') || !host || origin !== `${protocol}//${host}`) {
    throw unavailable()
  }
  return `${origin}/api/image/v1/${scope}/`
}

async function postBinding(scope: string, code: string): Promise<void> {
  try {
    const response = await fetch(`${base(scope)}bind`, {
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

async function bind(info: ServerInfo, scope: string, code: string, retry: boolean): Promise<void> {
  let binding = bindings.get(info)
  if (!binding) {
    binding = { scope, renewAt: 0 }
    bindings.set(info, binding)
  }
  if (binding.scope !== scope) throw unavailable()
  if (binding.pending) return binding.pending
  const now = performance.now()
  if (!retry && now < binding.renewAt) return
  binding.renewAt = 0
  binding.pending = postBinding(scope, code)
  try {
    await binding.pending
    binding.renewAt = now + REBIND_AFTER_MS
  } finally {
    binding.pending = undefined
  }
}

function isHex(value: unknown): value is string {
  return typeof value === 'string' && HEX.test(value)
}

export async function acceptLink(
  info: ServerInfo,
  value: unknown,
  started: number,
  retry: boolean,
): Promise<ImageLink> {
  if (!value || typeof value !== 'object' || Object.keys(value).length !== 6) throw unavailable()
  const { scope, object, mime, size, ttl_ms: ttl, bind: code } = value as Record<string, unknown>
  if (!isHex(scope) || !isHex(object) || !isHex(code)) throw unavailable()
  if (typeof mime !== 'string' || !MIMES.has(mime)) {
    throw new RefError('Invalid image', 'preview_invalid_image')
  }
  if (typeof size !== 'number' || !Number.isSafeInteger(size) || size <= 0) throw unavailable()
  if (size > MAX_BYTES) throw new RefError('Image too large', 'preview_limit')
  if (typeof ttl !== 'number' || !Number.isInteger(ttl) || ttl <= 0 || ttl > MAX_TTL_MS) throw unavailable()
  const expiresAt = started + ttl - GET_MARGIN_MS
  if (!Number.isFinite(expiresAt) || performance.now() >= expiresAt) throw unavailable()
  await bind(info, scope, code, retry)
  if (performance.now() >= expiresAt) throw unavailable()
  return { url: base(scope) + object, mime, size, expiresAt }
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
    expiresAt: Number.POSITIVE_INFINITY,
    revoke: () => URL.revokeObjectURL(url),
  }
}
