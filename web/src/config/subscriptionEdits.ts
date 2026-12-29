import { inject, provide, type InjectionKey } from 'vue'
import type {
  ConfigChange,
  ConfigFileEntry,
  ConfigFilesInfo,
  ConfigResetPreview,
  ResetTarget,
  SubscriptionEdits,
} from '../proto/generated'
import { readConfig, type ConfigDocument, type ConfigNode } from './configPreview.ts'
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
  if (left.numberKey || right.numberKey) {
    if (left.numberKey !== right.numberKey) return false
    if (scope !== 'integer' && scope !== 'payload') return true
    const a = before.slice(left.start, left.end)
    const b = after.slice(right.start, right.end)
    return scope === 'integer' ? isU64Token(a) === isU64Token(b) : a === b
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
export function readFilesInfo(
  info: ConfigFilesInfo,
  file?: string,
): ConfigFilesInfo | 'stale' | undefined {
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
  if (!object(info.env_status) || Object.values(info.env_status).some((flag) => typeof flag !== 'boolean')) return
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
    if (!row.subscription || !validEdits(edits) || edits.status !== 'ready') return
    if (edits.changes.some((item) => item.blocked)) return
  }
  return row
}

type PreviewDecision =
  | { kind: 'reject' }
  | { kind: 'apply' }
  | { kind: 'confirm'; hidden: number; visible: number }

const reject: PreviewDecision = { kind: 'reject' }
const apply: PreviewDecision = { kind: 'apply' }

function hits(groups: Set<string>, path: string[]): boolean {
  if (!groups.size) return false
  return path.some((_, i) => groups.has(groupKey(path.slice(0, i + 1))))
}

type KnownPaths = ReadonlyMap<string, readonly string[]>
type PutKinds = ReadonlyMap<string, 'set' | 'added'>
export type ResetEvidence = Readonly<{ paths: KnownPaths; puts: PutKinds }>
type ReviewEvidence = {
  known: KnownPaths
  puts?: PutKinds
  marks: readonly ConfigChange[]
  draft: ConfigDocument | undefined
}
type AliasFacts = { present: Set<string>; written: Set<string>; whole: Set<string> }
type ScopeIndex = {
  paths: Map<string, string[]>
  literal: Set<string>
  parents: Set<string>
  aliases: Map<string, AliasFacts>
}

// A new revision may allocate fresh IDs. Only reuse of a previously known
// ID is constrained; omission or redaction is not evidence of a move.
export function matchesKnownPaths(
  prior: SubscriptionEdits,
  known: KnownPaths,
  changes: readonly ConfigChange[],
): boolean {
  const paths = new Map(prior.changes.map(({ id, path }) => [id!, path.length ? path : known.get(id!)]))
  return changes.every(({ id, path }) => {
    const old = id && paths.get(id)
    return !old || !path.length || JSON.stringify(old) === JSON.stringify(path)
  })
}

// Mirror subscription_patch::public_removal, not the UI label allowlist.
// A saved removal at one of these exact paths would never have been hidden.
const PUBLIC_ROOTS = new Set([
  '$name',
  '$schema',
  'model',
  'small_model',
  'default_agent',
  'permission',
  'delay',
  'tools',
  'provider',
  'enabled_providers',
  'disabled_providers',
  'agent',
  'mode',
  'mcp',
  'command',
  'proxy',
  'update',
  'retry',
  'instructions',
  'images',
  'compaction',
  'skills',
  'tui',
])
const PUBLIC_FIELDS = new Map([
  ['retry', ['max_delay', 'respect_headers', 'respect_body_fields', 'parse_error_text']],
  ['images', ['auto_resize']],
  ['update', ['check', 'prerelease', 'auto_download']],
  ['compaction', ['auto', 'recommend', 'threshold']],
])

function publicRemoval(path: readonly string[]): boolean {
  if (path.length === 1) return PUBLIC_ROOTS.has(path[0]!)
  return path.length === 2 && !!PUBLIC_FIELDS.get(path[0]!)?.includes(path[1]!)
}

function literalPresent(result: ConfigDocument, path: readonly string[]): boolean {
  let node: ConfigNode | undefined = result.root
  for (const segment of path) node = node?.fields?.get(segment)
  return node !== undefined
}

