// The protocol's requests as typed methods. The result shapes are the ones in
// crates/proto/fixtures/server_frame/response_*.json.

import type {
  ConfigFilesInfo,
  ConfigResetPreview,
  ConfigSubscriptionInput,
  GoalFileContent,
  GoalUpdate,
  ImageData,
  McpServerStatus,
  Message,
  ModelRef,
  NamedImage,
  NotifyKind,
  ReleaseListPage,
  ReleaseSummary,
  Request,
  ResetTarget,
  ServerConfigInfo,
  SessionGoal,
  SessionInfo,
  SessionSnapshot,
  StashGroup,
  UpdateStatusInfo,
} from '../proto/generated'
import { PROTOCOL_VERSION } from '../proto/generated'
import { RefError, type RefConnection } from './connection.ts'
import { acceptDirectImage, acceptLink, type ImageLink } from './imageGet.ts'

export type ShellCompletionItem = { value: string; description?: string }
export interface MessagesPage {
  messages: Message[]
  more_before: boolean
  start_seq: number
  end_seq: number
}
export interface HistoryPage {
  sessions: SessionInfo[]
  total: number
  legacy?: boolean
}
export interface CheckUpdateResult {
  status: UpdateStatusInfo
  catalog?: ReleaseListPage
}
export interface RestoreFailure {
  session_id: string
  name: string
  error: string
}
export interface RestoreAnswer {
  restored_ids: string[]
  failed: RestoreFailure[]
}
export class RefApi {
  private readonly connection: RefConnection
  private readonly direct: boolean

  constructor(connection: RefConnection, options: { direct?: boolean } = {}) {
    this.connection = connection
    this.direct = options.direct === true
  }

  async getConfig(cwd?: string): Promise<ServerConfigInfo> {
    return this.call({ op: 'get_config', ...(cwd !== undefined ? { cwd } : {}) }, 'config')
  }

  async reloadConfig(cwd?: string): Promise<{ config: ServerConfigInfo; warnings: string[] }> {
    return this.callWhole({ op: 'reload_config', ...(cwd !== undefined ? { cwd } : {}) })
  }

  private requireConfigEditor(): void {
    if (this.connection.readonly || this.connection.hello?.protocol !== PROTOCOL_VERSION) {
      throw new RefError('Configuration editing unavailable', 'config_unavailable')
    }
  }

  async getConfigFiles(file?: string, cwd?: string): Promise<ConfigFilesInfo> {
    this.requireConfigEditor()
    return this.callWhole({
      op: 'get_config_files',
      ...(file !== undefined ? { file } : {}),
      ...(cwd !== undefined ? { cwd } : {}),
    })
  }

  async previewConfigReset(
    file: string,
    expectedRevision: string,
    content: string,
    releaseIds: string[],
    target: ResetTarget,
  ): Promise<ConfigResetPreview> {
    this.requireConfigEditor()
    if (!file || !expectedRevision) throw new RefError('Missing reset target', 'config_stale')
    const result = await this.callWhole<ConfigResetPreview>({
      op: 'preview_config_reset',
      file,
      expected_revision: expectedRevision,
      content,
      release_ids: releaseIds,
      target,
    })
    if (result.file !== file || result.revision !== expectedRevision) {
      throw new RefError('Stale reset preview', 'config_stale')
    }
    return result
  }

  async saveConfigFile(
    file: string,
    content: string,
    cwd?: string,
    expectedRevision?: string,
    releaseIds?: string[],
  ): Promise<ConfigFilesInfo> {
    this.requireConfigEditor()
    return this.callWhole({
      op: 'save_config_file',
      file,
      content,
      ...(cwd !== undefined ? { cwd } : {}),
      ...(expectedRevision !== undefined ? { expected_revision: expectedRevision } : {}),
      release_ids: releaseIds ?? [],
    })
  }

