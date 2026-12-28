// @vitest-environment node
/// <reference types="node" />
// Runs every protocol sample from crates/proto/fixtures through the code that reads it.

import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'
import { RefConnection } from '../net/connection.ts'
import type { TransportHandlers } from '../net/transport.ts'
import { Transcript } from '../model/transcript.ts'
import type { ClientFrame, HistoryChange, ServerFrame, SessionEvent, SessionSnapshot } from './generated'

const FIXTURES = fileURLToPath(new URL('../../../crates/proto/fixtures', import.meta.url))
const LATER = 100_000

function fixtures<T>(directory: string): [string, T][] {
  const path = join(FIXTURES, directory)
  return readdirSync(path)
    .filter((name) => name.endsWith('.json'))
    .sort()
    .map((name) => [name, JSON.parse(readFileSync(join(path, name), 'utf8')) as T])
}

// Every variant must have a sample; adding a variant to the protocol makes these fail to compile.
const SESSION_EVENT_TYPES = {
  info: 0,
  message: 0,
  part: 0,
  delta: 0,
  removed: 0,
  reset: 0,
  permission: 0,
  permission_resolved: 0,
  question: 0,
  question_resolved: 0,
  queue: 0,
  error: 0,
  compaction_stream: 0,
  closed: 0,
} satisfies Record<SessionEvent['type'], 0>

const SERVER_FRAME_KINDS = {
  response: 0,
  event: 0,
  sessions: 0,
  toast: 0,
  notify: 0,
  config_changed: 0,
  groups_changed: 0,
  history_changed: 0,
  update_status: 0,
  update_applying: 0,
  restore_offer: 0,
} satisfies Record<ServerFrame['kind'], 0>
const HISTORY_CHANGE_KINDS = {
  upserted: 0,
  deleted: 0,
  pinned: 0,
  reload: 0,
} satisfies Record<HistoryChange['kind'], 0>

const REQUEST_OPS = [
  'hello',
  'get_config',
  'list_sessions',
  'list_history',
  'resolve_sessions',
  'create_session',
  'attach',
  'messages',
  'get_image',
  'get_goal_file',
  'detach',
  'watch_all',
  'prompt',
  'remove_queued',
  'shell',
  'abort',
  'permission_reply',
  'question_reply',
  'set_model',
  'set_agent',
  'rename',
  'set_title',
  'set_goal',
  'set_pinned',
  'set_cwd',
  'compact',
  'undo',
  'close',
  'delete',
  'expand_command',
  'list_files',
  'set_variant',
  'export',
  'peer_command',
  'mcp_status',
  'set_notify',
  'set_focus',
  'list_dirs',
  'reload_config',
  'get_config_files',
  'preview_config_reset',
  'save_config_file',
  'create_config_file',
  'select_config_file',
  'delete_config_file',
  'set_config_subscription',
  'refresh_config_subscription',
  'list_binaries',
  'complete_shell',
  'retry_now',
  'run_tool_now',
  'list_groups',
  'stash_all',
  'create_group',
  'rename_group',
  'set_group_locked',
  'delete_group',
  'add_to_group',
  'move_group_member',
  'remove_from_group',
  'merge_groups',
  'restore_group',
  'restore_group_member',
  'shutdown',
  'ping',
  'get_update_status',
  'check_update',
  'list_releases',
  'get_release_notes',
  'apply_update',
  'ack_updated',
  'answer_restore',
] satisfies ClientFrame['op'][]
describe('request samples', () => {
  const samples = fixtures<ClientFrame>('request')

  it('cover every op', () => {
    expect(new Set(samples.map(([, frame]) => frame.op))).toEqual(new Set(REQUEST_OPS))
  })
})

