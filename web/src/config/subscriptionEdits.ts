import { inject, provide, type InjectionKey } from 'vue'
import type {
  ConfigChange,
  ConfigFileEntry,
  ConfigFilesInfo,
  ConfigResetPreview,
  ResetTarget,
  SubscriptionEdits,
} from '../proto/generated'
import { decimalKey, readConfig, type ConfigDocument, type ConfigNode } from './configPreview.ts'
import { MANAGED_PROVIDER_OPTION_KEYS } from './sectionHelpers.ts'

const MAX_CHANGES = 4096
const MAX_PATH = 64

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
const ALIASES: Partial<Record<Scope, readonly (readonly string[])[]>> = {
  providerOptions: [
    ['baseURL', 'baseUrl', 'base_url'],
    ['apiKey', 'api_key'],
  ],
  model: [['reasoning', 'thinking']],
  agent: [
    ['disable', 'disabled'],
    ['can_spawn', 'spawn'],
  ],
  mcp: [['environment', 'env']],
}

type Alias = { index: number; names: readonly string[] }

function aliasAt(path: readonly string[]): Alias | undefined {
  let scope: Scope = 'root'
  for (const [index, key] of path.entries()) {
    const names = ALIASES[scope]?.find((group) => group.includes(key))
    if (names) return { index, names }
    scope = childScope(scope, key)
  }
}

function groupKey(path: string[]): string {
  const alias = aliasAt(path)
  if (!alias) return JSON.stringify(path)
  const group = [...path]
  group[alias.index] = alias.names[0]!
  return JSON.stringify(group)
}