// Only accepted preview rows can refine a redacted ID. This is a tentative
// union, not an edit to the old evidence or a source of new reset authority.
function collectPaths(
  edits: SubscriptionEdits,
  known: KnownPaths,
  changes: readonly ConfigChange[],
): (ScopeIndex & { known: Map<string, string[]> }) | undefined {
  if (!matchesKnownPaths(edits, known, changes)) return
  const saved = new Map(edits.changes.map(({ id, path }) => [id!, path]))
  const result = new Map<string, string[]>()
  for (const [id, path] of known) {
    if (saved.get(id)?.length !== 0 || !path.length) return
    result.set(id, [...path])
  }
  const seen = new Set<string>()
  for (const { id, path, kind } of changes) {
    if (!id) continue
    const original = saved.get(id)
    if (!original || seen.has(id)) return
    seen.add(id)
    if (!original.length && path.length) {
      if ((kind !== 'set' && kind !== 'added') || publicRemoval(path)) return
      result.set(id, [...path])
    }
  }
  const paths = new Map<string, string[]>()
  const literal = new Set<string>()
  const parents = new Set<string>()
  for (const [id, original] of saved) {
    const path = original.length ? original : result.get(id)
    if (!path) continue
    if (path.length > MAX_PATH || !strings(path)) return
    const key = JSON.stringify(path)
    if (literal.has(key) || parents.has(key)) return
    for (let i = 1; i < path.length; i++) {
      const parent = JSON.stringify(path.slice(0, i))
      if (literal.has(parent)) return
      parents.add(parent)
    }
    paths.set(id, path)
    literal.add(key)
  }
  return { known: result, paths, literal, parents, aliases: new Map() }
}

export function nextKnownPaths(
  edits: SubscriptionEdits,
  known: KnownPaths,
  changes: readonly ConfigChange[],
): Map<string, string[]> | undefined {
  return collectPaths(edits, known, changes)?.known
}

// Only reused IDs at their original literal paths reach this check. The
// latest upstream used for set vs added stays fixed until a new baseline.
function nextPutKinds(
  prior: SubscriptionEdits,
  old: ResetEvidence,
  rows: readonly ConfigChange[],
): Map<string, 'set' | 'added'> | undefined {
  const saved = new Map(prior.changes.map((item) => [item.id!, item]))
  for (const [id, path] of old.paths) {
    if (saved.get(id)?.kind !== 'removed' || publicRemoval(path)) return
  }
  for (const [id, kind] of old.puts) {
    const pin = saved.get(id)
    if (pin?.kind !== 'removed' || (!pin.path.length && !old.paths.has(id))) return
    if (kind !== 'set' && kind !== 'added') return
  }
  const puts = new Map(old.puts)
  for (const { id, kind } of rows) {
    if (!id) continue
    const pin = saved.get(id)
    if (!pin) return
    if (kind === 'removed') {
      // A saved tombstone can survive even after a preview showed an addition.
      if (pin.kind === 'added') return
      continue
    }
    const expected = pin.kind === 'removed' ? old.puts.get(id) : pin.kind
    if (expected !== undefined && expected !== kind) return
    if (pin.kind === 'removed') puts.set(id, kind)
  }
  return puts
}

// Copy evidence for installation only after the entire preview was accepted.
export function nextResetEvidence(
  prior: SubscriptionEdits,
  old: ResetEvidence,
  changes: readonly ConfigChange[],
): ResetEvidence | undefined {
  const paths = nextKnownPaths(prior, old.paths, changes)
  if (!paths) return
  const puts = nextPutKinds(prior, old, changes)
  if (puts) return { paths, puts }
}

function aliasFacts(saved: ConfigDocument, path: string[], alias: Alias, index: ScopeIndex): AliasFacts {
  const key = groupKey(path.slice(0, alias.index + 1))
  let facts = index.aliases.get(key)
  if (!facts) {
    // A draft-only group has no saved writers but can still be occupied in E.
    let node: ConfigNode | undefined = saved.root
    for (const segment of path.slice(0, alias.index)) node = node?.fields?.get(segment)
    const present = new Set(alias.names.filter((name) => node?.fields?.has(name)))
    facts = { present, written: new Set(), whole: new Set() }
    index.aliases.set(key, facts)
  }
  return facts
}