  async createConfigFile(
    options: {
      label?: string
      cloneCurrent?: boolean
      content?: string
      file?: string
      subscription?: ConfigSubscriptionInput
      cwd?: string
    } = {},
  ): Promise<ConfigFilesInfo> {
    this.requireConfigEditor()
    return this.callWhole({
      op: 'create_config_file',
      ...(options.label !== undefined ? { label: options.label } : {}),
      clone_current: options.cloneCurrent ?? true,
      ...(options.content !== undefined ? { content: options.content } : {}),
      ...(options.file !== undefined ? { file: options.file } : {}),
      ...(options.subscription !== undefined ? { subscription: options.subscription } : {}),
      ...(options.cwd !== undefined ? { cwd: options.cwd } : {}),
    })
  }

  async selectConfigFile(file: string, cwd?: string): Promise<ConfigFilesInfo> {
    this.requireConfigEditor()
    return this.callWhole({
      op: 'select_config_file',
      file,
      ...(cwd !== undefined ? { cwd } : {}),
    })
  }

  async deleteConfigFile(file: string, cwd?: string, expectedRevision?: string): Promise<ConfigFilesInfo> {
    this.requireConfigEditor()
    return this.callWhole({
      op: 'delete_config_file',
      file,
      ...(cwd !== undefined ? { cwd } : {}),
      ...(expectedRevision !== undefined ? { expected_revision: expectedRevision } : {}),
    })
  }

  async setConfigSubscription(
    file: string,
    subscription: ConfigSubscriptionInput | null,
    cwd?: string,
    expectedRevision?: string,
  ): Promise<ConfigFilesInfo> {
    this.requireConfigEditor()
    return this.callWhole({
      op: 'set_config_subscription',
      file,
      subscription,
      ...(cwd !== undefined ? { cwd } : {}),
      ...(expectedRevision !== undefined ? { expected_revision: expectedRevision } : {}),
    })
  }

  async refreshConfigSubscription(file: string, cwd?: string): Promise<ConfigFilesInfo> {
    this.requireConfigEditor()
    return this.callWhole({
      op: 'refresh_config_subscription',
      file,
      ...(cwd !== undefined ? { cwd } : {}),
    })
  }

  async listSessions(): Promise<SessionInfo[]> {
    return this.call({ op: 'list_sessions' }, 'sessions')
  }

  async resolveSessions(queries: string[]): Promise<Record<string, string | null>> {
    return this.call({ op: 'resolve_sessions', queries }, 'resolved')
  }

  // Persisted and live sessions, newest first (paginated with optional total).
  async listHistoryPage(
    options: {
      cwd?: string
      creator?: string
      query?: string
      limit?: number
      offset?: number
      excludeLive?: boolean
    } = {},
  ): Promise<HistoryPage> {
    const result = await this.callWhole<{ sessions?: SessionInfo[]; total?: number }>({
      op: 'list_history',
      cwd: options.cwd ?? null,
      creator: options.creator ?? null,
      query: options.query ?? null,
      limit: options.limit ?? null,
      ...(options.offset && options.offset > 0 ? { offset: options.offset } : {}),
      ...(options.excludeLive ? { exclude_live: true } : {}),
    })
    const sessions = result.sessions ?? []
    if (typeof result.total === 'number') {
      return { sessions, total: result.total }
    }
    return { sessions, total: (options.offset ?? 0) + sessions.length, legacy: true }
  }

  // Persisted and live sessions, newest first.
  async listHistory(
    options: {
      cwd?: string
      creator?: string
      query?: string
      limit?: number
      offset?: number
      excludeLive?: boolean
    } = {},
  ): Promise<SessionInfo[]> {
    const page = await this.listHistoryPage(options)
    return page.sessions
  }

  // Events of every live session follow until `enabled: false`. Returns the live sessions.
  async watchAll(enabled: boolean): Promise<SessionInfo[]> {
    return this.call({ op: 'watch_all', enabled }, 'sessions')
  }

