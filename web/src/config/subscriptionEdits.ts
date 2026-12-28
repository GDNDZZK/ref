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

export function itemsTarget(changes: ConfigChange[]): ResetTarget | undefined {
  if (!changes.length) return undefined
  const ids: string[] = []
  const draft_paths: string[][] = []
  for (const change of changes) {
    if (change.id) ids.push(change.id)
    else if (change.path.length) draft_paths.push(change.path)
    else return undefined
  }
  return { kind: 'items', ids, draft_paths }
}

export function resetTarget(changes: ConfigChange[], paths: Paths): ResetTarget | undefined {
  return itemsTarget(changes.filter((change) => paths.some((path) => matches(change.path, path))))
}

function same(left: ConfigNode | undefined, right: ConfigNode | undefined, ordered: boolean): boolean {
  if (!left || !right) return left === right
  if (left.fields && right.fields) {
    if (left.fields.size !== right.fields.size) return false
    const keys = right.fields.keys()
    for (const [key, node] of left.fields) {
      if (ordered && key !== keys.next().value) return false
      if (!same(node, right.fields.get(key), ordered)) return false
    }
    return true
  }
  if (left.items && right.items) {
    if (left.items.length !== right.items.length) return false
    return left.items.every((node, index) => same(node, right.items![index], ordered))
  }
  if (left.numberKey || right.numberKey) return left.numberKey === right.numberKey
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
    if (same(before, after, ordered)) return
    let kind: ConfigChange['kind'] = 'set'
    if (!after) kind = 'removed'
    else if (!before || mark?.kind === 'added') kind = 'added'
    if (!after && mark?.kind === 'added' && !mark.id) changes.delete(key)
    else changes.set(key, { ...mark, path, kind, blocked: mark?.blocked ?? false })
  }
  diff(anchor.root, draft.root, [])
  return changes.size <= 4096 ? [...changes.values()] : undefined
}

function validChanges(changes: ConfigChange[], saved: boolean): boolean {
  const ids = new Set<string>()
  if (!Array.isArray(changes) || changes.length > 4096) return false
  return changes.every((change) => {
    if (!change || !Array.isArray(change.path) || (!change.path.length && !change.id)) return false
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
  const ids = new Set(edits.changes.map((change) => change.id))
  const next = new Set(preview.release_ids)
  const required = target.kind === 'all' ? [...ids] : target.ids
  return (
    next.size === preview.release_ids.length &&
    preview.release_ids.every((id) => ids.has(id)) &&
    [...released, ...required].every((id) => id && next.has(id)) &&
    preview.changes.every((change) => !change.id || (ids.has(change.id) && !next.has(change.id)))
  )
}