// check_aliases: an untouched existing spelling precludes even a descendant
// tombstone at another spelling. Only a whole removal may oppose a writer.
function compatible(facts: AliasFacts, name: string, whole: boolean): boolean {
  for (const other of facts.present) {
    if (other !== name && !facts.written.has(other)) return false
  }
  for (const other of facts.written) {
    if (other !== name && !whole) return false
  }
  return true
}

function indexScope(saved: ConfigDocument, ledger: Map<string, ConfigChange>, index: ScopeIndex): boolean {
  for (const [id, path] of index.paths) {
    let node: ConfigNode | undefined = saved.root
    let scope: Scope = 'root'
    for (const key of path) {
      if (scope === 'rules' || (node && !node.fields)) return false
      node = node?.fields?.get(key)
      scope = childScope(scope, key)
    }
    const removed = ledger.get(id)!.kind === 'removed'
    if (removed !== (node === undefined)) return false
    const alias = aliasAt(path)
    if (!alias) continue
    const facts = aliasFacts(saved, path, alias, index)
    const name = path[alias.index]!
    if (!removed) facts.written.add(name)
    else if (path.length === alias.index + 1) facts.whole.add(name)
  }
  for (const path of index.paths.values()) {
    const alias = aliasAt(path)
    if (!alias) continue
    const facts = aliasFacts(saved, path, alias, index)
    const name = path[alias.index]!
    if (!compatible(facts, name, facts.whole.has(name))) return false
  }
  return true
}

// Shape and identity were checked by the caller. A receipt can allocate new
// IDs; they neither teach us old paths nor compete for slots in the old patch.
function checkedScope(
  prior: SubscriptionEdits,
  old: ResetEvidence,
  changes: readonly ConfigChange[],
  saved: ConfigDocument,
  result: ConfigDocument,
  receipt: boolean,
): ScopeIndex | undefined {
  if (saved.duplicate || result.duplicate) return
  const ledger = new Map(prior.changes.map((item) => [item.id!, item]))
  const rows = receipt ? changes.filter(({ id }) => id && ledger.has(id)) : changes
  const index = collectPaths(prior, old.paths, rows)
  if (!index || !nextPutKinds(prior, old, rows)) return
  for (const { id, path } of rows) {
    if (!id) continue
    if (path.length) {
      if (!ledger.get(id)!.path.length && !literalPresent(result, path)) return
    } else {
      const location = index.paths.get(id)
      if (location && literalPresent(result, location)) return
    }
  }
  // Check even omitted and released operations against E, using their saved
  // actions. In particular a newly visible Put was a removal, not a writer.
  return indexScope(saved, ledger, index) ? index : undefined
}

// A missing ancestor is possible: deleting a child need not insert it in E.
// Check literal prefixes, not sibling branches of a deep Put.
function openBranch(saved: ConfigDocument, path: string[], index: ScopeIndex): boolean {
  if (path.length >= MAX_PATH) return false
  let node: ConfigNode | undefined = saved.root
  let scope: Scope = 'root'
  for (const [i, key] of path.entries()) {
    if (index.literal.has(JSON.stringify(path.slice(0, i + 1)))) return false
    node = node?.fields?.get(key)
    scope = childScope(scope, key)
    if (scope === 'rules' || (node && !node.fields)) return false
  }
  return true
}

function mayContainRemoval(saved: ConfigDocument, path: string[], index: ScopeIndex): boolean {
  const alias = aliasAt(path)
  if (alias && !compatible(aliasFacts(saved, path, alias, index), path[alias.index]!, false)) return false
  return openBranch(saved, path, index)
}

function spellings(path: string[], alias: Alias): string[][] {
  return alias.names.map((name) => {
    const candidate = [...path]
    candidate[alias.index] = name
    return candidate
  })
}