  async rename(sessionId: string, name: string): Promise<SessionInfo> {
    return this.sessionResult({ op: 'rename', session_id: sessionId, name })
  }
  async setTitle(sessionId: string, title: string): Promise<SessionInfo> {
    return this.sessionResult({ op: 'set_title', session_id: sessionId, title })
  }

  async setGoal(sessionId: string, goal: SessionGoal | null): Promise<SessionInfo> {
    return this.sessionResult({ op: 'set_goal', session_id: sessionId, ...(goal !== null ? { goal } : {}) })
  }

  async setPinned(sessionId: string, pinned: boolean): Promise<SessionInfo> {
    return this.sessionResult({ op: 'set_pinned', session_id: sessionId, pinned })
  }

  // Unloads a live session; it stays in history.
  async close(sessionId: string): Promise<void> {
    await this.connection.request({ op: 'close', session_id: sessionId })
  }

  // Removes a session from history for good.
  async deleteSession(sessionId: string): Promise<void> {
    await this.connection.request({ op: 'delete', session_id: sessionId })
  }

  async setModel(sessionId: string, model: ModelRef): Promise<SessionInfo> {
    return this.sessionResult({ op: 'set_model', session_id: sessionId, model })
  }

  async setAgent(sessionId: string, agent: string): Promise<SessionInfo> {
    return this.sessionResult({ op: 'set_agent', session_id: sessionId, agent })
  }

  // Without `variant`, rotates to the next one. An empty string clears it.
  async setVariant(sessionId: string, variant?: string): Promise<SessionInfo> {
    return this.sessionResult({ op: 'set_variant', session_id: sessionId, variant: variant ?? null })
  }

  async setCwd(sessionId: string, path: string): Promise<SessionInfo> {
    return this.sessionResult({ op: 'set_cwd', session_id: sessionId, path })
  }

  async compact(sessionId: string): Promise<void> {
    await this.connection.request({ op: 'compact', session_id: sessionId })
  }

  // Writes the transcript on the backend's machine. Returns the absolute path written.
  async exportTranscript(sessionId: string, path: string): Promise<string> {
    return this.call({ op: 'export', session_id: sessionId, path }, 'path')
  }

  // `command`: "peers" | "peers-name" | "peers-inbox" | "peers-outbox". Returns text to show.
  async peerCommand(sessionId: string, command: string, args = ''): Promise<string> {
    return this.call({ op: 'peer_command', session_id: sessionId, command, args }, 'text')
  }

  async mcpStatus(cwd?: string): Promise<McpServerStatus[]> {
    return this.call({ op: 'mcp_status', cwd: cwd ?? null }, 'servers')
  }

  // Sub-directory (and optional file) names of `path`, sorted. `path` comes back absolute and normalized.
  async listDirs(
    path: string,
    options: { cwd?: string; includeFiles?: boolean } = {},
  ): Promise<{ path: string; dirs: string[]; files: string[] }> {
    return this.callWhole({
      op: 'list_dirs',
      path,
      ...(options.cwd !== undefined ? { cwd: options.cwd } : {}),
      include_files: options.includeFiles ?? false,
    })
  }

  async listBinaries(query: string, limit?: number): Promise<string[]> {
    return this.call({ op: 'list_binaries', query, ...(limit !== undefined ? { limit } : {}) }, 'binaries')
  }

  async completeShell(
    cwd: string,
    line: string,
    options?: { cursor?: number; limit?: number },
  ): Promise<ShellCompletionItem[]> {
    return this.call(
      {
        op: 'complete_shell',
        cwd,
        line,
        ...(options?.cursor !== undefined ? { cursor: options.cursor } : {}),
        ...(options?.limit !== undefined ? { limit: options.limit } : {}),
      },
      'items',
    )
  }

  async shutdown(): Promise<void> {
    await this.connection.request({ op: 'shutdown' })
  }

