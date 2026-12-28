import { inject, provide, type InjectionKey } from 'vue'
import type { ConfigChange, ConfigResetPreview, ResetTarget, SubscriptionEdits } from '../proto/generated'
import type { ConfigDocument, ConfigNode } from './configPreview.ts'
import { MANAGED_PROVIDER_OPTION_KEYS } from './sectionHelpers.ts'

type Paths = readonly (readonly string[])[]
export type EditHost = {
  subscribed: () => boolean
  target: (paths: Paths) => ResetTarget | undefined
  request: (target: ResetTarget) => void
}

const EDIT_HOST: InjectionKey<EditHost> = Symbol('subscriptionEdits')

export function provideEditHost(host: EditHost): void {
  provide(EDIT_HOST, host)
}

export function useEditHost(): EditHost | undefined {
  return inject(EDIT_HOST, undefined)
}

function matches(path: string[], field: readonly string[]): boolean {
  if (!field.length || !field.every((part, i) => path[i] === part)) return false
  if (field.length === 3 && field[0] === 'provider' && field[2] === 'options') {
    // This row contains extra options only. An atomic parent is reset from the list.
    return path.length > 3 && !MANAGED_PROVIDER_OPTION_KEYS.has(path[3]!)
  }
  if (field.length === 1 && field[0] === 'skills') return path.length === 1 || path[1] === 'paths'
  return true
}

// A single target resets every spelling of that field on the server. Prefer
// an opaque saved ID over a path even if the draft spelling came first.
function groupKey(path: string[]): string {
  const [root, , field] = path
  const group = [...path]
  if (root === 'provider' && field === 'options') {
    if (group[3] === 'api_key') group[3] = 'apiKey'
    if (group[3] === 'baseUrl' || group[3] === 'base_url') group[3] = 'baseURL'
  } else if (root === 'provider' && field === 'models' && group[4] === 'thinking') {
    group[4] = 'reasoning'
  } else if (root === 'agent' || root === 'mode') {
    if (field === 'spawn') group[2] = 'can_spawn'
    if (field === 'disabled') group[2] = 'disable'
  } else if (root === 'mcp' && field === 'env') group[2] = 'environment'
  return JSON.stringify(group)
}

export function itemsTarget(changes: ConfigChange[]): ResetTarget | undefined {
  if (!changes.length) return undefined
  const ids = new Set<string>()
  const groups = new Map<string, ConfigChange>()
  for (const change of changes) {
    if (!change.path.length) {
      if (!change.id) return undefined
      groups.set(`id:${change.id}`, change)
      continue
    }
    const key = groupKey(change.path)
    if (!groups.has(key) || (change.id && !groups.get(key)?.id)) groups.set(key, change)
  }
  const draft_paths: string[][] = []
  for (const change of groups.values()) {
    if (change.id) ids.add(change.id)
    else draft_paths.push(change.path)
  }
  return { kind: 'items', ids: [...ids], draft_paths }
}

export function resetTarget(changes: ConfigChange[], paths: Paths): ResetTarget | undefined {
  const selected = changes.filter((change) => paths.some((path) => matches(change.path, path)))
  if (!selected.length) return undefined
  const groups = new Set(selected.map((change) => groupKey(change.path)))
  return itemsTarget(changes.filter((change) => groups.has(groupKey(change.path))))
}

function runtimeNumber(path: string[]): boolean {
  const [root, , field, , modelField] = path
  if (root === 'mcp') return ['timeout', 'headers', 'environment', 'env'].includes(field ?? '')
  if (root === 'provider') {
    if (field === 'options' || field === 'headers') return true
    return field === 'models' && ['limit', 'options', 'headers', 'variants'].includes(modelField ?? '')
  }
  // Agent options also include unknown straight-through request fields.
  return (root === 'agent' || root === 'mode') && !ruleBlock(path.slice(0, 3))
}

function same(
  left: ConfigNode | undefined,
  right: ConfigNode | undefined,
  path: string[],
  before: string,
  after: string,
  ordered = ruleBlock(path),
): boolean {
  if (!left || !right) return left === right
  if (left.fields && right.fields) {
    if (left.fields.size !== right.fields.size) return false
    const keys = right.fields.keys()
    for (const [key, node] of left.fields) {
      if (ordered && key !== keys.next().value) return false
      const child = [...path, key]
      if (!same(node, right.fields.get(key), child, before, after, ordered || ruleBlock(child))) return false
    }
    return true
  }
  if (left.items && right.items) {
    if (left.items.length !== right.items.length) return false
    return left.items.every((node, index) => same(node, right.items![index], path, before, after, ordered))
  }
  if (left.numberKey || right.numberKey) {
    if (left.numberKey !== right.numberKey) return false
    // u64 fields and serialized request/header values distinguish 1.0 from 1.
    // Unknown root metadata still compares by exact decimal magnitude.
    if (runtimeNumber(path)) {
      return before.slice(left.start, left.end) === after.slice(right.start, right.end)
    }
    return true
  }
  return left.value === right.value
}