// Possible exact removals at a canonical prefix, preserving the suffix.
function aliasSlots(saved: ConfigDocument, path: string[], index: ScopeIndex): Set<string> {
  const slots = new Set<string>()
  const alias = aliasAt(path)
  if (!alias) return slots
  const facts = aliasFacts(saved, path, alias, index)
  for (const candidate of spellings(path, alias)) {
    const key = JSON.stringify(candidate)
    if (index.literal.has(key) || index.parents.has(key)) continue
    if (!compatible(facts, candidate[alias.index]!, path.length === alias.index + 1)) continue
    if (!openBranch(saved, candidate.slice(0, -1), index)) continue
    let node: ConfigNode | undefined = saved.root
    for (const segment of candidate) node = node?.fields?.get(segment)
    if (!node) slots.add(key)
  }
  return slots
}

type PathSide = { exact: Set<string>; prefixes: Set<string> }
type ReleaseCut = { released: PathSide; kept: PathSide }

function touches(side: PathSide, path: string[]): boolean {
  return hits(side.exact, path) || side.prefixes.has(groupKey(path))
}

function addPath(side: PathSide, path: string[]): void {
  side.exact.add(groupKey(path))
  for (let i = 1; i <= path.length; i++) side.prefixes.add(groupKey(path.slice(0, i)))
}

// Only the returned operations compete for literal slots. The old index can
// locate a redacted Remove, but its other rows are not part of this patch.
function checkBody(
  changes: readonly ConfigChange[],
  old: ScopeIndex,
  prior: SubscriptionEdits,
  released: ReadonlySet<string>,
  saved: ConfigDocument,
  result: ConfigDocument,
  sent?: ConfigDocument,
): PathSide | undefined {
  // A retained operation owns only its exact literal path, not its aliases or descendants.
  const owners = new Map<string, ConfigChange>()
  for (const pin of prior.changes) {
    const path = old.paths.get(pin.id!)
    if (path?.length && !released.has(pin.id!)) owners.set(JSON.stringify(path), pin)
  }

  const literal = new Set<string>()
  const parents = new Set<string>()
  const located: { path: string[]; removed: boolean; revivedAdded: boolean }[] = []
  for (const row of changes) {
    const removed = row.kind === 'removed'
    let path = row.path
    if (!path.length) {
      if (!removed || !row.id) return
      const known = old.paths.get(row.id)
      if (!known) continue
      path = known
    }
    if (!path.length || path.length > MAX_PATH) return
    if (removed) {
      const visible = publicRemoval(path) || (!row.id && !!sent && literalPresent(saved, path))
      if (visible !== (row.path.length > 0)) return
    }
    const key = JSON.stringify(path)
    if (literal.has(key) || parents.has(key)) return
    const owner = owners.get(key)
    if (owner && (!row.id || row.id !== owner.id)) return
    for (let i = 1; i < path.length; i++) {
      const prefix = JSON.stringify(path.slice(0, i))
      if (literal.has(prefix)) return
      parents.add(prefix)
    }
    literal.add(key)
    const revivedAdded = owner?.kind === 'removed' && row.kind === 'added'
    located.push({ path, removed, revivedAdded })
  }

  // Compare disjoint subtrees only. A Save already checked the whole draft.
  const live: PathSide = { exact: new Set(), prefixes: new Set() }
  for (const { path, removed, revivedAdded } of located) {
    let scope: Scope = 'root'
    let before: ConfigNode | undefined = sent?.root
    let after: ConfigNode | undefined = result.root
    for (const key of path) {
      if (scope === 'rules' || (after && !after.fields) || (before && !before.fields)) return
      scope = childScope(scope, key)
      before = before?.fields?.get(key)
      after = after?.fields?.get(key)
    }
    if (removed !== (after === undefined)) return
    // After a Remove, adding a nonempty ordinary object splits it into fresh child operations.
    if (revivedAdded && scope !== 'rules' && after?.fields?.size) return
    if (sent && !same(before, after, scope, sent.raw, result.raw)) return
    addPath(live, path)
  }
  return live
}

// Preview selects descendants together and cannot leave an unselected
// ancestor. Thus comparable saved paths must stay on the same side, even
// when the evidence that proves this only arrives in a later response.
function releaseCut(index: ScopeIndex, ids: Set<string>): ReleaseCut | undefined {
  const released: PathSide = { exact: new Set(), prefixes: new Set() }
  const kept: PathSide = { exact: new Set(), prefixes: new Set() }
  for (const [id, path] of index.paths) {
    const isReleased = ids.has(id)
    if (touches(isReleased ? kept : released, path)) return
    addPath(isReleased ? released : kept, path)
  }
  return { released, kept }
}