// A draft-only parent must not silently select an old child through another
// spelling. Keep the literal paths for the request, including empty segments.
export function coversUnpickedChild(target: ResetTarget, retained: readonly ConfigChange[]): boolean {
  if (target.kind === 'all' || !target.draft_paths.length) return false
  const ids = new Set(target.ids)
  const parents = new Set(target.draft_paths.map(groupKey))
  return retained.some(({ id, path }) => {
    if (!id || ids.has(id)) return false
    for (let i = 1; i < path.length; i++) {
      if (parents.has(groupKey(path.slice(0, i)))) return true
    }
    return false
  })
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

type Scope =
  | 'root'
  | 'agents'
  | 'agent'
  | 'providers'
  | 'provider'
  | 'providerOptions'
  | 'models'
  | 'model'
  | 'limit'
  | 'mcps'
  | 'mcp'
  | 'integer'
  | 'payload'
  | 'rules'
  | 'plain'

// Unknown agent fields pass through to requests, as do explicit options.
const AGENT_FIELDS = new Set([
  'name',
  'description',
  'display_description',
  'prompt',
  'model',
  'variant',
  'temperature',
  'top_p',
  'disable',
  'disabled',
  'mode',
  'hidden',
  'color',
  'creatable',
  'can_spawn',
  'spawn',
  'steps',
  'maxSteps',
  '$schema',
])

function childScope(scope: Scope, key: string): Scope {
  if (scope === 'payload' || scope === 'rules') return scope
  if (scope === 'root' || scope === 'agent') {
    if (['permission', 'delay', 'tools'].includes(key)) return 'rules'
    if (scope === 'agent') return AGENT_FIELDS.has(key) ? 'plain' : 'payload'
    if (key === 'agent' || key === 'mode') return 'agents'
    if (key === 'provider') return 'providers'
    if (key === 'mcp') return 'mcps'
  }
  if (scope === 'agents') return 'agent'
  if (scope === 'providers') return 'provider'
  if (scope === 'models') return 'model'
  if (scope === 'mcps') return 'mcp'
  if (scope === 'provider') {
    if (key === 'models') return 'models'
    if (key === 'options') return 'providerOptions'
    if (key === 'headers') return 'payload'
  }
  if (scope === 'providerOptions') {
    if (key === 'chunkTimeout') return 'integer'
    if (key === 'headers') return 'payload'
  }
  if (scope === 'model') {
    if (key === 'limit') return 'limit'
    if (['options', 'variants', 'headers'].includes(key)) return 'payload'
  }
  if (scope === 'limit' && ['input', 'output', 'context', 'compact'].includes(key)) return 'integer'
  if (scope === 'mcp') {
    if (key === 'timeout') return 'integer'
    if (['env', 'environment', 'headers'].includes(key)) return 'payload'
  }
  return 'plain'
}

function isU64Token(token: string): boolean {
  const max = '18446744073709551615'
  return /^\d+$/.test(token) && (token.length < max.length || (token.length === max.length && token <= max))
}

function same(
  left: ConfigNode | undefined,
  right: ConfigNode | undefined,
  scope: Scope,
  before: string,
  after: string,
): boolean {
  if (!left || !right) return left === right
  if (left.fields && right.fields) {
    if (left.fields.size !== right.fields.size) return false
    const keys = right.fields.keys()
    for (const [key, node] of left.fields) {
      if (scope === 'rules' && key !== keys.next().value) return false
      if (!same(node, right.fields.get(key), childScope(scope, key), before, after)) return false
    }
    return true
  }
  if (left.items && right.items) {
    if (left.items.length !== right.items.length) return false
    return left.items.every((node, index) => same(node, right.items![index], scope, before, after))
  }
  if (typeof left.value === 'number' || typeof right.value === 'number') {
    if (typeof left.value !== 'number' || typeof right.value !== 'number') return false
    const a = before.slice(left.start, left.end)
    const b = after.slice(right.start, right.end)
    if (a === b) return true
    if (scope === 'payload') return false
    if (decimalKey(a) !== decimalKey(b)) return false
    return scope === 'integer' ? isU64Token(a) === isU64Token(b) : true
  }
  return left.value === right.value
}

export function equivalentDraft(draft: ConfigDocument | undefined, raw: string): boolean {
  if (!draft || draft.duplicate) return false
  const result = readConfig(raw)
  return !!result && !result.duplicate && same(draft.root, result.root, 'root', draft.raw, raw)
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

  function diff(
    before: ConfigNode | undefined,
    after: ConfigNode | undefined,
    path: string[],
    scope: Scope,
  ): void {
    if (changes.size > MAX_CHANGES) return
    if (
      before &&
      after &&
      before.end - before.start === after.end - after.start &&
      source.slice(before.start, before.end) === text.slice(after.start, after.end)
    ) {
      return
    }
    const ordered = scope === 'rules'
    const key = JSON.stringify(path)
    const mark = changes.get(key)
    const descend = before?.fields || (!before && after?.fields?.size)
    if (descend && after?.fields && !ordered && !mark) {
      const names = new Set([...(before?.fields?.keys() ?? []), ...after.fields.keys()])
      for (const name of names) {
        diff(before?.fields?.get(name), after.fields.get(name), [...path, name], childScope(scope, name))
      }
      return
    }
    if (same(before, after, scope, source, text)) return
    let kind: ConfigChange['kind'] = 'set'
    if (!after) kind = 'removed'
    else if ((!before && !mark) || mark?.kind === 'added') kind = 'added'
    if (!after && mark?.kind === 'added' && !mark.id) changes.delete(key)
    else changes.set(key, { ...mark, path, kind, blocked: mark?.blocked ?? false })
  }
  diff(anchor.root, draft.root, [], 'root')
  return changes.size <= MAX_CHANGES ? [...changes.values()] : undefined
}

function validChanges(changes: ConfigChange[], saved: boolean): boolean {
  const ids = new Set<string>()
  const paths = new Set<string>()
  if (!Array.isArray(changes) || changes.length > MAX_CHANGES) return false
  return changes.every((change) => {
    if (!change || !Array.isArray(change.path) || change.path.length > MAX_PATH) return false
    if (!strings(change.path)) return false
    if (!change.path.length && (!change.id || change.kind !== 'removed')) return false
    if (!saved && change.blocked) return false
    if (change.path.length) {
      const key = JSON.stringify(change.path)
      if (paths.has(key)) return false
      paths.add(key)
    }
    if (change.id != null) {
      if (typeof change.id !== 'string' || !change.id || ids.has(change.id)) return false
      ids.add(change.id)
    } else if (saved) return false
    return ['set', 'added', 'removed'].includes(change.kind) && typeof change.blocked === 'boolean'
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

function object(value: unknown): boolean {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function strings(value: unknown): boolean {
  return Array.isArray(value) && value.every((item) => typeof item === 'string')
}

function optionalText(value: unknown): boolean {
  return value == null || typeof value === 'string'
}

function validEntry(row: ConfigFileEntry): boolean {
  if (!object(row) || typeof row.file !== 'string' || typeof row.summary !== 'string') return false
  if (![row.active, row.is_external, row.exists].every((flag) => typeof flag === 'boolean')) return false
  if (!optionalText(row.label)) return false
  if (!Number.isFinite(row.size) || !Number.isFinite(row.modified_at)) return false
  const sub = row.subscription
  if (sub == null) return true
  return (
    object(sub) &&
    optionalText(sub.name) &&
    typeof sub.url === 'string' &&
    typeof sub.auto_update === 'boolean' &&
    Number.isFinite(sub.interval_minutes) &&
    typeof sub.update_on_startup === 'boolean' &&
    (sub.last_checked_at == null || Number.isFinite(sub.last_checked_at)) &&
    (sub.last_updated_at == null || Number.isFinite(sub.last_updated_at)) &&
    optionalText(sub.last_error)
  )
}

// Reads can legitimately describe missing files, syntax errors or a non-ready
// subscription. Validate before the editor publishes any part of the snapshot.
export function readFilesInfo(info: ConfigFilesInfo, file?: string): ConfigFilesInfo | 'stale' | undefined {
  if (!object(info)) return
  const selected = info.selected_file
  if (file !== undefined && file !== selected) return 'stale'
  if (!Array.isArray(info.files) || !info.files.every(object)) return
  if (typeof selected !== 'string' || !selected.trim()) return
  const files = info.files.map((row) =>
    row.is_external === undefined ? { ...row, is_external: false } : row,
  )
  const matches = files.filter((row) => row.file === selected)
  const row = matches[0]
  if (!row || matches.length !== 1) return 'stale'
  if (!files.every(validEntry)) return
  if (file === undefined && (!row.active || files.filter((entry) => entry.active).length !== 1)) return
  if (typeof info.config_dir !== 'string' || typeof info.raw_text !== 'string') return
  if (!strings(info.project_overrides) || !strings(info.warnings)) return
  if (typeof info.has_jsonc_override !== 'boolean' || !optionalText(info.env_config_override)) return
  if (!object(info.env_status) || Object.values(info.env_status).some((flag) => typeof flag !== 'boolean'))
    return
  const valid = object(info.parsed) && info.parse_error == null
  const broken = info.parsed === null && typeof info.parse_error === 'string'
  if (!valid && !broken) return
  const edits = info.subscription_edits
  if (edits != null && (!row.subscription || !validEdits(edits))) return
  return { ...info, files }
}

// The wire result is untyped at runtime. Check every field consumed by the editor
// before it can reach either the warning channel or the selected profile.
export function saveRow(
  info: ConfigFilesInfo,
  file: string,
  content: string,
  revision?: string,
): ConfigFileEntry | undefined {
  if (!object(info) || info.selected_file !== file || typeof info.raw_text !== 'string') return
  if (!Array.isArray(info.files) || !info.files.every(validEntry)) return
  if (typeof info.config_dir !== 'string' || !strings(info.project_overrides)) return
  if (!strings(info.warnings)) return
  if (typeof info.has_jsonc_override !== 'boolean' || !optionalText(info.env_config_override)) return
  if (!object(info.env_status)) return
  if (Object.values(info.env_status).some((flag) => typeof flag !== 'boolean')) return
  if (!object(info.parsed) || info.parse_error != null) return
  const rows = info.files.filter((row) => row.file === file)
  const row = rows[0]
  if (rows.length !== 1 || !row?.exists) return
  const edits = info.subscription_edits
  if (revision === undefined) {
    if (row.subscription != null || edits != null || info.raw_text !== content) return
  } else {
    if (!row.subscription || !validEdits(edits)) return
    if (edits.status !== 'ready' && edits.status !== 'drift' && edits.status !== 'baseline_missing') return
    if (edits.changes.some((item) => item.blocked)) return
  }
  return row
}

export type PreviewDecision =
  | { kind: 'reject' }
  | { kind: 'apply' }
  | { kind: 'confirm'; hidden: number; visible: number }

const reject: PreviewDecision = { kind: 'reject' }
const apply: PreviewDecision = { kind: 'apply' }

function hits(groups: Set<string>, path: string[]): boolean {
  if (!groups.size) return false
  return path.some((_, i) => groups.has(groupKey(path.slice(0, i + 1))))
}

// Verify preview ownership, requested releases, and any extra released items that
// need user confirmation without mirroring the server's patch solver.
export function reviewPreview(
  preview: ConfigResetPreview,
  file: string,
  edits: SubscriptionEdits,
  released: readonly string[],
  target: ResetTarget,
  marks: readonly ConfigChange[] = edits.changes,
): PreviewDecision {
  if (!validEdits(edits) || (edits.status !== 'ready' && edits.status !== 'conflict')) return reject
  if (preview?.file !== file || preview.revision !== edits.revision) return reject
  if (typeof preview.raw_text !== 'string' || !validChanges(preview.changes, false)) return reject
  const parsed = readConfig(preview.raw_text)
  if (!parsed || parsed.duplicate) return reject

  const ledger = new Map(edits.changes.map((item) => [item.id!, item]))
  if (!Array.isArray(preview.release_ids) || preview.release_ids.length > ledger.size) return reject
  const next = new Set(preview.release_ids)
  if (next.size !== preview.release_ids.length) return reject
  if (!preview.release_ids.every((id) => ledger.has(id))) return reject

  const previous = new Set(released)
  if (previous.size !== released.length || !released.every((id) => next.has(id))) return reject
  if (edits.status === 'conflict' && ledger.size > 0 && !next.size) return reject
  if (edits.changes.some((item) => item.blocked && !next.has(item.id!))) return reject

  for (const item of preview.changes) {
    if (!item.id) continue
    if (next.has(item.id)) return reject
    const old = ledger.get(item.id)
    if (!old) return reject
    if (old.path.length && item.path.length && JSON.stringify(old.path) !== JSON.stringify(item.path)) {
      return reject
    }
  }

  if (target.kind === 'all') {
    return next.size === ledger.size && !preview.changes.length ? apply : reject
  }

  const picked = new Set(target.ids)
  if (!picked.size && !target.draft_paths.length) return reject
  if (picked.size !== target.ids.length || target.draft_paths.length > MAX_CHANGES) return reject
  const retained = edits.changes.filter((item) => !previous.has(item.id!))
  if (coversUnpickedChild(target, retained) || coversUnpickedChild(target, marks)) return reject

  const draft = new Set<string>()
  for (const path of target.draft_paths) {
    if (!path.length || path.length > MAX_PATH || !strings(path)) return reject
    draft.add(JSON.stringify(path))
  }
  if (draft.size !== target.draft_paths.length) return reject

  const expectedGroups = new Set(target.draft_paths.map(groupKey))
  for (const id of picked) {
    const item = ledger.get(id)
    if (!item || previous.has(id) || !next.has(id)) return reject
    if (item.path.length) expectedGroups.add(groupKey(item.path))
  }

  const currentPaths = new Map(marks.filter((item) => item.id).map((item) => [item.id!, item.path]))
  let hidden = 0
  let visible = 0
  for (const id of next) {
    if (previous.has(id) || picked.has(id)) continue
    const original = ledger.get(id)!.path
    if (original.length && hits(expectedGroups, original)) continue
    if ((currentPaths.get(id) ?? original).length) visible++
    else hidden++
  }
  return hidden || visible ? { kind: 'confirm', hidden, visible } : apply
}
