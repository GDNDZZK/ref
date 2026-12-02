import { describe, expect, it } from 'vitest'
import { info } from '../model/testMessages.ts'
import type { Todo } from '../proto/generated'
import {
  creatorKeywords,
  currentTodo,
  dirName,
  historyLabel,
  isWorkingSession,
  liveLabel,
  matchesQuery,
  relativeTime,
  rootTaskOf,
  rowState,
  sessionLabel,
  runningTime,
  todoProgress,
} from './sessionRow.ts'

const todo = (status: Todo['status']): Todo => ({ content: 'x', status })

describe('rowState', () => {
  it('follows the status', () => {
    expect(rowState(info({ status: { state: 'running' } }))).toBe('busy')
    expect(rowState(info({ status: { state: 'waiting_permission' } }))).toBe('permission')
    expect(rowState(info({ status: { state: 'waiting_question' } }))).toBe('question')
    expect(rowState(info({ status: { state: 'retrying', attempt: 1, next_at: 0, error: 'x' } }))).toBe(
      'retrying',
    )
    expect(rowState(info({ status: { state: 'compacting' } }))).toBe('compacting')
  })

  it('shows the error of the last turn on an idle session only', () => {
    expect(rowState(info({ last_error: 'boom' }))).toBe('error')
    expect(rowState(info({ last_error: 'boom', status: { state: 'busy' } }))).toBe('busy')
    expect(rowState(info())).toBe('idle')
  })

  it('identifies working sessions vs idle or failed ones', () => {
    expect(isWorkingSession(undefined)).toBe(false)
    expect(isWorkingSession(info())).toBe(false)
    expect(isWorkingSession(info({ last_error: 'boom' }))).toBe(false)
    expect(isWorkingSession(info({ status: { state: 'busy' } }))).toBe(true)
    expect(isWorkingSession(info({ status: { state: 'waiting_permission' } }))).toBe(true)
    expect(isWorkingSession(info({ status: { state: 'waiting_question' } }))).toBe(true)
  })
})

describe('todoProgress', () => {
  it('does not count cancelled items', () => {
    const todos = [todo('completed'), todo('in_progress'), todo('pending'), todo('cancelled')]
    expect(todoProgress(todos)).toEqual({ done: 1, total: 3, complete: false })
  })

  it('is complete when everything counted is done', () => {
    expect(todoProgress([todo('completed'), todo('cancelled'), todo('completed')])).toEqual({
      done: 2,
      total: 2,
      complete: true,
    })
  })

  it('is absent without todos', () => {
    expect(todoProgress([])).toBeUndefined()
    expect(todoProgress(undefined)).toBeUndefined()
    expect(todoProgress([todo('cancelled')])).toBeUndefined()
  })
})

describe('currentTodo', () => {
  const named = (content: string, status: Todo['status']): Todo => ({ content, status })

  it('is the item in progress, even after pending ones', () => {
    const todos = [named('a', 'pending'), named('b', 'in_progress'), named('c', 'in_progress')]
    expect(currentTodo(todos)?.content).toBe('b')
  })

  it('is the first pending item when none is in progress', () => {
    const todos = [named('a', 'completed'), named('b', 'pending'), named('c', 'pending')]
    expect(currentTodo(todos)?.content).toBe('b')
  })

  it('skips cancelled and completed items, and is absent when nothing is left', () => {
    expect(currentTodo([named('a', 'cancelled'), named('b', 'pending')])?.content).toBe('b')
    expect(currentTodo([named('a', 'completed'), named('b', 'cancelled')])).toBeUndefined()
    expect(currentTodo([])).toBeUndefined()
    expect(currentTodo(undefined)).toBeUndefined()
  })
})

describe('runningTime', () => {
  it('has a running time only while busy', () => {
    expect(runningTime(info({ busy_since: 1000 }), 6000)).toBe('5s')
    expect(runningTime(info(), 6000)).toBeUndefined()
  })
})

describe('names', () => {
  it('takes the last component of a directory', () => {
    expect(dirName('/home/me/ref/')).toBe('ref')
    expect(dirName('C:\\work\\app')).toBe('app')
    expect(dirName('/')).toBe('/')
  })

  it('labels live and history sessions uniformly by one-line title, then name, then directory, then id', () => {
    expect(sessionLabel(info({ title: 'Fix it', name: 'parser' }))).toBe('Fix it')
    expect(sessionLabel(info({ title: 'Fix\n\n it \u0007 now', name: 'parser' }))).toBe('Fix it now')
    expect(sessionLabel(info({ title: '  ', name: 'parser' }))).toBe('parser')
    expect(sessionLabel(info({ title: '', name: ' ', cwd: '/home/me/ref/' }))).toBe('ref')
    expect(sessionLabel(info({ id: 'ses_fallback', title: '', name: '', cwd: '' }))).toBe('ses_fallback')

    const mixed = info({ title: 'Fix it', name: 'parser', live: true })
    const past = info({ title: 'Fix it', name: 'parser', live: false })
    expect(liveLabel(mixed)).toBe('Fix it')
    expect(historyLabel(mixed)).toBe('Fix it')
    expect(liveLabel(past)).toBe('Fix it')
    expect(historyLabel(past)).toBe('Fix it')
    expect(liveLabel(info({ title: 'Fix\n  it\tnow', name: ' ' }))).toBe('Fix it now')
    expect(liveLabel(info({ title: '', name: '', cwd: '/home/me/ref/' }))).toBe('ref')
  })
})