function ruleBlock(path: string[]): boolean {
  const key = path.at(-1)
  return (
    (key === 'permission' || key === 'delay' || key === 'tools') &&
    (path.length === 1 || (path.length === 3 && (path[0] === 'agent' || path[0] === 'mode')))
  )
}

// Display only: the server owns the patch and verifies every requested ID/path.
// Diff against the last preview, not saved E: a conflict preview may have adopted
// unrelated upstream changes. Never infer an unpin from the visible value.
export function draftChanges(
  anchor: ConfigDocument | undefined,
  draft: ConfigDocument | undefined,
  marks: ConfigChange[],
): ConfigChange[] | undefined {
  if (!anchor || !draft || draft.duplicate || anchor.raw === draft.raw) return marks
  const source = anchor.raw
  const text = draft.raw
  const changes = new Map<string, ConfigChange>()
  for (const change of marks) {
    changes.set(change.path.length ? JSON.stringify(change.path) : `id:${change.id}`, change)
  }

  function diff(before: ConfigNode | undefined, after: ConfigNode | undefined, path: string[]): void {
    if (changes.size > 4096) return
    const ordered = ruleBlock(path)
    const key = JSON.stringify(path)
    const mark = changes.get(key)
    const descend = before?.fields || (!before && after?.fields?.size)
    if (descend && after?.fields && !ordered && !mark) {
      const names = new Set([...(before?.fields?.keys() ?? []), ...after.fields.keys()])
      for (const name of names) diff(before?.fields?.get(name), after.fields.get(name), [...path, name])
      return
    }
    if (same(before, after, path, source, text)) return
    let kind: ConfigChange['kind'] = 'set'
    if (!after) kind = 'removed'
    else if ((!before && !mark) || mark?.kind === 'added') kind = 'added'
    if (!after && mark?.kind === 'added' && !mark.id) changes.delete(key)
    else changes.set(key, { ...mark, path, kind, blocked: mark?.blocked ?? false })
  }
  diff(anchor.root, draft.root, [])
  return changes.size <= 4096 ? [...changes.values()] : undefined
}

function validChanges(changes: ConfigChange[], saved: boolean): boolean {
  const ids = new Set<string>()
  const paths = new Set<string>()
  if (!Array.isArray(changes) || changes.length > 4096) return false
  return changes.every((change) => {
    if (!change || !Array.isArray(change.path) || (!change.path.length && !change.id)) return false
    if (change.path.length) {
      const key = JSON.stringify(change.path)
      if (paths.has(key)) return false
      paths.add(key)
    }
    if (change.id != null) {
      if (typeof change.id !== 'string' || !change.id || ids.has(change.id)) return false
      ids.add(change.id)
    } else if (saved) return false
    return (
      change.path.every((part: unknown) => typeof part === 'string') &&
      ['set', 'added', 'removed'].includes(change.kind) &&
      typeof change.blocked === 'boolean'
    )
  })
}

export function validEdits(edits?: SubscriptionEdits | null): edits is SubscriptionEdits {
  return Boolean(
    edits &&
      typeof edits.revision === 'string' &&
      edits.revision &&
      ['ready', 'conflict', 'trust_required', 'baseline_missing', 'drift', 'damaged'].includes(edits.status) &&
      validChanges(edits.changes, true),
  )
}

export function validPreview(
  preview: ConfigResetPreview,
  file: string,
  edits: SubscriptionEdits,
  released: string[],
  target: ResetTarget,
): boolean {
  if (preview.file !== file || preview.revision !== edits.revision) return false
  if (!Array.isArray(preview.release_ids) || !validChanges(preview.changes, false)) return false
  const saved = new Map<string, string[]>()
  for (const item of edits.changes) {
    if (!item.id) return false
    saved.set(item.id, item.path)
  }
  const next = new Set(preview.release_ids)
  if (next.size !== preview.release_ids.length || !preview.release_ids.every((id) => saved.has(id))) {
    return false
  }
  if (!released.every((id) => next.has(id))) return false
  if (target.kind === 'all') return next.size === saved.size && !preview.changes.length

  const previous = new Set(released)
  const groups = new Set(target.draft_paths.map(groupKey))
  let hidden = false
  for (const id of target.ids) {
    const path = saved.get(id)
    if (!path || previous.has(id) || !next.has(id)) return false
    if (path.length) groups.add(groupKey(path))
    else hidden = true
  }
  // A group must be released in full. A hidden removal's grouping cannot
  // be proven by the client; leave that part of the check to the server.
  for (const [id, path] of saved) {
    if (!path.length || previous.has(id)) continue
    const hit = path.some((_, i) => groups.has(groupKey(path.slice(0, i + 1))))
    if (hit ? !next.has(id) : !hidden && next.has(id)) return false
  }
  return preview.changes.every((change) => {
    if (!change.id) return true
    const path = saved.get(change.id)
    if (!path || next.has(change.id)) return false
    return !path.length || !change.path.length || JSON.stringify(path) === JSON.stringify(change.path)
  })
}