  private async sessionResult(request: Request): Promise<SessionInfo> {
    return this.call(request, 'session')
  }

  // The result is an object; `key` picks the field the caller wants.
  private async call<T>(request: Request, key: string): Promise<T> {
    const result = await this.callWhole<Record<string, T>>(request)
    return result[key]!
  }

  private async callWhole<T>(request: Request): Promise<T> {
    return (await this.connection.request(request)) as unknown as T
  }

  // Does not attach.
  async createSession(
    cwd: string,
    options: { agent?: string; model?: ModelRef; name?: string; goal?: SessionGoal } = {},
  ): Promise<SessionInfo> {
    return this.call(
      {
        op: 'create_session',
        cwd,
        agent: options.agent ?? null,
        model: options.model ?? null,
        name: options.name ?? null,
        ...(options.goal !== undefined ? { goal: options.goal } : {}),
      },
      'session',
    )
  }

  // Events for the session follow the returned snapshot.
  async attach(
    sessionId: string,
    foreground: boolean,
    limit?: number,
    goal?: GoalUpdate,
  ): Promise<SessionSnapshot> {
    return this.call(
      {
        op: 'attach',
        session_id: sessionId,
        foreground,
        ...(limit !== undefined ? { limit } : {}),
        ...(goal !== undefined ? { goal } : {}),
      },
      'snapshot',
    )
  }

  async detach(sessionId: string): Promise<void> {
    await this.connection.request({ op: 'detach', session_id: sessionId })
  }

  // One page of messages older than `before`, oldest first.
  async messagesBefore(sessionId: string, before: string, limit?: number): Promise<MessagesPage> {
    return this.callWhole({ op: 'messages', session_id: sessionId, before, limit: limit ?? null })
  }

  // A contiguous range of messages [startSeq, endSeq), oldest first.
  async messagesRange(
    sessionId: string,
    startSeq: number,
    endSeq: number,
    limit?: number,
  ): Promise<MessagesPage> {
    return this.callWhole({
      op: 'messages',
      session_id: sessionId,
      start_seq: startSeq,
      end_seq: endSeq,
      limit: limit ?? null,
    })
  }
  // ref-web replaces upstream image bytes with a same-origin lease; dev direct mode decodes locally.
  async getImage(sessionId: string, imageId: string, retry = false): Promise<ImageLink> {
    const info = this.connection.transportInfo
    if (!this.direct && info?.image_get_v1 !== true) {
      throw new RefError('Image bridge required', 'image_bridge_required')
    }
    const checkTransport = () => {
      if (this.connection.state !== 'open' || this.connection.transportInfo !== info) {
        throw new RefError('Image request expired', 'preview_unbound')
      }
    }
    const request: Request & { web_retry?: true } = {
      op: 'get_image',
      session_id: sessionId,
      image_id: imageId,
    }
    if (retry && !this.direct) request.web_retry = true
    checkTransport()
    const result = await this.callWhole<{ image?: unknown }>(request).catch((error: unknown) => {
      if (error instanceof RefError && error.code) throw error
      throw new RefError('Image unavailable', 'preview_unavailable')
    })
    checkTransport()
    if (this.direct) return acceptDirectImage(result?.image)
    if (!info) throw new RefError('Image bridge required', 'image_bridge_required')
    const received = performance.now()
    const link = await acceptLink(info, result?.image, received, retry)
    checkTransport()
    return link
  }

  // A goal file recorded in a create_session / resume_session call's meta, read fresh from disk.
  async getGoalFile(
    sessionId: string,
    messageId: string,
    callId: string,
    path: string,
  ): Promise<GoalFileContent> {
    return this.call(
      { op: 'get_goal_file', session_id: sessionId, message_id: messageId, call_id: callId, path },
      'file',
    )
  }

  // Removes the message and all after it (the last human prompt without `messageId`).
  async undo(sessionId: string, messageId?: string): Promise<{ text: string; images: NamedImage[] }> {
    return this.callWhole({ op: 'undo', session_id: sessionId, message_id: messageId ?? null })
  }

