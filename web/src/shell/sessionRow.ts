// What a sidebar row or a tile header says about a session, from its SessionInfo.

import { formatElapsed } from '../model/format.ts'
import { oneLine } from '../model/oneLine.ts'
import type { SessionInfo, Todo } from '../proto/generated'
import { MS_PER_SECOND, SECONDS_PER_HOUR, SECONDS_PER_MINUTE } from '../time.ts'

export type RowState = 'idle' | 'busy' | 'compacting' | 'retrying' | 'permission' | 'question' | 'error'

// The dot and the mark of a row. A session that is idle but whose last turn ended in an error
// shows the error until the next turn starts (the backend clears `last_error`).
export function rowState(info: SessionInfo): RowState {
  switch (info.status.state) {
    case 'busy':
    case 'running':
      return 'busy'
    case 'compacting':
      return 'compacting'
    case 'retrying':
      return 'retrying'
    case 'waiting_permission':
      return 'permission'
    case 'waiting_question':
      return 'question'
    case 'idle':
      return info.last_error ? 'error' : 'idle'
  }
}

// Rows that need the user's attention are drawn apart from the rest.
export function needsAttention(state: RowState): boolean {
  return state === 'permission' || state === 'question' || state === 'error'
}

export function isWorkingSession(info: SessionInfo | undefined): boolean {
  if (!info) return false
  const state = rowState(info)
  return state !== 'idle' && state !== 'error'
}

export interface TodoProgress {
  done: number
  total: number
  complete: boolean // all done
}

// Cancelled items count for nothing, as in the TUI. Undefined when there is nothing to do.
export function todoProgress(todos: readonly Todo[] | undefined): TodoProgress | undefined {
  const counted = (todos ?? []).filter((todo) => todo.status !== 'cancelled')
  if (counted.length === 0) return undefined
  const done = counted.filter((todo) => todo.status === 'completed').length
  return { done, total: counted.length, complete: done === counted.length }
}

// The item to show as "now": the one in progress, else the first one still pending (as in the TUI).
export function currentTodo(todos: readonly Todo[] | undefined): Todo | undefined {
  const list = todos ?? []
  return list.find((todo) => todo.status === 'in_progress') ?? list.find((todo) => todo.status === 'pending')
}

// The turn's running time, or undefined while the session is idle.
export function runningTime(info: SessionInfo, now: number): string | undefined {
  return info.busy_since == null ? undefined : formatElapsed(now - info.busy_since)
}

// The last component of a directory: "/home/me/src/ref/" -> "ref".
export function dirName(path: string): string {
  const parts = path.split(/[\\/]/).filter((part) => part !== '')
  return parts[parts.length - 1] ?? path
}

// A session (live or from history) is labelled by its one-line title, then its name, then its directory, then its id.
export function sessionLabel(info: SessionInfo): string {
  return oneLine(info.title) || info.name.trim() || dirName(info.cwd) || info.id
}

export function liveLabel(info: SessionInfo): string {
  return sessionLabel(info)
}

export function historyLabel(info: SessionInfo): string {
  return sessionLabel(info)
}

const MS_PER_MINUTE = SECONDS_PER_MINUTE * MS_PER_SECOND
const MS_PER_HOUR = SECONDS_PER_HOUR * MS_PER_SECOND

export type RelativeTime =
  | { kind: 'justNow' }
  | { kind: 'minutes'; count: number }
  | { kind: 'hours'; count: number }
  | { kind: 'yesterday' }
  | { kind: 'date'; date: Date; withYear: boolean }

function startOfDay(time: number): number {
  const date = new Date(time)
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime()
}

// "just now", "5m ago", "3h ago" (today), "Yesterday", then the date (with the year from another year).
export function relativeTime(then: number, now: number): RelativeTime {
  const age = now - then
  if (age < MS_PER_MINUTE) return { kind: 'justNow' }

  const today = startOfDay(now)
  if (then >= today) {
    return age < MS_PER_HOUR
      ? { kind: 'minutes', count: Math.floor(age / MS_PER_MINUTE) }
      : { kind: 'hours', count: Math.floor(age / MS_PER_HOUR) }
  }
  const yesterday = startOfDay(today - 1)
  if (then >= yesterday) return { kind: 'yesterday' }

  const date = new Date(then)
  return { kind: 'date', date, withYear: date.getFullYear() !== new Date(now).getFullYear() }
}

// Walks `parent` up the live session list to find the root task for a spawned session.
// Returns undefined for user-created sessions (`parent === null`).
export function rootTaskOf(
  sessions: readonly SessionInfo[],
  info: SessionInfo,
): { id: string; name: string } | undefined {
  if (!info.parent) return undefined
  const byId = new Map(sessions.map((session) => [session.id, session]))
  const visited = new Set<string>([info.id])
  let current: SessionInfo = info
  while (current.parent) {
    if (visited.has(current.parent)) return { id: current.id, name: sessionLabel(current) }
    const parent = byId.get(current.parent)
    if (!parent) return { id: current.parent, name: current.parent }
    visited.add(parent.id)
    current = parent
  }
  return { id: current.id, name: sessionLabel(current) }
}

export function creatorLabel(byId: ReadonlyMap<string, SessionInfo>, parentId: string): string {
  const parent = byId.get(parentId)
  return parent ? sessionLabel(parent) : parentId
}

export function creatorKeywords(byId: ReadonlyMap<string, SessionInfo>, info: SessionInfo): string {
  if (!info.parent) return ''
  const parent = byId.get(info.parent)
  if (!parent) return info.parent
  const parts = [sessionLabel(parent), oneLine(parent.title), parent.name.trim(), info.parent].filter(
    (part) => part !== '',
  )
  return [...new Set(parts)].join(' ')
}
// Case-insensitive search over title, name, directory, id and creator; empty `query` keeps everything.
export function matchesQuery(info: SessionInfo, query: string, creator = ''): boolean {
  const wanted = query.trim().toLowerCase()
  if (wanted === '') return true
  return [info.title, info.name, info.cwd, info.id, info.parent ?? '', creator].some((field) =>
    field.toLowerCase().includes(wanted),
  )
}