describe('server frame samples', () => {
  const samples = fixtures<ServerFrame>('server_frame')

  it('cover every kind', () => {
    expect(new Set(samples.map(([, frame]) => frame.kind))).toEqual(new Set(Object.keys(SERVER_FRAME_KINDS)))
  })
  it('cover every history change kind', () => {
    const changeKinds = samples.flatMap(([, frame]) =>
      frame.kind === 'history_changed' && frame.change ? [frame.change.kind] : [],
    )
    expect(new Set(changeKinds)).toEqual(new Set(Object.keys(HISTORY_CHANGE_KINDS)))
  })

  it('validates history_changed change payloads, total, and SessionInfo.closed_at', () => {
    const byName = new Map(samples)
    expect(byName.get('history_changed.json')).toEqual({ kind: 'history_changed' })

    const upserted = byName.get('history_changed_upserted.json')
    if (upserted?.kind === 'history_changed' && upserted.change?.kind === 'upserted') {
      expect(upserted.total).toBe(1)
      expect(typeof upserted.change.session.closed_at).toBe('number')
    } else {
      expect.fail('expected upserted history_changed fixture')
    }

    const pinned = byName.get('history_changed_pinned.json')
    if (pinned?.kind === 'history_changed' && pinned.change?.kind === 'pinned') {
      expect(pinned.total).toBe(1)
      expect(typeof pinned.change.session.pinned_at).toBe('number')
      expect(typeof pinned.change.session.closed_at).toBe('number')
    } else {
      expect.fail('expected pinned history_changed fixture')
    }

    expect(byName.get('history_changed_deleted.json')).toEqual({
      kind: 'history_changed',
      change: { kind: 'deleted', session_id: 'ses_a1b2c3d4' },
      total: 0,
    })
    expect(byName.get('history_changed_reload.json')).toEqual({
      kind: 'history_changed',
      change: { kind: 'reload' },
      total: 1,
    })
  })

  it.each(samples)('%s is read by the connection without complaint', (_name, frame) => {
    let handlers: TransportHandlers | undefined
    const connection = new RefConnection({
      connect: (h) => {
        handlers = h
        return { send: () => {}, close: () => {} }
      },
      client: 'test',
      cwd: '/',
    })
    const errors: Error[] = []
    const frames: string[] = []
    connection.onError((error) => errors.push(error))
    connection.onFrame((f) => frames.push(f.kind))
    connection.open()

    handlers!.message(JSON.stringify(frame))

    // A response nobody asked for is the one thing reported; every other frame is delivered.
    if (frame.kind === 'response') {
      expect(errors.map((e) => e.message)).toEqual(['response for unknown request'])
      expect(frames).toEqual([])
    } else expect({ errors: errors.length, frames }).toEqual({ errors: 0, frames: [frame.kind] })
  })
})

describe('session event samples', () => {
  const samples = fixtures<SessionEvent>('session_event')
  const attach = JSON.parse(readFileSync(join(FIXTURES, 'server_frame', 'response_attach.json'), 'utf8')) as {
    result: { snapshot: SessionSnapshot }
  }

  it('cover every type', () => {
    expect(new Set(samples.map(([, event]) => event.type))).toEqual(new Set(Object.keys(SESSION_EVENT_TYPES)))
  })

  it('the attach sample loads into blocks', () => {
    const transcript = new Transcript({ reportError: (message) => expect.fail(message) })
    transcript.load(attach.result.snapshot)
    transcript.flush(0)
    expect(transcript.blocks.length).toBeGreaterThan(0)
  })

  it.each(samples)('%s applies to a loaded transcript without complaint', (_name, event) => {
    const errors: string[] = []
    const transcript = new Transcript({ reportError: (message) => errors.push(message) })
    transcript.load(attach.result.snapshot)
    transcript.flush(0)

    transcript.apply(event, 0)
    transcript.flush(LATER)

    expect(errors).toEqual([])
  })

  it('builds message_instructions.json into a dedicated instructions block', () => {
    const entry = samples.find(([name]) => name === 'message_instructions.json')
    expect(entry).toBeDefined()
    const transcript = new Transcript({ reportError: (message) => expect.fail(message) })
    transcript.load(attach.result.snapshot)
    transcript.apply(entry![1], 0)
    transcript.flush(LATER)
    expect(transcript.blocks.at(-1)).toMatchObject({
      kind: 'instructions',
      messageId: 'msg_instr_01',
      paths: ['/home/user/project/src/AGENTS.md'],
    })
  })
})