  // `queued`: the session was busy, the message waits for the next safe point.
  async prompt(
    sessionId: string,
    text: string,
    images: ImageData[] = [],
  ): Promise<{ queued: boolean; message_id: string }> {
    return this.callWhole({ op: 'prompt', session_id: sessionId, text, images })
  }

  async abort(sessionId: string): Promise<void> {
    await this.connection.request({ op: 'abort', session_id: sessionId })
  }

  async retryNow(sessionId: string): Promise<boolean> {
    return this.call({ op: 'retry_now', session_id: sessionId }, 'retried')
  }

  async runToolNow(sessionId: string, callId?: string): Promise<boolean> {
    return this.call(
      { op: 'run_tool_now', session_id: sessionId, ...(callId ? { call_id: callId } : {}) },
      'ran',
    )
  }

  async permissionReply(sessionId: string, callId: string, allow: boolean, always: boolean): Promise<void> {
    await this.connection.request({
      op: 'permission_reply',
      session_id: sessionId,
      call_id: callId,
      allow,
      always,
    })
  }

  // `answers` has one entry per question; null dismisses the questions.
  async questionReply(sessionId: string, callId: string, answers: string[][] | null): Promise<void> {
    await this.connection.request({ op: 'question_reply', session_id: sessionId, call_id: callId, answers })
  }

  // `removed` is false when the message was delivered in the meantime.
  async removeQueued(
    sessionId: string,
    messageId: string,
  ): Promise<{ removed: boolean; text: string; images: NamedImage[] }> {
    return this.callWhole({ op: 'remove_queued', session_id: sessionId, message_id: messageId })
  }

  // The output is added to the conversation as events.
  async shell(sessionId: string, command: string): Promise<void> {
    await this.connection.request({ op: 'shell', session_id: sessionId, command })
  }

  // Relative paths; directories end with `/`.
  async listFiles(cwd: string, query: string, limit: number): Promise<string[]> {
    return this.call({ op: 'list_files', cwd, query, limit }, 'files')
  }

  async expandCommand(name: string, args: string, cwd: string): Promise<string> {
    return this.call({ op: 'expand_command', name, args, cwd }, 'text')
  }

  // Replaces the kinds this connection wants; the handshake carries the first choice.
  async setNotify(kinds: NotifyKind[]): Promise<void> {
    if (this.connection.readonly) return
    await this.connection.request({ op: 'set_notify', kinds })
  }

  // Whether the tab is in front and which sessions it shows, so the backend does not notify about those.
  async setFocus(focused: boolean, sessions: string[]): Promise<void> {
    if (this.connection.readonly) return
    await this.connection.request({ op: 'set_focus', focused, sessions })
  }

  async listGroups(): Promise<StashGroup[]> {
    return this.call({ op: 'list_groups' }, 'groups')
  }

  async stashAll(name?: string): Promise<{ group: StashGroup | null; groups: StashGroup[] }> {
    return this.callWhole({ op: 'stash_all', name: name ?? null })
  }

  async createGroup(
    sessionIds: string[],
    options: { name?: string; stashLive?: boolean } = {},
  ): Promise<{ group: StashGroup; groups: StashGroup[] }> {
    return this.callWhole({
      op: 'create_group',
      name: options.name ?? null,
      session_ids: sessionIds,
      stash_live: options.stashLive ?? true,
    })
  }

  async renameGroup(groupId: string, name: string): Promise<StashGroup[]> {
    return this.call({ op: 'rename_group', group_id: groupId, name }, 'groups')
  }

  async setGroupLocked(groupId: string, locked: boolean): Promise<StashGroup[]> {
    return this.call({ op: 'set_group_locked', group_id: groupId, locked }, 'groups')
  }

  async deleteGroup(groupId: string): Promise<StashGroup[]> {
    return this.call({ op: 'delete_group', group_id: groupId }, 'groups')
  }