describe('relativeTime', () => {
  const now = new Date(2026, 9, 31, 15, 0, 0).getTime()
  const at = (hours: number, minutes = 0, day = 31, year = 2026) =>
    new Date(year, 9, day, hours, minutes).getTime()

  it('counts minutes and hours within today', () => {
    expect(relativeTime(now - 30_000, now)).toEqual({ kind: 'justNow' })
    expect(relativeTime(at(14, 55), now)).toEqual({ kind: 'minutes', count: 5 })
    expect(relativeTime(at(12, 0), now)).toEqual({ kind: 'hours', count: 3 })
  })

  it('says yesterday for the previous calendar day, even when it is under 24 hours ago', () => {
    expect(relativeTime(at(23, 30, 30), now)).toEqual({ kind: 'yesterday' })
  })

  it('gives the date after that, with the year from another year', () => {
    expect(relativeTime(at(9, 0, 4), now)).toMatchObject({ kind: 'date', withYear: false })
    expect(relativeTime(at(9, 0, 4, 2025), now)).toMatchObject({ kind: 'date', withYear: true })
  })
})

describe('matchesQuery', () => {
  const session = info({ title: 'Fix the Parser', name: 'work', cwd: '/home/me/ref', id: 'ses_abc' })

  it('looks in title, name, directory and id, ignoring case', () => {
    for (const query of ['parser', 'WORK', 'me/ref', 'ses_ab'])
      expect(matchesQuery(session, query)).toBe(true)
    expect(matchesQuery(session, 'nothing')).toBe(false)
  })

  it('keeps everything for an empty query', () => {
    expect(matchesQuery(session, '  ')).toBe(true)
  })

  it('matches creator id and optional creator name', () => {
    const child = info({ id: 's2', name: 'worker', parent: 'ses_lead' })
    expect(matchesQuery(child, 'ses_lead')).toBe(true)
    expect(matchesQuery(child, 'orchestrator', 'orchestrator')).toBe(true)
  })
})

describe('rootTaskOf and creatorKeywords', () => {
  it('walks parent up the live list and returns undefined for user-created sessions', () => {
    const lead = info({ id: 's_lead', name: 'lead', title: '', parent: null })
    const worker = info({ id: 's_worker', name: 'worker', title: '', parent: 's_lead' })
    const leaf = info({ id: 's_leaf', name: 'leaf', title: '', parent: 's_worker' })
    const orphan = info({ id: 's_orphan', name: 'orphan', title: '', parent: 's_gone' })
    const titledLead = info({ id: 's_titled', name: 'lead', title: 'Lead Task', parent: null })
    const titledChild = info({ id: 's_tchild', name: 'child', title: '', parent: 's_titled' })
    const live = [lead, worker, leaf, orphan, titledLead, titledChild]

    expect(rootTaskOf(live, lead)).toBeUndefined()
    expect(rootTaskOf(live, worker)).toEqual({ id: 's_lead', name: 'lead' })
    expect(rootTaskOf(live, leaf)).toEqual({ id: 's_lead', name: 'lead' })
    expect(rootTaskOf(live, orphan)).toEqual({ id: 's_gone', name: 's_gone' })
    expect(rootTaskOf(live, titledChild)).toEqual({ id: 's_titled', name: 'Lead Task' })
  })

  it('guards against cycles in parent references', () => {
    const a = info({ id: 'a', name: 'alpha', title: '', parent: 'b' })
    const b = info({ id: 'b', name: 'beta', title: '', parent: 'a' })
    expect(rootTaskOf([a, b], a)).toEqual({ id: 'b', name: 'beta' })
  })

  it('builds creator search keywords with name, title, and id', () => {
    const lead = info({ id: 's_lead', name: 'lead', title: 'Lead Task', parent: null })
    const child = info({ id: 's_child', name: 'child', parent: 's_lead' })
    const orphan = info({ id: 's_orphan', name: 'orphan', parent: 's_gone' })
    const byId = new Map([lead, child, orphan].map((s) => [s.id, s]))
    expect(creatorKeywords(byId, lead)).toBe('')
    expect(creatorKeywords(byId, child)).toBe('Lead Task lead s_lead')
    expect(creatorKeywords(byId, orphan)).toBe('s_gone')
  })
})