export function matchesSavedScope(
  prior: SubscriptionEdits,
  known: ResetEvidence,
  changes: readonly ConfigChange[],
  base: string,
  raw: string,
  released: readonly string[],
): boolean {
  if (prior.status === 'conflict' && !released.length) return false
  const saved = readConfig(base)
  const result = readConfig(raw)
  if (!saved || !result) return false
  const index = checkedScope(prior, known, changes, saved, result, true)
  // Only our accumulated Preview releases, not a selection rule for legacy writes.
  const previous = new Set(released)
  if (!index || !releaseCut(index, previous)) return false
  return !!checkBody(changes, index, prior, previous, saved, result)
}

function reviewItems(
  saved: ConfigDocument,
  ledger: Map<string, ConfigChange>,
  previous: Set<string>,
  next: Set<string>,
  target: Extract<ResetTarget, { kind: 'items' }>,
  evidence: ReviewEvidence,
  index: ScopeIndex,
  priorCut: ReleaseCut,
  nextCut: ReleaseCut,
  live: PathSide,
): PreviewDecision {
  const picked = new Set(target.ids)
  if (!picked.size && !target.draft_paths.length) return reject
  if (picked.size !== target.ids.length || target.draft_paths.length > MAX_CHANGES) return reject
  const retained = [...ledger.values()].filter((item) => !previous.has(item.id!))
  if (coversUnpickedChild(target, retained) || coversUnpickedChild(target, evidence.marks)) return reject

  const draft = new Set<string>()
  for (const path of target.draft_paths) {
    if (!path.length || path.length > MAX_PATH || !strings(path)) return reject
    draft.add(JSON.stringify(path))
  }
  if (draft.size !== target.draft_paths.length) return reject
  const direct = new Set(target.draft_paths.map(groupKey))
  const groups = new Set(direct)
  const sources = [...target.draft_paths]
  let unknownTargets = 0
  for (const id of picked) {
    const item = ledger.get(id)
    if (!item || previous.has(id) || !next.has(id)) return reject
    const path = index.paths.get(id)
    if (!path) {
      unknownTargets++
      continue
    }
    sources.push(path)
    groups.add(groupKey(path))
    if (item.path.length) direct.add(groupKey(path))
  }

  for (const [id, path] of index.paths) {
    // A newly released path was hit by this selection. Older releases can be re-edited.
    if (previous.has(id)) continue
    if (draft.has(JSON.stringify(path)) || (next.has(id) && touches(live, path))) return reject
  }
  // Draft paths are not themselves in the saved ledger.
  if (sources.some((path) => touches(nextCut.kept, path) || touches(live, path))) return reject
  const marks = new Map(evidence.marks.map((item) => [item.id, item.path]))
  const reverse: string[][] = []
  let hidden = 0
  let visible = 0
  let unknownExtras = 0
  for (const id of next) {
    if (previous.has(id) || picked.has(id)) continue
    const original = ledger.get(id)!.path
    if (original.length && hits(direct, original)) continue
    if ((marks.get(id) ?? original).length) visible++
    else hidden++
    const path = index.paths.get(id)
    if (!path) unknownExtras++
    else if (!hits(groups, path)) reverse.push(path)
  }
  if (!hidden && !visible) return apply

  // A reverse target needs a free slot and must hit every retained member
  // under that prefix. Prefer the shortest feasible prefix: all members it
  // can explain then share one target. With a writer only the root can work.
  const slots = new Set<string>()
  const reserved = new Set<string>()
  let subtree = false
  function available(path: string[]): Set<string> {
    if (touches(priorCut.released, path) || touches(nextCut.kept, path) || touches(live, path)) {
      return new Set()
    }
    const free = aliasSlots(saved, path, index)
    for (const key of free) if (draft.has(key)) free.delete(key)
    return free
  }
  for (const path of reverse) {
    const alias = aliasAt(path)
    if (!alias || !unknownTargets) return reject
    const root = alias.index + 1
    const limit = aliasFacts(saved, path, alias, index).written.size ? root : path.length
    let covered = false
    for (let i = root; i <= limit; i++) {
      const prefix = path.slice(0, i)
      const group = groupKey(prefix)
      if (reserved.has(group)) {
        covered = true
        break
      }
      const free = available(prefix)
      if (!free.size) continue
      reserved.add(group)
      if (reserved.size > unknownTargets) return reject
      for (const key of free) slots.add(key)
      // Reserving one spelling does not seal the writing spelling's
      // descendants. The reserved tombstone itself cannot have children.
      for (const alternate of spellings(prefix, alias)) {
        if (free.size === 1 && free.has(JSON.stringify(alternate))) continue
        if (mayContainRemoval(saved, alternate, index)) subtree = true
      }
      covered = true
      break
    }
    if (!covered) return reject
  }
  for (const path of sources) {
    if (!unknownExtras || subtree) break
    // A released descendant rules out an exact slot, not sibling branches.
    if (hits(priorCut.released.exact, path)) continue
    const alias = aliasAt(path)
    if (alias) {
      for (const key of available(path)) slots.add(key)
      subtree = spellings(path, alias).some((p) => mayContainRemoval(saved, p, index))
    } else if (draft.has(JSON.stringify(path))) subtree = mayContainRemoval(saved, path, index)
  }
  // A remaining anonymous target and anonymous extras could form an entirely
  // redacted alias group, but only if some dynamic parent can still exist.
  const opaquePair =
    unknownTargets > reserved.size &&
    ['provider', 'agent', 'mode', 'mcp'].some(
      (root) => !live.exact.has(groupKey([root])) && mayContainRemoval(saved, [root], index),
    )
  if (!subtree && !opaquePair && unknownExtras + reserved.size > slots.size) return reject
  return { kind: 'confirm', hidden, visible }
}