  async addToGroup(
    groupId: string,
    sessionId: string,
    options: { position?: number; stashLive?: boolean } = {},
  ): Promise<StashGroup[]> {
    return this.call(
      {
        op: 'add_to_group',
        group_id: groupId,
        session_id: sessionId,
        position: options.position ?? null,
        stash_live: options.stashLive ?? true,
      },
      'groups',
    )
  }

  async moveGroupMember(
    toGroupId: string,
    sessionId: string,
    position: number,
    options: { fromGroupId?: string; stashLive?: boolean } = {},
  ): Promise<StashGroup[]> {
    return this.call(
      {
        op: 'move_group_member',
        from_group_id: options.fromGroupId ?? null,
        to_group_id: toGroupId,
        session_id: sessionId,
        position,
        stash_live: options.stashLive ?? true,
      },
      'groups',
    )
  }

  async removeFromGroup(groupId: string, sessionId: string): Promise<StashGroup[]> {
    return this.call({ op: 'remove_from_group', group_id: groupId, session_id: sessionId }, 'groups')
  }

  async mergeGroups(sourceGroupId: string, targetGroupId: string): Promise<StashGroup[]> {
    return this.call(
      { op: 'merge_groups', source_group_id: sourceGroupId, target_group_id: targetGroupId },
      'groups',
    )
  }

  async restoreGroup(groupId: string): Promise<{ restored_ids: string[]; groups: StashGroup[] }> {
    return this.callWhole({ op: 'restore_group', group_id: groupId })
  }

  async restoreGroupMember(
    groupId: string,
    sessionId: string,
  ): Promise<{ restored: boolean; groups: StashGroup[] }> {
    return this.callWhole({ op: 'restore_group_member', group_id: groupId, session_id: sessionId })
  }

  async getUpdateStatus(): Promise<UpdateStatusInfo> {
    return this.call({ op: 'get_update_status' }, 'status')
  }

  async checkUpdate(
    options: { force?: boolean; includePrerelease?: boolean } = {},
  ): Promise<CheckUpdateResult> {
    return this.callWhole({
      op: 'check_update',
      ...(options.force !== undefined ? { force: options.force } : {}),
      ...(options.includePrerelease !== undefined ? { include_prerelease: options.includePrerelease } : {}),
    })
  }

  async listReleases(
    options: {
      page?: number
      perPage?: number
      include_prerelease?: boolean
      summary_only?: boolean
    } = {},
  ): Promise<ReleaseListPage> {
    return this.callWhole({
      op: 'list_releases',
      ...(options.page !== undefined ? { page: options.page } : {}),
      ...(options.perPage !== undefined ? { per_page: options.perPage } : {}),
      ...(options.include_prerelease !== undefined ? { include_prerelease: options.include_prerelease } : {}),
      ...(options.summary_only !== undefined ? { summary_only: options.summary_only } : {}),
    })
  }

  async getReleaseNotes(tag: string): Promise<ReleaseSummary> {
    return this.callWhole({ op: 'get_release_notes', tag })
  }

  async applyUpdate(options: { tag?: string; includePrerelease?: boolean } = {}): Promise<UpdateStatusInfo> {
    return this.call(
      {
        op: 'apply_update',
        ...(options.tag !== undefined ? { tag: options.tag } : {}),
        ...(options.includePrerelease !== undefined ? { include_prerelease: options.includePrerelease } : {}),
      },
      'status',
    )
  }

  async ackUpdated(): Promise<UpdateStatusInfo> {
    return this.call({ op: 'ack_updated' }, 'status')
  }

  // Restores the offered sessions (`accept`), or drops the offer. A session that could not be
  // restored is in `failed` with the reason; the others are restored all the same.
  async answerRestore(accept: boolean): Promise<RestoreAnswer> {
    return this.callWhole({ op: 'answer_restore', accept })
  }
}