function sameOutside(sent: ConfigDocument, result: ConfigDocument, roots: Set<string>): boolean {
  const left = sent.root.fields
  const right = result.root.fields
  if (!left || !right || sent.duplicate) return false
  for (const key of new Set([...left.keys(), ...right.keys()])) {
    if (roots.has(key)) continue
    if (!same(left.get(key), right.get(key), childScope('root', key), sent.raw, result.raw)) return false
  }
  return true
}

export function reviewPreview(
  preview: ConfigResetPreview,
  file: string,
  edits: SubscriptionEdits,
  released: readonly string[],
  target: ResetTarget,
  saved: ConfigDocument | undefined,
  evidence: ReviewEvidence,
): PreviewDecision {
  if (!validEdits(edits) || preview?.file !== file || preview.revision !== edits.revision) return reject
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
  if (edits.status === 'conflict' && !next.size) return reject
  if (edits.changes.some((item) => item.blocked && !next.has(item.id!))) return reject
  if (!saved || saved.duplicate || preview.changes.some((item) => item.id && next.has(item.id))) return reject
  const old = { paths: evidence.known, puts: evidence.puts ?? new Map() }
  const index = checkedScope(edits, old, preview.changes, saved, parsed, false)
  if (!index) return reject
  const priorCut = releaseCut(index, previous)
  const nextCut = releaseCut(index, next)
  if (!priorCut || !nextCut || !evidence.draft || evidence.draft.duplicate) return reject
  const live = checkBody(preview.changes, index, edits, next, saved, parsed, evidence.draft)
  if (!live) return reject
  if (target.kind === 'all') return next.size === ledger.size && !preview.changes.length ? apply : reject
  // Only the first conflict preview can introduce unrelated upstream edits.
  // Neither extra releases nor returned markers can widen the selected roots.
  const sameBasis = edits.status === 'ready' || (edits.status === 'conflict' && previous.size > 0)
  if (sameBasis && target.ids.every((id) => index.paths.has(id))) {
    const roots = new Set(target.draft_paths.map((path) => path[0]!))
    for (const id of target.ids) roots.add(index.paths.get(id)![0]!)
    if (!sameOutside(evidence.draft, parsed, roots)) return reject
  }
  return reviewItems(saved, ledger, previous, next, target, evidence, index, priorCut, nextCut, live)
}
