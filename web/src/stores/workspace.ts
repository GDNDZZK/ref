// What the window shows: the live sessions, which one is open, and the actions on them.
//
//   frames --> Workspace --event--> ChatSession (one per session opened in this window)
//                 |--sessions--> live (the sidebar's list)
//
// A ChatSession stays while the session lives, so switching away only detaches it.

import { defineStore } from 'pinia'
import { computed, nextTick, ref, shallowRef, watch } from 'vue'
import { clamp } from '../clamp.ts'
import { emitDraftRestored } from '../composer/draftBus.ts'
import { translate } from '../i18n/index.ts'
import { ChatSession } from '../model/chatSession.ts'
import type { Attachment, SessionJumpTarget } from '../model/chatSession.ts'
import { collapseWhitespace } from '../model/oneLine.ts'
import { RefError } from '../net/connection.ts'
import type { EventFrame } from '../net/connection.ts'
import type { RestoreFailure } from '../net/api.ts'
import { writeLocation } from '../net/location.ts'
import { creatorKeywords, isWorkingSession, matchesQuery, sessionLabel } from '../shell/sessionRow.ts'
import { neighbor } from '../shell/tileLayout.ts'
import type { Rect } from '../shell/tileLayout.ts'
import { orderTiles } from '../shell/tileOrder.ts'
import type { Startup } from '../net/startup.ts'
import type {
  HistoryChange,
  ModelRef,
  RestoreCandidate,
  RestoreOffer,
  SessionGoal,
  SessionInfo,
  StashGroup,
} from '../proto/generated'
import { useConnectionStore } from './connection.ts'
import { useNoticesStore } from './notices.ts'
import { useSettingsStore } from './settings.ts'
export type ViewMode = 'single' | 'split'
export type SplitFilter = string // 'all' | 'user' | <creator session id>
export type { SessionJumpTarget }

export interface NewSessionOptions {
  cwd?: string // default: the workspace's directory
  agent?: string
  model?: ModelRef
  name?: string
  goal?: SessionGoal
}

export interface HistoryFilterOptions {
  cwd?: string
  creator?: string
  query?: string
}
const HISTORY_LIMIT = 200
export const HISTORY_PAGE_SIZE = 50
const ERROR_TOAST_MAX_CHARS = 200
const RESOLVE_BATCH_LIMIT = 100
const READ_ONLY_ERROR = 'read_only'
const NO_RESTORE_OFFER = 'no_restore_offer' // the code of a request that finds no offer

// Live sessions pinned first, then in custom order, then by creation time and id.
export function sortLive(sessions: readonly SessionInfo[], order: readonly string[] = []): SessionInfo[] {
  const rank = new Map<string, number>()
  for (const id of order) {
    if (!rank.has(id)) rank.set(id, rank.size)
  }
  return [...sessions].sort((a, b) => {
    const aPinned = a.pinned_at != null
    const bPinned = b.pinned_at != null
    if (aPinned !== bPinned) return aPinned ? -1 : 1
    const ia = rank.get(a.id)
    const ib = rank.get(b.id)
    if (ia !== undefined && ib !== undefined) return ia - ib
    if (ia !== undefined) return -1
    if (ib !== undefined) return 1
    if (aPinned && bPinned) {
      const pinDiff = (b.pinned_at ?? 0) - (a.pinned_at ?? 0)
      if (pinDiff !== 0) return pinDiff
    }
    return a.created_at - b.created_at || a.id.localeCompare(b.id)
  })
}

function historyTimestamp(session: SessionInfo): number {
  return session.closed_at ?? session.updated_at
}

function compareHistory(a: SessionInfo, b: SessionInfo): number {
  const aPinned = a.pinned_at != null
  const bPinned = b.pinned_at != null
  if (aPinned !== bPinned) return aPinned ? -1 : 1
  if (aPinned && bPinned) {
    const pinDiff = (b.pinned_at ?? 0) - (a.pinned_at ?? 0)
    if (pinDiff !== 0) return pinDiff
  }
  const timeDiff = historyTimestamp(b) - historyTimestamp(a)
  if (timeDiff !== 0) return timeDiff
  if (a.id < b.id) return 1
  if (a.id > b.id) return -1
  return 0
}

export function sortHistory(sessions: readonly SessionInfo[]): SessionInfo[] {
  return [...sessions].sort(compareHistory)
}

// "name: the error on one line", cut at 200 characters with an ellipsis (the TUI's toast for a
// session in the background: whitespace runs, newlines included, become one space).
export function errorToast(name: string, text: string): string {
  const oneLine = collapseWhitespace(text)
  const characters = Array.from(`${name}: ${oneLine}`)
  if (characters.length <= ERROR_TOAST_MAX_CHARS) return characters.join('')
  return `${characters.slice(0, ERROR_TOAST_MAX_CHARS - 1).join('')}…`
}

// "2 sessions could not be restored: fix-ci: Directory does not exist: /x; docs: Session not found: …"
function restoreFailureText(failed: readonly RestoreFailure[]): string {
  const details = failed.map(({ name, error }) => `${name}: ${collapseWhitespace(error)}`).join('; ')
  return translate('restore.failed', { count: failed.length, details }, failed.length)
}

export const useWorkspaceStore = defineStore('workspace', () => {
  const connection = useConnectionStore()
  const notices = useNoticesStore()
  const settingsStore = useSettingsStore()
  const live = shallowRef<readonly SessionInfo[]>([])
  const history = shallowRef<readonly SessionInfo[]>([])
  const historyLoaded = ref(false)
  const sidebarHistory = shallowRef<readonly SessionInfo[]>([])
  const sidebarHistoryTotal = ref(0)
  const sidebarHistorySlots = shallowRef<readonly (SessionInfo | undefined)[]>([])
  const sidebarHistoryLoaded = ref(false)
  const sidebarHistorySynced = ref(false)
  const historyAtTop = ref(true)
  const historyStaleTop = ref(false)
  const historyQuery = ref('')
  const historyCreator = ref<string>()
  const groups = shallowRef<readonly StashGroup[]>([])
  const splitFilter = ref<SplitFilter>('all')
  const currentId = ref<string>() // in split view: the session that returns when split view is left
  const cwd = ref('') // where new sessions start
  const mode = ref<ViewMode>('single')
  const zoomedId = ref<string>() // split view: the tile enlarged to the whole content area
  const tileFocusId = ref<string>()
  const tileRects = shallowRef<readonly Rect[]>([]) // where the split view drew the tiles, for moving the focus

  const chats = new Map<string, ChatSession>()
  let openChain: Promise<void> = Promise.resolve()
  let latestOpen = 0
  let latestOpenTarget: string | undefined
  let connectionEpoch = 0
  let pendingEnterSplit = 0
  let enterSplitMine = -1
  let opening: { id: string; mine: number; epoch: number; session: ChatSession } | undefined
  const watchedTiles = new Set<ChatSession>()
  const tileJobs = new Map<ChatSession, Promise<void>>()
  const syncedEpoch = new WeakMap<ChatSession, number>()
  const goneListeners = new Set<(id: string) => void>()
  const pendingRestoreOrderIds = new Set<string>()
  let historySerial = 0
  let sidebarHistorySerial = 0
  let sidebarHistoryEpoch = 0
  let sidebarHistoryRefreshingSerial = 0
  let activeSidebarHistoryFilter: HistoryFilterOptions = {}
  const sidebarHistoryLoadedPages = new Set<number>()
  const sidebarHistoryLoadingPages = new Set<number>()
  let groupsSerial = 0
  let skipConfigWatch: { cwd: string | undefined } | undefined
  let syncingSlotsToSidebarHistory = false
  const resolvedSessions = ref<Record<string, string | null>>({})
  const readonlyResolvedSessions = computed(
    (): Readonly<Record<string, string | null>> => resolvedSessions.value,
  )
  const resolvingQueries = new Set<string>()
  const queuedResolveQueries = new Set<string>()
  let resolveFlushScheduled = false
  let resolveGeneration = 0
  let resolveUnsupported = false
  // The sessions open when the backend last stopped, offered back until answered. A session of the
  // offer that this window had open waits for the answer instead of being attached again:
  // attaching loads it, which drops the offer.
  const restoreOffer = shallowRef<RestoreOffer>()
  const answeringRestore = ref(false) // the answer to the offer is on its way
  const deferred = new Set<string>() // ids of offered sessions this window had open
  let pendingRequested: string | undefined // `?session` naming an offered session, opened once restored
  let pendingSplit = false // `?view=split` waits for `pendingRequested` to be settled

  function syncSidebarHistoryFromSlots(): void {
    syncingSlotsToSidebarHistory = true
    sidebarHistory.value = sidebarHistorySlots.value.filter(
      (entry): entry is SessionInfo => entry !== undefined,
    )
    syncingSlotsToSidebarHistory = false
  }

  watch(
    sidebarHistory,
    (next) => {
      if (syncingSlotsToSidebarHistory) return
      sidebarHistoryEpoch++
      sidebarHistoryTotal.value = next.length
      sidebarHistorySlots.value = [...next]
      sidebarHistoryLoadedPages.clear()
      sidebarHistoryLoadingPages.clear()
    },
    { flush: 'sync' },
  )
  function skipNextConfigWatch(targetCwd: string | undefined): void {
    const token = { cwd: targetCwd }
    skipConfigWatch = token
    void nextTick().then(() => {
      if (skipConfigWatch === token) skipConfigWatch = undefined
    })
  }

  const current = computed(() => (currentId.value ? chat(currentId.value) : undefined))
  function isSplitTileEligible(session: SessionInfo): boolean {
    return session.live && session.id !== currentId.value && (connection.readonly || session.attached === 0)
  }

  function matchesSplitFilter(session: SessionInfo, filter: SplitFilter): boolean {
    if (filter === 'user') return !session.parent
    if (filter !== 'all') return session.parent === filter
    return true
  }

  // Background sessions get a tile: live ones nobody is attached to, excluding the current foreground session.
  const allSplitTileIds = computed<readonly string[]>(() =>
    live.value.filter(isSplitTileEligible).map((session) => session.id),
  )
  // The tiles in reading order: a task tree reads as one block. Closed ancestors are looked up in the
  // history lists, so that a tree still groups under its root when a link of it is closed.
  const tileIds = computed(() => {
    const filter = splitFilter.value
    const tiles = live.value.filter(
      (session) => isSplitTileEligible(session) && matchesSplitFilter(session, filter),
    )
    const known = [...history.value, ...sidebarHistory.value, ...live.value]
    return orderTiles(tiles, known).map((session) => session.id)
  })
  const visibleSessionIds = computed<string[]>(() => {
    if (mode.value === 'single') return currentId.value ? [currentId.value] : []
    return zoomedId.value ? [zoomedId.value] : tileIds.value
  })
  // The session commands act on when they are not given one: the focused tile in split view.
  const focusedId = computed(() =>
    mode.value === 'single' ? currentId.value : (zoomedId.value ?? tileFocusId.value),
  )
  const effectiveCwd = computed(
    () =>
      (focusedId.value ? infoOf(focusedId.value)?.cwd : undefined) ??
      current.value?.info?.cwd ??
      (cwd.value || undefined),
  )
  const historyCurrentDir = computed(() => settingsStore.settings.sidebarHistoryCurrentDir)
  watch(currentId, (id) => writeLocation({ sessionId: id }))
  watch(mode, (value) => writeLocation({ split: value === 'split' }))
  watch(tileIds, () => void syncTiles().catch(notices.pushError))
  watch(
    () => settingsStore.settings.sidebarRunningOrder,
    (order) => {
      live.value = sortLive(live.value, order)
    },
    { flush: 'sync' },
  )
  watch(
    () => settingsStore.settings.messageWindowSize,
    (size) => {
      for (const session of chats.values()) session.setWindowSize(size)
    },
  )
  watch(
    [
      historyQuery,
      historyCreator,
      () => settingsStore.settings.sidebarHistoryCreatorFilter,
      () => settingsStore.settings.sidebarHistoryCurrentDir,
    ],
    () => {
      sidebarHistorySynced.value = false
      historyStaleTop.value = false
    },
    { flush: 'sync' },
  )
  watch(effectiveCwd, (nextCwd, prevCwd) => {
    const skipped = skipConfigWatch
    skipConfigWatch = undefined
    if (connection.readonly) return
    if (sidebarHistoryLoaded.value && settingsStore.settings.sidebarHistoryCurrentDir) {
      sidebarHistorySynced.value = false
      historyStaleTop.value = false
      void refreshSidebarHistory().catch(notices.pushError)
    }
    if (skipped && nextCwd === skipped.cwd) return
    if (connection.state === 'open' && nextCwd !== prevCwd) {
      void connection.loadConfig(nextCwd, { silentWarnings: true }).catch(notices.pushError)
    }
  })
  watch(
    () => connection.state,
    (next, prev) => {
      if (prev !== 'open' || next === 'open') return
      connectionEpoch++
      opening = undefined
      pendingEnterSplit = 0
      latestOpenTarget = undefined
      enterSplitMine = -1
      tileJobs.clear()
      invalidateResolvedSessions()
      for (const session of chats.values()) suspendImages(session)
    },
    { flush: 'sync' },
  )
  // The session's object; made on first use, without any request.
  function chat(id: string): ChatSession {
    const existing = chats.get(id)
    if (existing) return existing
    const info = live.value.find((candidate) => candidate.id === id)
    const created = new ChatSession(
      id,
      {
        api: () => connection.getApi(),
        notify: (level, text) => notices.push(level, text),
        draftRestored: emitDraftRestored,
        readonly: () => connection.readonly,
      },
      info,
    )
    created.setWindowSize(settingsStore.settings.messageWindowSize)
    chats.set(id, created)
    return created
  }

  function infoOf(id: string): SessionInfo | undefined {
    return chats.get(id)?.info ?? live.value.find((session) => session.id === id)
  }

  function isUnsupportedResolveError(error: unknown): boolean {
    if (
      typeof error === 'object' &&
      error !== null &&
      'code' in error &&
      (error as { code?: unknown }).code === 'unknown_op'
    ) {
      return true
    }
    let message: string
    if (error instanceof Error) {
      message = error.message
    } else if (
      typeof error === 'object' &&
      error !== null &&
      'message' in error &&
      typeof (error as { message?: unknown }).message === 'string'
    ) {
      message = (error as { message: string }).message
    } else {
      message = String(error)
    }
    const lower = message.toLowerCase()
    return lower.includes('unknown variant') && lower.includes('resolve_sessions')
  }

  function liveIdentityChanged(prev: readonly SessionInfo[], next: readonly SessionInfo[]): boolean {
    if (prev.length !== next.length) return true
    const prevNames = new Map<string, string>()
    for (const session of prev) prevNames.set(session.id, session.name)
    if (prevNames.size !== next.length) return true
    for (const session of next) {
      if (!prevNames.has(session.id)) return true
      if (prevNames.get(session.id) !== session.name) return true
    }
    return false
  }

  function invalidateResolvedSessions(): void {
    const hadInflightOrQueued = resolvingQueries.size > 0 || queuedResolveQueries.size > 0
    resolveGeneration++
    resolvingQueries.clear()
    queuedResolveQueries.clear()
    if (Object.keys(resolvedSessions.value).length > 0 || hadInflightOrQueued) {
      resolvedSessions.value = {}
    }
  }

  function isLocallyResolvedOrAmbiguous(query: string): boolean {
    if (live.value.some((session) => session.id === query || session.name === query)) return true
    return history.value.some((session) => session.id === query || session.name === query)
  }

  async function resolveBatch(
    batch: readonly string[],
    generation: number,
    resolveFn: (queries: string[]) => Promise<Record<string, string | null>>,
  ): Promise<void> {
    try {
      const result = await resolveFn([...batch])
      if (generation !== resolveGeneration) return
      const next: Record<string, string | null> = { ...resolvedSessions.value }
      for (const query of batch) {
        const value = result && Object.hasOwn(result, query) ? result[query] : null
        const normalized = typeof value === 'string' && value.length > 0 ? value : null
        Object.defineProperty(next, query, {
          value: normalized,
          enumerable: true,
          writable: true,
          configurable: true,
        })
      }
      resolvedSessions.value = next
    } catch (error) {
      if (generation === resolveGeneration && isUnsupportedResolveError(error)) {
        resolveUnsupported = true
      }
    } finally {
      if (generation === resolveGeneration) {
        for (const query of batch) resolvingQueries.delete(query)
      }
    }
  }

  async function flushResolveQueue(): Promise<void> {
    resolveFlushScheduled = false
    if (queuedResolveQueries.size === 0) return
    if (connection.readonly || resolveUnsupported || connection.state !== 'open' || !historyLoaded.value) {
      queuedResolveQueries.clear()
      return
    }
    let resolveFn: ((queries: string[]) => Promise<Record<string, string | null>>) | undefined
    try {
      const api = connection.getApi() as {
        resolveSessions?: (queries: string[]) => Promise<Record<string, string | null>>
      }
      if (typeof api.resolveSessions === 'function') {
        resolveFn = api.resolveSessions.bind(api)
      }
    } catch {
      queuedResolveQueries.clear()
      return
    }
    if (!resolveFn) {
      queuedResolveQueries.clear()
      return
    }
    const queries = [...queuedResolveQueries]
    queuedResolveQueries.clear()
    const generation = resolveGeneration
    const batches: string[][] = []
    for (let i = 0; i < queries.length; i += RESOLVE_BATCH_LIMIT) {
      batches.push(queries.slice(i, i + RESOLVE_BATCH_LIMIT))
    }
    for (const query of queries) resolvingQueries.add(query)
    await Promise.all(batches.map((batch) => resolveBatch(batch, generation, resolveFn)))
  }

  function ensureSessionResolved(query: string | undefined): void {
    const trimmed = query?.trim()
    if (!trimmed) return
    if (connection.readonly || resolveUnsupported || connection.state !== 'open' || !historyLoaded.value) {
      return
    }
    if (isLocallyResolvedOrAmbiguous(trimmed)) return
    if (Object.hasOwn(resolvedSessions.value, trimmed)) return
    if (resolvingQueries.has(trimmed) || queuedResolveQueries.has(trimmed)) return
    queuedResolveQueries.add(trimmed)
    if (!resolveFlushScheduled) {
      resolveFlushScheduled = true
      queueMicrotask(() => {
        void flushResolveQueue()
      })
    }
  }

  function resolveSessionId(idOrName: string | undefined): string | undefined {
    const query = idOrName?.trim()
    if (!query) return undefined
    if (live.value.some((session) => session.id === query)) return query
    const liveMatches = live.value.filter((session) => session.name === query)
    if (liveMatches.length === 1) return liveMatches[0]!.id
    if (liveMatches.length > 1) return undefined
    if (connection.readonly) return undefined
    if (history.value.some((session) => session.id === query)) return query
    const historyMatches = history.value.filter((session) => session.name === query)
    if (historyMatches.length === 1) return historyMatches[0]!.id
    if (historyMatches.length > 1) return undefined
    if (Object.hasOwn(resolvedSessions.value, query)) {
      const resolved = resolvedSessions.value[query]
      return typeof resolved === 'string' && resolved !== '' ? resolved : undefined
    }
    return undefined
  }

  function sessionLabelById(id: string | undefined): string | undefined {
    const query = id?.trim()
    if (!query) return undefined
    const liveMatch = live.value.find((session) => session.id === query)
    if (liveMatch) return sessionLabel(liveMatch)
    if (connection.readonly) return undefined
    const historyMatch = history.value.find((session) => session.id === query)
    if (historyMatch) return sessionLabel(historyMatch)
    return undefined
  }

  function resolveSessionLabel(query: string | undefined): string | undefined {
    const id = resolveSessionId(query)
    return id ? sessionLabelById(id) : undefined
  }

  function hasSession(id: string | undefined): boolean {
    const query = id?.trim()
    if (!query) return false
    if (live.value.some((session) => session.id === query)) return true
    if (connection.readonly) return false
    if (history.value.some((session) => session.id === query)) return true
    if (Object.hasOwn(resolvedSessions.value, query)) {
      return resolvedSessions.value[query] === query
    }
    return false
  }

  function enqueueOpen(task: () => Promise<void>): Promise<void> {
    const settle = () => undefined
    const run = openChain.then(task)
    openChain = run.then(settle, settle)
    return run
  }

  function throwFirstRejected(results: readonly PromiseSettledResult<void>[]): void {
    for (const result of results) {
      if (result.status === 'rejected') throw result.reason
    }
  }

  function attachmentOf(session: ChatSession): Attachment {
    return session.attachment
  }

  function isSplitMode(): boolean {
    return mode.value === 'split'
  }

  function isCurrentConnection(epoch: number): boolean {
    return epoch === connectionEpoch && connection.state === 'open'
  }

  function isCurrentOpen(session: ChatSession, mine: number, epoch: number): boolean {
    return mine === latestOpen && chats.get(session.id) === session && isCurrentConnection(epoch)
  }

  function isProtectedOpening(session: ChatSession): boolean {
    return opening?.session === session
  }

  function isCurrentSession(session: ChatSession): boolean {
    return currentId.value === session.id && chats.get(session.id) === session
  }

  function isSplitWanted(session: ChatSession): boolean {
    return (
      mode.value === 'split' &&
      chats.get(session.id) === session &&
      !isCurrentSession(session) &&
      !isProtectedOpening(session) &&
      tileIds.value.includes(session.id)
    )
  }

  function isSplitRetained(session: ChatSession): boolean {
    return (
      mode.value === 'split' &&
      chats.get(session.id) === session &&
      !isCurrentSession(session) &&
      !isProtectedOpening(session) &&
      allSplitTileIds.value.includes(session.id)
    )
  }

  function isTimeoutError(error: unknown): boolean {
    return error instanceof RefError && error.code === 'session_rpc_timeout'
  }

  async function waitTileJob(session: ChatSession): Promise<void> {
    while (true) {
      const existing = tileJobs.get(session)
      if (!existing) return
      await existing.catch(() => undefined)
    }
  }

  async function detachTracked(session: ChatSession, epoch: number): Promise<void> {
    await waitTileJob(session)
    if (!isCurrentConnection(epoch) || chats.get(session.id) !== session) return
    if (isCurrentSession(session) || isProtectedOpening(session)) return
    if (session.attachment === 'detached') {
      watchedTiles.delete(session)
      syncedEpoch.delete(session)
      return
    }
    let job!: Promise<void>
    job = (async () => {
      try {
        if (
          !isCurrentConnection(epoch) ||
          chats.get(session.id) !== session ||
          isCurrentSession(session) ||
          isProtectedOpening(session) ||
          session.attachment === 'detached'
        ) {
          return
        }
        await session.detach()
        if (isCurrentConnection(epoch) && chats.get(session.id) === session) {
          watchedTiles.delete(session)
          syncedEpoch.delete(session)
        }
      } finally {
        if (tileJobs.get(session) === job) tileJobs.delete(session)
      }
    })()
    tileJobs.set(session, job)
    await job
  }

  async function cleanupAfterLeavingSplit(
    kept: ChatSession | undefined,
    previous: ChatSession | undefined,
    epoch: number,
  ): Promise<void> {
    if (!isCurrentConnection(epoch)) return
    const toDetach = new Set<ChatSession>()
    for (const candidate of watchedTiles) {
      if (candidate !== kept && chats.get(candidate.id) === candidate) toDetach.add(candidate)
    }
    if (previous && previous !== kept && chats.get(previous.id) === previous) {
      toDetach.add(previous)
    }
    const stopWatchAll = connection.getApi().watchAll(false)
    const tasks: Promise<void>[] = [
      stopWatchAll.then(() => undefined),
      ...[...toDetach].map((candidate) => detachTracked(candidate, epoch)),
    ]
    const results = await Promise.allSettled(tasks)
    for (const result of results) {
      if (result.status === 'rejected') notices.pushError(result.reason)
    }
  }

  async function finishOpen(
    session: ChatSession,
    mine: number,
    acquired: boolean,
    committed: boolean,
  ): Promise<void> {
    const active = opening
    const isMine = active !== undefined && active.session === session && active.mine === mine
    const epoch = isMine ? active.epoch : -1
    try {
      if (
        !committed &&
        isMine &&
        acquired &&
        isCurrentConnection(epoch) &&
        chats.get(session.id) === session &&
        !isCurrentSession(session) &&
        attachmentOf(session) === 'foreground'
      ) {
        await session.detach()
        if (isCurrentConnection(epoch) && chats.get(session.id) === session) {
          syncedEpoch.delete(session)
        }
      }
    } finally {
      if (isMine && opening === active) opening = undefined
    }
    if (!committed && isMine && isCurrentConnection(epoch) && isSplitMode()) {
      if (chats.get(session.id) === session && isSplitWanted(session)) {
        await ensureTile(session)
      }
      void syncTiles().catch(notices.pushError)
    }
  }

  // Focuses or switches the zoomed tile to a live session in observer split view without foreground attach.
  async function openReadonly(id: string, mine: number, target?: SessionJumpTarget): Promise<void> {
    const epoch = connectionEpoch
    if (mine !== latestOpen || !isCurrentConnection(epoch)) return
    if (!live.value.some((session) => session.id === id)) return
    if (!tileIds.value.includes(id)) splitFilter.value = 'all'
    if (!tileIds.value.includes(id)) return
    const session = chat(id)
    await ensureTile(session)
    if (!isCurrentOpen(session, mine, epoch)) return
    if (target && !(await applyJumpTarget(session, target, mine, epoch))) return
    if (!isCurrentOpen(session, mine, epoch)) return
    tileFocusId.value = id
    if (zoomedId.value !== undefined) zoomedId.value = id
  }

  // Makes `id` the open session, attached in the foreground. The one shown before is detached.
  // Opens run one after the other. Of several quick clicks only the last one counts: the earlier
  // ones either do not start or undo their own attach, so no session stays attached by mistake.
  function openSession(id: string, target?: SessionJumpTarget): Promise<void> {
    const mine = ++latestOpen
    latestOpenTarget = id
    const queuedEpoch = connectionEpoch
    return enqueueOpen(async () => {
      try {
        if (mine !== latestOpen) return
        if (queuedEpoch !== connectionEpoch || connection.state !== 'open') {
          throw new RefError('not connected')
        }
        if (connection.readonly) return await openReadonly(id, mine, target)
        return await (isSplitMode() ? openFromSplit(id, mine, target) : openOne(id, mine, target))
      } finally {
        if (mine === latestOpen && latestOpenTarget === id) latestOpenTarget = undefined
      }
    })
  }

  async function applyJumpTarget(
    session: ChatSession,
    target: SessionJumpTarget,
    mine: number,
    epoch: number,
  ): Promise<boolean> {
    const stillWanted = () => isCurrentOpen(session, mine, epoch)
    let setPending = false
    try {
      const seq = await session.resolveMessageSeq(target, stillWanted)
      if (!stillWanted()) return false
      if (seq === undefined) return true
      session.requestScrollToSeq(seq)
      setPending = true
      await session.jumpToMessage(seq + 1, stillWanted)
      if (!stillWanted()) {
        session.consumePendingScrollSeq()
        return false
      }
      if (seq < session.loadedStart || seq >= session.loadedEnd) {
        session.consumePendingScrollSeq()
      }
      return true
    } catch (error) {
      if (setPending) session.consumePendingScrollSeq()
      if (isTimeoutError(error)) {
        if (!stillWanted()) return false
        notices.pushError(error)
        return true
      }
      throw error
    }
  }

  async function openOne(id: string, mine: number, target?: SessionJumpTarget): Promise<void> {
    const epoch = connectionEpoch
    if (mine !== latestOpen || !isCurrentConnection(epoch)) return
    const session = chat(id)
    const alreadyCurrent =
      currentId.value === id &&
      !isSplitMode() &&
      syncedEpoch.get(session) === epoch &&
      attachmentOf(session) === 'foreground' &&
      session.loaded &&
      !deferred.has(id)
    opening = { id, mine, epoch, session }
    let acquired = false
    let committed = false
    let hasPrimaryError = false
    try {
      await waitTileJob(session)
      if (!isCurrentOpen(session, mine, epoch)) return
      if (!alreadyCurrent) {
        await attachUndeferred(id, () => session.attach(true))
        acquired = true
        if (!isCurrentOpen(session, mine, epoch)) return
        if (attachmentOf(session) !== 'foreground') {
          throw new RefError('Session is not attached in the foreground')
        }
        watchedTiles.delete(session)
        syncedEpoch.set(session, epoch)
      }
      if (session.info?.live) showInfo(session.info)
      if (target && !(await applyJumpTarget(session, target, mine, epoch))) return
      if (!isCurrentOpen(session, mine, epoch)) return
      if (attachmentOf(session) !== 'foreground') {
        throw new RefError('Session is not attached in the foreground')
      }
      if (alreadyCurrent) {
        committed = true
        return
      }
      const previousId = currentId.value
      const previous = previousId !== undefined && previousId !== id ? chats.get(previousId) : undefined
      currentId.value = id
      committed = true
      if (previous && previous !== session && attachmentOf(previous) !== 'detached') {
        try {
          await detachTracked(previous, epoch)
        } catch (error) {
          notices.pushError(error)
        }
      }
    } catch (error) {
      hasPrimaryError = true
      throw error
    } finally {
      try {
        await finishOpen(session, mine, acquired, committed)
      } catch (cleanupError) {
        if (hasPrimaryError) notices.pushError(cleanupError)
        else throw cleanupError
      }
    }
  }

  async function openFromSplit(id: string, mine: number, target?: SessionJumpTarget): Promise<void> {
    const epoch = connectionEpoch
    if (mine !== latestOpen || !isCurrentConnection(epoch)) return
    const session = chat(id)
    opening = { id, mine, epoch, session }
    let acquired = false
    let committed = false
    let hasPrimaryError = false
    try {
      await waitTileJob(session)
      if (!isCurrentOpen(session, mine, epoch)) return
      // A view that waited for the offer loads again as it attaches: its state is from before the stop.
      const synced = syncedEpoch.get(session) === epoch
      if (deferred.has(id) || !synced) {
        await attachUndeferred(id, () => session.attach(true))
        acquired = true
      } else if (attachmentOf(session) !== 'foreground') {
        await session.setForeground(true)
        acquired = true
      }
      if (!isCurrentOpen(session, mine, epoch)) return
      if (attachmentOf(session) !== 'foreground') {
        throw new RefError('Session is not attached in the foreground')
      }
      watchedTiles.delete(session)
      syncedEpoch.set(session, epoch)
      if (session.info?.live) showInfo(session.info)
      if (target && !(await applyJumpTarget(session, target, mine, epoch))) return
      if (!isCurrentOpen(session, mine, epoch)) return
      if (attachmentOf(session) !== 'foreground') {
        throw new RefError('Session is not attached in the foreground')
      }
      const previousId = currentId.value
      const previous = previousId !== undefined && previousId !== id ? chats.get(previousId) : undefined
      currentId.value = id
      mode.value = 'single'
      zoomedId.value = undefined
      tileFocusId.value = undefined
      committed = true
      await cleanupAfterLeavingSplit(session, previous, epoch)
    } catch (error) {
      hasPrimaryError = true
      throw error
    } finally {
      try {
        await finishOpen(session, mine, acquired, committed)
      } catch (cleanupError) {
        if (hasPrimaryError) notices.pushError(cleanupError)
        else throw cleanupError
      }
    }
  }

  async function newSession(options: NewSessionOptions = {}): Promise<string> {
    if (connection.readonly) return ''
    const info = await connection.getApi().createSession(options.cwd ?? cwd.value, options)
    cwd.value = info.cwd
    live.value = sortLive(
      [...live.value.filter((session) => session.id !== info.id), info],
      settingsStore.settings.sidebarRunningOrder,
    )
    await openSession(info.id)
    return info.id
  }

  async function detachCurrent(): Promise<void> {
    latestOpen++
    latestOpenTarget = undefined
    if (connection.readonly) {
      if (zoomedId.value) unzoom()
      return
    }
    const epoch = connectionEpoch
    const wasSplit = isSplitMode()
    if (wasSplit && zoomedId.value) unzoom()
    const previousId = currentId.value
    if (!previousId) return
    const previous = chats.get(previousId)
    currentId.value = undefined
    if (previous && attachmentOf(previous) !== 'detached' && isCurrentConnection(epoch)) {
      if (!isProtectedOpening(previous)) {
        await detachTracked(previous, epoch)
      }
      if (
        isCurrentConnection(epoch) &&
        chats.get(previous.id) === previous &&
        !isCurrentSession(previous) &&
        attachmentOf(previous) !== 'detached'
      ) {
        await enqueueOpen(async () => {
          if (!isCurrentConnection(epoch)) return
          if (chats.get(previous.id) !== previous || isCurrentSession(previous)) return
          if (attachmentOf(previous) !== 'detached') {
            await detachTracked(previous, epoch)
          }
        })
      }
    }
    if (wasSplit && isCurrentConnection(epoch) && isSplitMode()) await syncTiles()
  }

  // A session is gone (closed here, by another client, or by the backend). When it was the open one in
  // single view, the oldest remaining live session takes over; when none is left, none is auto-created.
  // `listener` hears of every session that is gone (closed here or elsewhere), to drop what hangs on it.
  function onGone(listener: (id: string) => void): void {
    goneListeners.add(listener)
  }

  async function discard(id: string): Promise<void> {
    const session = chats.get(id)
    const known = session !== undefined || live.value.some((entry) => entry.id === id)
    if (!known) return // already handled: the closed event and the response of Close both end here
    if (latestOpenTarget === id) {
      latestOpen++
      latestOpenTarget = undefined
    }
    if (session) {
      if (opening?.session === session) opening = undefined
      watchedTiles.delete(session)
      tileJobs.delete(session)
      syncedEpoch.delete(session)
      chats.delete(id)
      session.dispose()
    }
    deferred.delete(id)
    for (const listener of goneListeners) listener(id)
    live.value = live.value.filter((entry) => entry.id !== id)
    if (!connection.readonly) {
      if (historyAtTop.value) {
        void refreshAllHistory().catch(notices.pushError)
      } else {
        historyStaleTop.value = true
        void refreshHistory().catch(notices.pushError)
      }
    }
    if (zoomedId.value === id) zoomedId.value = undefined
    if (tileFocusId.value === id) tileFocusId.value = undefined
    if (currentId.value !== id) return
    currentId.value = undefined
    if (isSplitMode()) return
    const hasPendingSplit = pendingEnterSplit > 0 && enterSplitMine === latestOpen
    if (hasPendingSplit || latestOpenTarget !== undefined) return
    const next = live.value[0]
    if (next) await openSession(next.id)
  }

  async function closeSession(id: string): Promise<void> {
    if (connection.readonly) return
    await connection.getApi().close(id)
    await discard(id)
  }

  async function renameSession(id: string, title: string): Promise<void> {
    if (connection.readonly) return
    const updated = await connection.getApi().setTitle(id, title)
    showInfo(updated)
    if (history.value.some((session) => session.id === updated.id)) {
      history.value = replaceHistoryEntry(history.value, updated)
    }
    updateSidebarHistoryEntry(updated)
    notices.push('info', translate('command.rename.done', { title: sessionLabel(updated) }))
  }

  async function setGoal(id: string, goal: SessionGoal | null): Promise<SessionInfo | undefined> {
    if (connection.readonly) return undefined
    const updated = await connection.getApi().setGoal(id, goal)
    showInfo(updated)
    return updated
  }

  function replaceHistoryEntry(list: readonly SessionInfo[], updated: SessionInfo): SessionInfo[] {
    return sortHistory(list.map((session) => (session.id === updated.id ? updated : session)))
  }

  function hasActiveHistoryFilter(filter: HistoryFilterOptions): boolean {
    return Boolean(filter.cwd || filter.creator || filter.query)
  }

  function activeOrCurrentHistoryFilter(): HistoryFilterOptions {
    return sidebarHistorySynced.value ? activeSidebarHistoryFilter : currentSidebarHistoryFilter()
  }

  function syncLoadedPagesFromSlots(slots: readonly (SessionInfo | undefined)[], total: number): void {
    sidebarHistoryLoadedPages.clear()
    if (total <= 0) return
    const pageCount = Math.ceil(total / HISTORY_PAGE_SIZE)
    for (let page = 0; page < pageCount; ++page) {
      const start = page * HISTORY_PAGE_SIZE
      const end = Math.min(total, start + HISTORY_PAGE_SIZE)
      let full = start < end
      for (let i = start; i < end; ++i) {
        if (slots[i] === undefined) {
          full = false
          break
        }
      }
      if (full) sidebarHistoryLoadedPages.add(page)
    }
  }

  function resizeSlots(slots: (SessionInfo | undefined)[], total: number): (SessionInfo | undefined)[] {
    if (slots.length > total) {
      slots.length = total
    } else {
      while (slots.length < total) slots.push(undefined)
    }
    return slots
  }

  function contiguousLoadedLength(slots: readonly (SessionInfo | undefined)[]): number {
    let len = 0
    while (len < slots.length && slots[len] !== undefined) len++
    return len
  }

  function findInsertIndex(
    slots: readonly (SessionInfo | undefined)[],
    start: number,
    end: number,
    session: SessionInfo,
  ): number {
    for (let i = start; i < end; ++i) {
      const existing = slots[i]
      if (existing && compareHistory(session, existing) <= 0) return i
    }
    return end
  }

  function applySidebarSlotsUpdate(nextSlots: (SessionInfo | undefined)[], nextTotal: number): void {
    resizeSlots(nextSlots, nextTotal)
    syncLoadedPagesFromSlots(nextSlots, nextTotal)
    sidebarHistoryEpoch++
    sidebarHistoryLoadingPages.clear()
    sidebarHistoryTotal.value = nextTotal
    sidebarHistorySlots.value = nextSlots
    syncSidebarHistoryFromSlots()
  }

  function removeSidebarHistoryEntry(id: string, authoritativeTotal?: number | null): void {
    const prevSlots = sidebarHistorySlots.value
    const removedIndex = prevSlots.findIndex((session) => session?.id === id)
    if (removedIndex >= 0) {
      const nextSlots = [...prevSlots]
      nextSlots.splice(removedIndex, 1)
      const nextTotal = Math.max(0, authoritativeTotal ?? Math.max(0, sidebarHistoryTotal.value - 1))
      applySidebarSlotsUpdate(nextSlots, nextTotal)
      return
    }
    if (authoritativeTotal != null) {
      const nextTotal = Math.max(0, authoritativeTotal)
      const nextSlots = [...prevSlots]
      if (nextTotal < prevSlots.length) {
        const firstGap = nextSlots.findIndex((entry) => entry === undefined)
        if (firstGap >= 0 && nextSlots.slice(firstGap).some((entry) => entry !== undefined)) {
          nextSlots.fill(undefined, firstGap)
        }
      }
      applySidebarSlotsUpdate(nextSlots, nextTotal)
      return
    }
    const nextList = sidebarHistory.value.filter((session) => session.id !== id)
    if (nextList.length !== sidebarHistory.value.length) {
      syncingSlotsToSidebarHistory = true
      sidebarHistory.value = nextList
      syncingSlotsToSidebarHistory = false
    }
  }

  function upsertSidebarHistoryEntry(session: SessionInfo, authoritativeTotal?: number | null): void {
    if (session.live) {
      removeSidebarHistoryEntry(session.id, authoritativeTotal)
      return
    }
    const prevSlots = sidebarHistorySlots.value
    const prevTotal = sidebarHistoryTotal.value
    const oldIndex = prevSlots.findIndex((entry) => entry?.id === session.id)
    const contiguousLen = contiguousLoadedLength(prevSlots)
    const nextSlots = [...prevSlots]

    if (oldIndex >= 0) {
      const nextTotal = Math.max(0, authoritativeTotal ?? prevTotal)
      if (oldIndex < contiguousLen) {
        nextSlots.splice(oldIndex, 1)
        const prefixLen = contiguousLen - 1
        const prefixTail = prefixLen > 0 ? nextSlots[prefixLen - 1] : undefined
        if (
          prefixLen === nextTotal - 1 ||
          (prefixTail !== undefined && compareHistory(session, prefixTail) <= 0)
        ) {
          const insertIdx = findInsertIndex(nextSlots, 0, prefixLen, session)
          nextSlots.splice(insertIdx, 0, session)
          applySidebarSlotsUpdate(nextSlots, nextTotal)
          return
        }
        nextSlots.splice(prefixLen, 0, undefined)
        if (prefixLen + 1 < nextSlots.length) nextSlots.fill(undefined, prefixLen + 1)
        applySidebarSlotsUpdate(nextSlots, nextTotal)
        return
      }

      const prefixTail = contiguousLen > 0 ? nextSlots[contiguousLen - 1] : undefined
      if (
        (contiguousLen === 0 && nextTotal <= 1) ||
        (prefixTail !== undefined && compareHistory(session, prefixTail) <= 0)
      ) {
        nextSlots.splice(oldIndex, 1)
        const insertIdx = findInsertIndex(nextSlots, 0, contiguousLen, session)
        nextSlots.splice(insertIdx, 0, session)
        applySidebarSlotsUpdate(nextSlots, nextTotal)
        return
      }

      const page = Math.floor(oldIndex / HISTORY_PAGE_SIZE)
      const pStart = page * HISTORY_PAGE_SIZE
      const pEnd = Math.min(nextTotal, pStart + HISTORY_PAGE_SIZE)
      const pageFull = pStart < pEnd && nextSlots.slice(pStart, pEnd).every((entry) => entry !== undefined)
      if (pageFull) {
        const first = oldIndex === pStart ? nextSlots[pStart + 1] : nextSlots[pStart]
        const last = oldIndex === pEnd - 1 ? nextSlots[pEnd - 2] : nextSlots[pEnd - 1]
        const afterFirst = first === undefined || compareHistory(session, first) >= 0
        const beforeLast = last === undefined || compareHistory(session, last) <= 0
        if (afterFirst && beforeLast) {
          nextSlots.splice(oldIndex, 1)
          const insertIdx = findInsertIndex(nextSlots, pStart, pEnd - 1, session)
          nextSlots.splice(insertIdx, 0, session)
          applySidebarSlotsUpdate(nextSlots, nextTotal)
          return
        }
      }
      if (pStart < nextSlots.length) nextSlots.fill(undefined, pStart)
      applySidebarSlotsUpdate(nextSlots, nextTotal)
      return
    }

    if (authoritativeTotal != null && authoritativeTotal - prevTotal > 1) {
      if (HISTORY_PAGE_SIZE < nextSlots.length) nextSlots.fill(undefined, HISTORY_PAGE_SIZE)
      const insertLen = Math.min(contiguousLen, HISTORY_PAGE_SIZE)
      const prefixTail = insertLen > 0 ? nextSlots[insertLen - 1] : undefined
      if (insertLen === prevTotal || (prefixTail !== undefined && compareHistory(session, prefixTail) <= 0)) {
        const insertIdx = findInsertIndex(nextSlots, 0, insertLen, session)
        nextSlots.splice(insertIdx, 0, session)
      }
      applySidebarSlotsUpdate(nextSlots, Math.max(0, authoritativeTotal))
      void refreshSidebarHistory().catch(notices.pushError)
      return
    }

    const isAddition = authoritativeTotal == null ? true : authoritativeTotal > prevTotal
    const nextTotal = Math.max(0, authoritativeTotal ?? prevTotal + 1)
    const prefixTail = contiguousLen > 0 ? nextSlots[contiguousLen - 1] : undefined
    if (
      contiguousLen === prevTotal ||
      (prefixTail !== undefined && compareHistory(session, prefixTail) <= 0)
    ) {
      const insertIdx = findInsertIndex(nextSlots, 0, contiguousLen, session)
      nextSlots.splice(insertIdx, 0, session)
      if (!isAddition && contiguousLen + 1 < nextSlots.length) {
        nextSlots.fill(undefined, contiguousLen + 1)
      }
      applySidebarSlotsUpdate(nextSlots, nextTotal)
      return
    }

    if (!isAddition) {
      if (contiguousLen < nextSlots.length) nextSlots.fill(undefined, contiguousLen)
      applySidebarSlotsUpdate(nextSlots, nextTotal)
      return
    }

    const totalPages = Math.ceil(prevSlots.length / HISTORY_PAGE_SIZE)
    for (let page = Math.floor(contiguousLen / HISTORY_PAGE_SIZE); page < totalPages; ++page) {
      const pStart = page * HISTORY_PAGE_SIZE
      if (pStart < contiguousLen) continue
      const pEnd = Math.min(prevSlots.length, pStart + HISTORY_PAGE_SIZE)
      if (!nextSlots.slice(pStart, pEnd).every((entry) => entry !== undefined)) continue
      const first = nextSlots[pStart]
      const last = nextSlots[pEnd - 1]
      if (first && compareHistory(session, first) < 0) {
        nextSlots.splice(pStart, 0, undefined)
        break
      }
      if (last && compareHistory(session, last) <= 0) {
        const insertIdx = findInsertIndex(nextSlots, pStart, pEnd, session)
        nextSlots.splice(insertIdx, 0, session)
        break
      }
    }
    applySidebarSlotsUpdate(nextSlots, nextTotal)
  }

  function updateSidebarHistoryEntry(updated: SessionInfo): void {
    const slots = sidebarHistorySlots.value
    const index = slots.findIndex((session) => session?.id === updated.id)
    if (index < 0) return
    const hasGaps = slots.some((session) => session === undefined)
    if (!hasGaps) {
      const sorted = replaceHistoryEntry(
        slots.filter((session): session is SessionInfo => session !== undefined),
        updated,
      )
      sidebarHistorySlots.value = sorted
      sidebarHistoryTotal.value = sorted.length
      syncSidebarHistoryFromSlots()
      return
    }
    if (!updated.live && !hasActiveHistoryFilter(activeOrCurrentHistoryFilter()) && historyAtTop.value) {
      upsertSidebarHistoryEntry(updated, sidebarHistoryTotal.value)
      return
    }
    const nextSlots = [...slots]
    nextSlots[index] = updated
    sidebarHistorySlots.value = nextSlots
    syncSidebarHistoryFromSlots()
  }

  async function setSessionPinned(id: string, pinned: boolean): Promise<void> {
    if (connection.readonly) return
    const updated = await connection.getApi().setPinned(id, pinned)
    if (updated.live) {
      if (pinned && settingsStore.settings.sidebarRunningOrder.length > 0) {
        const nextOrder = [id, ...settingsStore.settings.sidebarRunningOrder.filter((entry) => entry !== id)]
        settingsStore.update((draft) => {
          draft.sidebarRunningOrder = nextOrder
        })
      }
      showInfo(updated)
    }
    if (history.value.some((session) => session.id === updated.id)) {
      history.value = replaceHistoryEntry(history.value, updated)
    }
    updateSidebarHistoryEntry(updated)
  }

  async function deleteHistory(id: string): Promise<void> {
    if (connection.readonly) return
    await connection.getApi().deleteSession(id)
    history.value = history.value.filter((session) => session.id !== id)
    invalidateResolvedSessions()
    removeSidebarHistoryEntry(id)
  }
  async function setSessionCwd(id: string, path: string): Promise<void> {
    if (connection.readonly) return
    const info = await connection.getApi().setCwd(id, path)
    const prevEffectiveCwd = effectiveCwd.value
    showInfo(info)
    cwd.value = info.cwd // new sessions of this window start there too
    if (effectiveCwd.value !== prevEffectiveCwd) skipNextConfigWatch(effectiveCwd.value)
    await connection.loadConfig(info.cwd)
  }

  async function setModel(id: string, model: ModelRef): Promise<void> {
    if (connection.readonly) return
    showInfo(await connection.getApi().setModel(id, model))
  }

  async function setAgent(id: string, agent: string): Promise<void> {
    if (connection.readonly) return
    showInfo(await connection.getApi().setAgent(id, agent))
  }

  // An empty `variant` rotates to the model's next one.
  async function setVariant(id: string, variant: string): Promise<void> {
    if (connection.readonly) return
    showInfo(await connection.getApi().setVariant(id, variant === '' ? undefined : variant))
  }

  // Back to the model's default (no variant).
  async function clearVariant(id: string): Promise<void> {
    if (connection.readonly) return
    showInfo(await connection.getApi().setVariant(id, ''))
  }

  // To the next agent (`direction` 1) or the previous one (-1), wrapping around.
  async function cycleAgent(id: string, direction: 1 | -1): Promise<void> {
    if (connection.readonly) return
    const agents = connection.config?.agents ?? []
    const currentAgent = infoOf(id)?.agent
    if (agents.length === 0 || currentAgent === undefined) return
    const index = agents.findIndex((agent) => agent.name === currentAgent)
    const next = agents[(index + direction + agents.length) % agents.length]
    if (next) await setAgent(id, next.name)
  }

  async function compact(id: string): Promise<void> {
    if (connection.readonly) return
    await connection.getApi().compact(id)
  }

  // Returns the absolute path the backend wrote.
  async function exportSession(id: string, path: string): Promise<string> {
    if (connection.readonly) return ''
    return connection.getApi().exportTranscript(id, path)
  }

  // Whether any session of the backend is running or waiting for the user.
  async function hasWorkingSessions(): Promise<boolean> {
    const sessions = await connection.getApi().listSessions()
    return sessions.some(isWorkingSession)
  }

  function peerCommand(sessionId: string, command: string, args?: string): Promise<string> {
    if (connection.readonly) return Promise.resolve('')
    return connection.getApi().peerCommand(sessionId, command, args)
  }

  async function setPeerName(sessionId: string, name: string): Promise<string> {
    if (connection.readonly) return ''
    const result = await peerCommand(sessionId, 'peers-name', name)
    const message = result?.trim() || translate('command.peername.done', { name })
    notices.push('info', message)
    return result
  }

  function listDirs(
    folder: string,
    options?: { cwd?: string; includeFiles?: boolean },
  ): Promise<{ path: string; dirs: string[]; files: string[] }> {
    if (connection.readonly) return Promise.resolve({ path: '', dirs: [], files: [] })
    return connection.getApi().listDirs(folder, options)
  }

  function currentSidebarHistoryFilter(): HistoryFilterOptions {
    const trimmedQuery = historyQuery.value.trim()
    const creator =
      historyCreator.value ||
      (settingsStore.settings.sidebarHistoryCreatorFilter === 'user' ? 'user' : undefined)
    const filterCwd = settingsStore.settings.sidebarHistoryCurrentDir ? effectiveCwd.value : undefined
    return {
      ...(filterCwd ? { cwd: filterCwd } : {}),
      ...(creator ? { creator } : {}),
      ...(trimmedQuery ? { query: trimmedQuery } : {}),
    }
  }

  function normalizeHistoryFilter(options?: HistoryFilterOptions): HistoryFilterOptions {
    const active = options ?? currentSidebarHistoryFilter()
    return {
      ...(active.cwd?.trim() ? { cwd: active.cwd.trim() } : {}),
      ...(active.creator?.trim() ? { creator: active.creator.trim() } : {}),
      ...(active.query?.trim() ? { query: active.query.trim() } : {}),
    }
  }

  function filterKey(options: HistoryFilterOptions): string {
    return JSON.stringify([options.cwd ?? '', options.creator ?? '', options.query ?? ''])
  }

  interface HistoryFetchOptions {
    cwd?: string
    creator?: string
    query?: string
    limit?: number
    offset?: number
    excludeLive?: boolean
  }

  async function fetchHistoryPage(
    options: HistoryFetchOptions,
  ): Promise<{ sessions: SessionInfo[]; total: number; legacy?: boolean }> {
    const api = connection.getApi() as {
      listHistoryPage?: (
        opts: HistoryFetchOptions,
      ) => Promise<{ sessions: SessionInfo[]; total: number; legacy?: boolean }>
      listHistory: (opts: HistoryFetchOptions) => Promise<SessionInfo[]>
    }
    if (typeof api.listHistoryPage === 'function') {
      return api.listHistoryPage(options)
    }
    const sessions = await api.listHistory({
      cwd: options.cwd,
      creator: options.creator,
      query: options.query,
      limit: options.limit,
      ...(options.offset && options.offset > 0 ? { offset: options.offset } : {}),
      ...(options.excludeLive ? { excludeLive: true } : {}),
    })
    const list = sessions ?? []
    return { sessions: list, total: (options.offset ?? 0) + list.length }
  }

  // Unfiltered sessions of one directory (or all), newest first. Includes the live ones.
  async function refreshHistory(forCwd?: string): Promise<void> {
    if (connection.readonly) return
    const serial = ++historySerial
    const result = await connection.getApi().listHistory({ cwd: forCwd, limit: HISTORY_LIMIT })
    if (serial !== historySerial) return
    history.value = result
    historyLoaded.value = true
  }

  // Sidebar history list, scoped by the active sidebar creator/directory/search filters, paginated with excludeLive.
  async function refreshSidebarHistory(options?: HistoryFilterOptions): Promise<void> {
    if (connection.readonly) return
    const serial = ++sidebarHistorySerial
    const normalized = normalizeHistoryFilter(options)
    const startedWithKey = filterKey(normalized)
    activeSidebarHistoryFilter = normalized
    sidebarHistoryRefreshingSerial = serial
    try {
      const api = connection.getApi() as { listHistoryPage?: unknown }
      const hasListHistoryPage = typeof api.listHistoryPage === 'function'
      const pageLimit: number = HISTORY_PAGE_SIZE
      let page = await fetchHistoryPage({
        cwd: normalized.cwd,
        creator: normalized.creator,
        query: normalized.query,
        limit: pageLimit,
        offset: 0,
        excludeLive: true,
      })
      if (serial !== sidebarHistorySerial) return
      if (page.legacy && pageLimit < HISTORY_LIMIT && hasListHistoryPage) {
        page = await fetchHistoryPage({
          cwd: normalized.cwd,
          creator: normalized.creator,
          query: normalized.query,
          limit: HISTORY_LIMIT,
          offset: 0,
          excludeLive: true,
        })
        if (serial !== sidebarHistorySerial) return
      }
      if (sidebarHistoryRefreshingSerial === serial) sidebarHistoryRefreshingSerial = 0
      sidebarHistoryEpoch++
      sidebarHistoryLoadedPages.clear()
      sidebarHistoryLoadingPages.clear()
      if (page.legacy) {
        sidebarHistorySynced.value = false
        sidebarHistory.value = [...page.sessions]
        sidebarHistoryLoaded.value = true
        historyStaleTop.value = false
        return
      }
      const total = Math.max(page.total, page.sessions.length)
      const slots = new Array<SessionInfo | undefined>(total).fill(undefined)
      for (let i = 0; i < page.sessions.length && i < total; ++i) {
        slots[i] = page.sessions[i]
      }
      sidebarHistoryLoadedPages.add(0)
      sidebarHistoryTotal.value = total
      sidebarHistorySlots.value = slots
      syncSidebarHistoryFromSlots()
      sidebarHistoryLoaded.value = true
      historyStaleTop.value = false
      if (options === undefined && filterKey(currentSidebarHistoryFilter()) === startedWithKey) {
        sidebarHistorySynced.value = true
      }
    } finally {
      if (sidebarHistoryRefreshingSerial === serial) sidebarHistoryRefreshingSerial = 0
    }
  }

  async function ensureSidebarHistoryRange(startIndex: number, endIndex: number): Promise<void> {
    if (connection.readonly) return
    if (sidebarHistoryRefreshingSerial !== 0) return
    const total = sidebarHistoryTotal.value
    if (total <= 0 || !sidebarHistoryLoaded.value) return
    const clampedStart = clamp(Math.floor(startIndex), 0, total)
    const clampedEnd = clamp(Math.ceil(endIndex), 0, total)
    if (clampedEnd <= clampedStart) return

    const firstPage = Math.floor(clampedStart / HISTORY_PAGE_SIZE)
    const lastPage = Math.floor((clampedEnd - 1) / HISTORY_PAGE_SIZE)
    const pagesToLoad: number[] = []
    for (let pageIndex = firstPage; pageIndex <= lastPage; ++pageIndex) {
      if (sidebarHistoryLoadedPages.has(pageIndex) || sidebarHistoryLoadingPages.has(pageIndex)) continue
      pagesToLoad.push(pageIndex)
    }
    if (pagesToLoad.length === 0) return

    const serial = sidebarHistorySerial
    const epoch = sidebarHistoryEpoch
    const filter = activeSidebarHistoryFilter
    await Promise.all(
      pagesToLoad.map(async (pageIndex) => {
        sidebarHistoryLoadingPages.add(pageIndex)
        const offset = pageIndex * HISTORY_PAGE_SIZE
        try {
          const page = await fetchHistoryPage({
            cwd: filter.cwd,
            creator: filter.creator,
            query: filter.query,
            limit: HISTORY_PAGE_SIZE,
            offset,
            excludeLive: true,
          })
          if (serial !== sidebarHistorySerial || epoch !== sidebarHistoryEpoch) return
          const nextTotal = Math.max(page.total, offset + page.sessions.length)
          const prevSlots = sidebarHistorySlots.value
          const nextSlots = new Array<SessionInfo | undefined>(nextTotal).fill(undefined)
          const pageEnd = Math.min(nextTotal, offset + HISTORY_PAGE_SIZE)
          const seenIds = new Set<string>()
          for (let i = 0; i < prevSlots.length && i < nextTotal; ++i) {
            if (i >= offset && i < pageEnd) continue
            const existing = prevSlots[i]
            if (!existing || seenIds.has(existing.id)) continue
            seenIds.add(existing.id)
            nextSlots[i] = existing
          }
          let writeIdx = offset
          for (let i = 0; i < page.sessions.length && writeIdx < pageEnd; ++i) {
            const entry = page.sessions[i]
            if (!entry || seenIds.has(entry.id)) continue
            seenIds.add(entry.id)
            nextSlots[writeIdx++] = entry
          }
          sidebarHistoryLoadedPages.add(pageIndex)
          sidebarHistoryTotal.value = nextTotal
          sidebarHistorySlots.value = nextSlots
          syncSidebarHistoryFromSlots()
        } finally {
          if (epoch === sidebarHistoryEpoch) sidebarHistoryLoadingPages.delete(pageIndex)
        }
      }),
    )
  }

  async function refreshAllHistory(): Promise<void> {
    if (connection.readonly) return
    await Promise.all([refreshHistory(), refreshSidebarHistory()])
  }

  async function ensureTile(session: ChatSession): Promise<void> {
    const epoch = connectionEpoch
    const existing = tileJobs.get(session)
    if (existing) {
      let failed: unknown
      let didFail = false
      try {
        await existing
      } catch (error) {
        failed = error
        didFail = true
      }
      if (!isCurrentConnection(epoch)) return
      if (didFail) {
        if (session.attachment === 'watching' && isSplitWanted(session)) {
          watchedTiles.add(session)
          return
        }
        throw failed
      }
    }
    if (!isCurrentConnection(epoch) || !isSplitWanted(session)) return
    if (session.attachment === 'watching') {
      watchedTiles.add(session)
      return
    }
    if (session.attachment !== 'detached') return

    let job!: Promise<void>
    job = (async () => {
      try {
        if (!isCurrentConnection(epoch) || !isSplitWanted(session) || session.attachment !== 'detached') {
          return
        }
        await session.attach(false)
        if (!isCurrentConnection(epoch) || chats.get(session.id) !== session) return
        if (attachmentOf(session) !== 'watching') return
        watchedTiles.add(session)
        syncedEpoch.set(session, epoch)
        if (isProtectedOpening(session) || isCurrentSession(session)) return
        if (!isSplitRetained(session)) {
          await session.detach()
          if (isCurrentConnection(epoch) && chats.get(session.id) === session) {
            watchedTiles.delete(session)
            syncedEpoch.delete(session)
          }
        }
      } finally {
        if (tileJobs.get(session) === job) tileJobs.delete(session)
      }
    })()
    tileJobs.set(session, job)
    await job
  }

  async function releaseTile(session: ChatSession): Promise<void> {
    const epoch = connectionEpoch
    const existing = tileJobs.get(session)
    if (existing) {
      let failed: unknown
      let didFail = false
      try {
        await existing
      } catch (error) {
        failed = error
        didFail = true
      }
      if (!isCurrentConnection(epoch)) return
      if (didFail) {
        if (session.attachment === 'detached') {
          watchedTiles.delete(session)
          return
        }
        throw failed
      }
    }
    if (!isCurrentConnection(epoch) || chats.get(session.id) !== session) return
    if (isProtectedOpening(session) || isCurrentSession(session) || isSplitRetained(session)) return
    if (session.attachment === 'detached') {
      watchedTiles.delete(session)
      syncedEpoch.delete(session)
      return
    }
    if (session.attachment !== 'watching') return

    let job!: Promise<void>
    job = (async () => {
      try {
        if (
          !isCurrentConnection(epoch) ||
          chats.get(session.id) !== session ||
          isProtectedOpening(session) ||
          isCurrentSession(session) ||
          isSplitRetained(session) ||
          session.attachment !== 'watching'
        ) {
          return
        }
        await session.detach()
        if (!isCurrentConnection(epoch) || chats.get(session.id) !== session) return
        watchedTiles.delete(session)
        syncedEpoch.delete(session)
        if (!isSplitWanted(session) || attachmentOf(session) !== 'detached') return
        await session.attach(false)
        if (!isCurrentConnection(epoch) || chats.get(session.id) !== session) return
        if (attachmentOf(session) !== 'watching') return
        watchedTiles.add(session)
        syncedEpoch.set(session, epoch)
        if (!isProtectedOpening(session) && !isCurrentSession(session) && !isSplitRetained(session)) {
          await session.detach()
          if (isCurrentConnection(epoch) && chats.get(session.id) === session) {
            watchedTiles.delete(session)
            syncedEpoch.delete(session)
          }
        }
      } finally {
        if (tileJobs.get(session) === job) tileJobs.delete(session)
      }
    })()
    tileJobs.set(session, job)
    await job
  }

  // Watches the tiles' sessions and lets go of those that no longer have a tile (keeping the hidden foreground session).
  async function syncTiles(): Promise<void> {
    if (mode.value !== 'split' || connection.state !== 'open') return
    const wanted = new Set(tileIds.value)
    const retained = new Set(allSplitTileIds.value)
    const jobs: Promise<void>[] = []
    for (const id of wanted) {
      const session = chat(id)
      if (isCurrentSession(session) || isProtectedOpening(session)) continue
      if (session.attachment === 'watching') {
        watchedTiles.add(session)
        continue
      }
      if (session.attachment === 'detached' || tileJobs.has(session)) {
        jobs.push(ensureTile(session))
      }
    }
    for (const session of [...watchedTiles]) {
      if (chats.get(session.id) !== session) {
        watchedTiles.delete(session)
        continue
      }
      if (session.attachment === 'detached') {
        if (!tileJobs.has(session)) watchedTiles.delete(session)
        continue
      }
      if (
        retained.has(session.id) ||
        isCurrentSession(session) ||
        isProtectedOpening(session) ||
        session.attachment !== 'watching'
      ) {
        continue
      }
      jobs.push(releaseTile(session))
    }
    if (tileFocusId.value !== undefined && !wanted.has(tileFocusId.value)) {
      tileFocusId.value = undefined
    }
    throwFirstRejected(await Promise.allSettled(jobs))
  }

  async function enterSplit(): Promise<void> {
    if (isSplitMode()) return
    const mine = ++latestOpen
    latestOpenTarget = undefined
    enterSplitMine = mine
    const queuedEpoch = connectionEpoch
    pendingEnterSplit++
    let entered = false
    let epoch = -1
    try {
      await enqueueOpen(async () => {
        if (mine !== latestOpen) return
        if (queuedEpoch !== connectionEpoch || connection.state !== 'open') {
          throw new RefError('not connected')
        }
        if (isSplitMode()) return
        epoch = connectionEpoch
        // Subscribing first, so that entering split view loses none of the background events.
        const sessions = await connection.getApi().watchAll(true)
        if (!isCurrentConnection(epoch)) return
        if (mine !== latestOpen) {
          if (!isSplitMode() && !connection.readonly) {
            try {
              await connection.getApi().watchAll(false)
            } catch (error) {
              notices.pushError(error)
            }
          }
          return
        }
        setLive(sessions)
        // Not under a crossfade: mounting every tile's conversation inside a view transition holds
        // the page frozen for the snapshot. The tiles have their own entrance animation.
        mode.value = 'split'
        tileFocusId.value = undefined
        entered = true
      })
    } finally {
      pendingEnterSplit = Math.max(0, pendingEnterSplit - 1)
    }
    if (entered && isCurrentConnection(epoch) && isSplitMode()) {
      await syncTiles()
    }
  }

  function leaveSplit(): Promise<void> {
    if (connection.readonly) return Promise.resolve()
    if (mode.value === 'single') {
      if (pendingEnterSplit > 0) {
        latestOpen++
        latestOpenTarget = undefined
      }
      return Promise.resolve()
    }
    const previousId = currentId.value
    const targetId = zoomedId.value ?? previousId
    const mine = ++latestOpen
    latestOpenTarget = targetId
    const queuedEpoch = connectionEpoch
    return enqueueOpen(async () => {
      try {
        if (mine !== latestOpen) return
        if (queuedEpoch !== connectionEpoch || connection.state !== 'open') {
          throw new RefError('not connected')
        }
        if (connection.readonly || !isSplitMode()) return
        const epoch = connectionEpoch
        const previous = previousId !== undefined ? chats.get(previousId) : undefined
        if (!targetId) {
          currentId.value = undefined
          mode.value = 'single'
          zoomedId.value = undefined
          tileFocusId.value = undefined
          await cleanupAfterLeavingSplit(undefined, previous, epoch)
          return
        }
        const session = chat(targetId)
        opening = { id: targetId, mine, epoch, session }
        let acquired = false
        let committed = false
        let hasPrimaryError = false
        try {
          await waitTileJob(session)
          if (!isCurrentOpen(session, mine, epoch)) return
          const synced = syncedEpoch.get(session) === epoch
          if (deferred.has(targetId) || !synced) {
            await attachUndeferred(targetId, () => session.attach(true))
            acquired = true
          } else if (attachmentOf(session) !== 'foreground') {
            await session.setForeground(true)
            acquired = true
          }
          if (!isCurrentOpen(session, mine, epoch)) return
          if (attachmentOf(session) !== 'foreground') {
            throw new RefError('Session is not attached in the foreground')
          }
          watchedTiles.delete(session)
          syncedEpoch.set(session, epoch)
          currentId.value = targetId
          mode.value = 'single'
          zoomedId.value = undefined
          tileFocusId.value = undefined
          committed = true
          await cleanupAfterLeavingSplit(session, previous, epoch)
        } catch (error) {
          hasPrimaryError = true
          throw error
        } finally {
          try {
            await finishOpen(session, mine, acquired, committed)
          } catch (cleanupError) {
            if (hasPrimaryError) notices.pushError(cleanupError)
            else throw cleanupError
          }
        }
      } finally {
        if (mine === latestOpen && latestOpenTarget === targetId) latestOpenTarget = undefined
      }
    })
  }

  async function toggleSplit(): Promise<void> {
    if (connection.readonly) return
    if (mode.value === 'split') await leaveSplit()
    else await enterSplit()
  }

  // Enlarges a tile; it becomes the session that split view returns to.
  function zoomTile(id: string): void {
    if (mode.value !== 'split' || !tileIds.value.includes(id)) return
    tileFocusId.value = id
    zoomedId.value = id
  }

  function unzoom(): void {
    zoomedId.value = undefined
  }

  function focusTile(id: string | undefined): void {
    tileFocusId.value = id !== undefined && tileIds.value.includes(id) ? id : undefined
  }

  // The tile nearest to the focused one in the direction (dx, dy), each -1, 0 or 1.
  function moveTileFocus(dx: number, dy: number): void {
    const ids = tileIds.value
    const from = tileFocusId.value ? ids.indexOf(tileFocusId.value) : -1
    const target = from < 0 ? 0 : neighbor(tileRects.value, from, dx, dy)
    const id = target === undefined ? undefined : ids[target]
    if (id) tileFocusId.value = id
  }

  function setTileRects(rects: readonly Rect[]): void {
    tileRects.value = rects
  }

  function setHistoryAtTop(atTop: boolean): void {
    historyAtTop.value = atTop
    if (atTop && historyStaleTop.value) {
      historyStaleTop.value = false
      const expectedSerial = sidebarHistorySerial + 1
      void refreshSidebarHistory().catch((error) => {
        if (sidebarHistorySerial === expectedSerial) historyStaleTop.value = true
        notices.pushError(error)
      })
    }
  }

  function removeResumedFromHistory(ids: readonly string[]): void {
    if (ids.length === 0) return
    const idSet = new Set(ids)
    const knownNonLiveIds = new Set(history.value.filter((entry) => !entry.live).map((entry) => entry.id))
    if (history.value.some((entry) => idSet.has(entry.id))) {
      history.value = history.value.filter((entry) => !idSet.has(entry.id))
    }
    const inSlotsIds = ids.filter((id) => sidebarHistorySlots.value.some((entry) => entry?.id === id))
    const nonLiveMissingIds =
      sidebarHistoryLoaded.value && !hasActiveHistoryFilter(activeOrCurrentHistoryFilter())
        ? ids.filter((id) => !inSlotsIds.includes(id) && knownNonLiveIds.has(id))
        : []
    if (inSlotsIds.length === 0 && nonLiveMissingIds.length === 0) return
    if (!historyAtTop.value) {
      historyStaleTop.value = true
      return
    }
    for (const id of inSlotsIds) {
      removeSidebarHistoryEntry(id)
    }
    for (const id of nonLiveMissingIds) {
      removeSidebarHistoryEntry(id, Math.max(0, sidebarHistoryTotal.value - 1))
    }
  }

  function applyHotHistoryChange(change: HistoryChange): void {
    if (change.kind === 'deleted') {
      history.value = history.value.filter((session) => session.id !== change.session_id)
      return
    }
    if (change.kind === 'upserted' || change.kind === 'pinned') {
      history.value = sortHistory([
        ...history.value.filter((session) => session.id !== change.session.id),
        change.session,
      ]).slice(0, HISTORY_LIMIT)
    }
  }

  function matchesSidebarHistoryFilter(
    session: SessionInfo,
    filter: HistoryFilterOptions,
  ): boolean | 'uncertain' {
    if (session.live) return false
    if (filter.cwd && session.cwd !== filter.cwd) return false
    const byId = new Map<string, SessionInfo>()
    for (const entry of history.value) byId.set(entry.id, entry)
    for (const entry of sidebarHistory.value) byId.set(entry.id, entry)
    for (const entry of live.value) byId.set(entry.id, entry)
    if (filter.creator) {
      if (filter.creator === 'user') {
        if (session.parent) return false
      } else if (session.parent !== filter.creator) {
        if (!session.parent) return false
        const parent = byId.get(session.parent)
        if (!parent) return 'uncertain'
        if (parent.name.toLowerCase() !== filter.creator.toLowerCase()) return false
      }
    }
    if (filter.query) {
      const creator = creatorKeywords(byId, session)
      if (matchesQuery(session, filter.query, creator)) return true
      if (session.parent && !byId.has(session.parent)) return 'uncertain'
      return false
    }
    return true
  }

  function applyHistoryChange(change: HistoryChange, total?: number | null): void {
    applyHotHistoryChange(change)
    if (!sidebarHistoryLoaded.value) return

    const filter = activeOrCurrentHistoryFilter()
    const filtered = hasActiveHistoryFilter(filter)

    if (!historyAtTop.value) {
      if (!filtered && total != null) {
        sidebarHistoryTotal.value = Math.max(0, total)
      }
      historyStaleTop.value = true
      return
    }

    if (!filtered) {
      if (change.kind === 'deleted') {
        removeSidebarHistoryEntry(change.session_id, total)
      } else if (change.kind === 'upserted' || change.kind === 'pinned') {
        upsertSidebarHistoryEntry(change.session, total)
      }
      return
    }

    if (change.kind === 'deleted') {
      const inSlots = sidebarHistorySlots.value.some((entry) => entry?.id === change.session_id)
      if (inSlots) {
        removeSidebarHistoryEntry(change.session_id, null)
        return
      }
      const contiguousLen = contiguousLoadedLength(sidebarHistorySlots.value)
      if (sidebarHistoryTotal.value > contiguousLen) {
        void refreshSidebarHistory().catch(notices.pushError)
      }
      return
    }

    if (change.kind === 'upserted' || change.kind === 'pinned') {
      const session = change.session
      const oldIndex = sidebarHistorySlots.value.findIndex((entry) => entry?.id === session.id)
      const matched = matchesSidebarHistoryFilter(session, filter)
      if (matched === false) {
        if (oldIndex >= 0) removeSidebarHistoryEntry(session.id, null)
        return
      }
      if (matched === 'uncertain') {
        void refreshSidebarHistory().catch(notices.pushError)
        return
      }
      const contiguousLen = contiguousLoadedLength(sidebarHistorySlots.value)
      if (oldIndex >= 0) {
        if (oldIndex < contiguousLen) {
          const tailIndex = oldIndex === contiguousLen - 1 ? contiguousLen - 2 : contiguousLen - 1
          const prefixTail = tailIndex >= 0 ? sidebarHistorySlots.value[tailIndex] : undefined
          if (
            contiguousLen === sidebarHistoryTotal.value ||
            (prefixTail !== undefined && compareHistory(session, prefixTail) <= 0)
          ) {
            upsertSidebarHistoryEntry(session, sidebarHistoryTotal.value)
            return
          }
        }
        void refreshSidebarHistory().catch(notices.pushError)
        return
      }
      if (change.kind === 'upserted') {
        upsertSidebarHistoryEntry(session, sidebarHistoryTotal.value + 1)
        return
      }
      if (contiguousLen === sidebarHistoryTotal.value) {
        upsertSidebarHistoryEntry(session, sidebarHistoryTotal.value + 1)
        return
      }
      void refreshSidebarHistory().catch(notices.pushError)
    }
  }

  function showInfo(info: SessionInfo): void {
    const wasLive = live.value.some((session) => session.id === info.id)
    live.value = sortLive(
      [...live.value.filter((session) => session.id !== info.id), info],
      settingsStore.settings.sidebarRunningOrder,
    )
    chats.get(info.id)?.setInfo(info)
    if (info.live && !wasLive) {
      removeResumedFromHistory([info.id])
    }
  }

  function setLive(sessions: readonly SessionInfo[]): void {
    const prevLive = live.value
    const prevLiveIds = new Set(prevLive.map((session) => session.id))
    const newlyLiveIds = sessions
      .filter((session) => !prevLiveIds.has(session.id))
      .map((session) => session.id)
    const liveIds = new Set(sessions.map((session) => session.id))
    for (const id of prevLiveIds) {
      if (liveIds.has(id)) continue
      suspendImages(chats.get(id))
    }
    if (connection.readonly) {
      live.value = sortLive(sessions, settingsStore.settings.sidebarRunningOrder)
      if (liveIdentityChanged(prevLive, live.value)) invalidateResolvedSessions()
      for (const info of sessions) chats.get(info.id)?.setInfo(info)
      if (zoomedId.value !== undefined && !liveIds.has(zoomedId.value)) unzoom()
      return
    }
    for (const id of liveIds) pendingRestoreOrderIds.delete(id)
    const currentOrder = settingsStore.settings.sidebarRunningOrder
    const pruned = currentOrder.filter((id) => liveIds.has(id) || pendingRestoreOrderIds.has(id))
    if (pruned.length !== currentOrder.length) {
      settingsStore.update((draft) => {
        draft.sidebarRunningOrder = pruned
      })
    }
    live.value = sortLive(sessions, pruned)
    if (liveIdentityChanged(prevLive, live.value)) invalidateResolvedSessions()
    for (const info of sessions) chats.get(info.id)?.setInfo(info)
    removeResumedFromHistory(newlyLiveIds)
  }

  function preservePendingRestoreOrder(order: string[]): string[] {
    if (pendingRestoreOrderIds.size === 0) return order
    const previous = settingsStore.settings.sidebarRunningOrder
    for (let i = 0; i < previous.length; ++i) {
      const id = previous[i]!
      if (!pendingRestoreOrderIds.has(id) || order.includes(id)) continue
      let insertAt = 0
      for (let prevIdx = i - 1; prevIdx >= 0; --prevIdx) {
        const anchorIndex = order.indexOf(previous[prevIdx]!)
        if (anchorIndex >= 0) {
          insertAt = anchorIndex + 1
          break
        }
      }
      order.splice(insertAt, 0, id)
    }
    return order
  }

  function moveRunningSession(id: string, toIndex: number): void {
    if (connection.readonly || live.value.length <= 1) return
    const fromIndex = live.value.findIndex((session) => session.id === id)
    if (fromIndex < 0) return
    const target = live.value[fromIndex]
    if (!target) return
    const pinnedCount = live.value.filter((session) => session.pinned_at != null).length
    const isPinned = target.pinned_at != null
    const minIndex = isPinned ? 0 : pinnedCount
    const maxIndex = isPinned ? pinnedCount - 1 : live.value.length - 1
    if (minIndex >= maxIndex) return
    const clamped = clamp(toIndex, minIndex, maxIndex)
    if (fromIndex === clamped) return
    const list = [...live.value]
    const [moved] = list.splice(fromIndex, 1)
    if (!moved) return
    list.splice(clamped, 0, moved)
    live.value = list
    const nextOrder = preservePendingRestoreOrder(list.map((session) => session.id))
    settingsStore.update((draft) => {
      draft.sidebarRunningOrder = nextOrder
    })
  }
  function onSessionEvent(frame: Extract<EventFrame, { kind: 'event' }>): void {
    const { session_id: id, event } = frame
    const session = chats.get(id)
    const isInBackground = mode.value === 'split' || id !== currentId.value
    if (event.type === 'error' && isInBackground) {
      const info = infoOf(id)
      notices.push('error', errorToast(info ? sessionLabel(info) : id, event.text))
    }
    if (event.type === 'info') {
      if (event.info.live) {
        showInfo(event.info)
      } else {
        session?.applyEvent(event)
      }
      if (history.value.some((entry) => entry.id === event.info.id)) {
        history.value = replaceHistoryEntry(history.value, event.info)
      }
      updateSidebarHistoryEntry(event.info)
      return
    }
    session?.applyEvent(event)
    if (event.type === 'closed') void discard(id).catch(notices.pushError)
  }

  function onFrame(frame: EventFrame): void {
    if (frame.kind === 'sessions') setLive(frame.sessions)
    if (frame.kind === 'event') onSessionEvent(frame)
    if (connection.readonly) return
    if (frame.kind === 'groups_changed') groups.value = frame.groups
    if (frame.kind === 'restore_offer') onRestoreOffer(frame)
    if (frame.kind === 'history_changed') {
      invalidateResolvedSessions()
      if (frame.change?.kind === 'deleted') suspendImages(chats.get(frame.change.session_id))
      if (frame.change && frame.change.kind !== 'reload') {
        applyHistoryChange(frame.change, frame.total)
      } else {
        void refreshAllHistory().catch(notices.pushError)
      }
    }
  }

  function setSplitFilter(filter: SplitFilter): void {
    splitFilter.value = filter
  }

  async function refreshGroups(): Promise<void> {
    if (connection.readonly) return
    const api = connection.getApi()
    const serial = ++groupsSerial
    const loaded = await api.listGroups()
    if (serial !== groupsSerial) return
    groups.value = loaded
  }

  async function syncSessionsAfterStashChange(): Promise<void> {
    const api = connection.getApi()
    const sessions = mode.value === 'split' ? await api.watchAll(true) : await api.listSessions()
    setLive(sessions)
    void refreshAllHistory().catch(notices.pushError)
  }

  async function stashAll(name?: string): Promise<StashGroup | null> {
    if (connection.readonly) return null
    const result = await connection.getApi().stashAll(name)
    groupsSerial++
    groups.value = result.groups
    await syncSessionsAfterStashChange()
    return result.group
  }

  async function createGroup(
    sessionIds: string[],
    options: { name?: string; stashLive?: boolean } = {},
  ): Promise<StashGroup> {
    if (connection.readonly) throw new Error(READ_ONLY_ERROR)
    const result = await connection.getApi().createGroup(sessionIds, options)
    groupsSerial++
    groups.value = result.groups
    await syncSessionsAfterStashChange()
    return result.group
  }

  async function renameGroup(groupId: string, name: string): Promise<void> {
    if (connection.readonly) return
    const next = await connection.getApi().renameGroup(groupId, name)
    groupsSerial++
    groups.value = next
  }

  async function setGroupLocked(groupId: string, locked: boolean): Promise<void> {
    if (connection.readonly) return
    const next = await connection.getApi().setGroupLocked(groupId, locked)
    groupsSerial++
    groups.value = next
  }

  async function deleteGroup(groupId: string): Promise<void> {
    if (connection.readonly) return
    const next = await connection.getApi().deleteGroup(groupId)
    groupsSerial++
    groups.value = next
  }

  async function addToGroup(
    groupId: string,
    sessionId: string,
    options: { position?: number; stashLive?: boolean } = {},
  ): Promise<void> {
    if (connection.readonly) return
    const next = await connection.getApi().addToGroup(groupId, sessionId, options)
    groupsSerial++
    groups.value = next
    if (options.stashLive ?? true) await syncSessionsAfterStashChange()
  }

  async function moveGroupMember(
    toGroupId: string,
    sessionId: string,
    position: number,
    options: { fromGroupId?: string; stashLive?: boolean } = {},
  ): Promise<void> {
    if (connection.readonly) return
    const next = await connection.getApi().moveGroupMember(toGroupId, sessionId, position, options)
    groupsSerial++
    groups.value = next
    if ((options.stashLive ?? true) && !options.fromGroupId) await syncSessionsAfterStashChange()
  }

  async function removeFromGroup(groupId: string, sessionId: string): Promise<void> {
    if (connection.readonly) return
    const next = await connection.getApi().removeFromGroup(groupId, sessionId)
    groupsSerial++
    groups.value = next
  }

  async function mergeGroups(sourceGroupId: string, targetGroupId: string): Promise<void> {
    if (connection.readonly) return
    const next = await connection.getApi().mergeGroups(sourceGroupId, targetGroupId)
    groupsSerial++
    groups.value = next
  }

  async function restoreGroup(groupId: string): Promise<string[]> {
    if (connection.readonly) return []
    const result = await connection.getApi().restoreGroup(groupId)
    groupsSerial++
    groups.value = result.groups
    await syncSessionsAfterStashChange()
    return result.restored_ids
  }

  function rollbackPendingRestore(sessionId: string): void {
    pendingRestoreOrderIds.delete(sessionId)
    if (live.value.some((session) => session.id === sessionId)) return
    const currentOrder = settingsStore.settings.sidebarRunningOrder
    if (!currentOrder.includes(sessionId)) return
    settingsStore.update((draft) => {
      draft.sidebarRunningOrder = draft.sidebarRunningOrder.filter((id) => id !== sessionId)
    })
  }

  async function restoreGroupMember(
    groupId: string,
    sessionId: string,
    options: { targetIndex?: number; pinned?: boolean } = {},
  ): Promise<boolean> {
    if (connection.readonly) return false
    let reservedOrder = false
    if (options.targetIndex != null && options.targetIndex >= 0) {
      const existingIndex = live.value.findIndex((session) => session.id === sessionId)
      if (existingIndex >= 0) {
        const toIndex = existingIndex < options.targetIndex ? options.targetIndex - 1 : options.targetIndex
        moveRunningSession(sessionId, toIndex)
      } else {
        const order = live.value.map((session) => session.id)
        const pinnedCount = live.value.filter((session) => session.pinned_at != null).length
        const minIndex = options.pinned ? 0 : pinnedCount
        const maxIndex = options.pinned ? pinnedCount : live.value.length
        const clamped = clamp(options.targetIndex, minIndex, maxIndex)
        order.splice(clamped, 0, sessionId)
        pendingRestoreOrderIds.add(sessionId)
        preservePendingRestoreOrder(order)
        settingsStore.update((draft) => {
          draft.sidebarRunningOrder = order
        })
        reservedOrder = true
      }
    }
    try {
      const result = await connection.getApi().restoreGroupMember(groupId, sessionId)
      groupsSerial++
      groups.value = result.groups
      await syncSessionsAfterStashChange()
      if (reservedOrder && !result.restored && !live.value.some((session) => session.id === sessionId)) {
        rollbackPendingRestore(sessionId)
      }
      return result.restored
    } catch (err) {
      if (reservedOrder) rollbackPendingRestore(sessionId)
      throw err
    }
  }

  function suspendImages(session: ChatSession | undefined): void {
    session?.suspendImagePreviews()
    session?.invalidateStoredImages()
  }

  function invalidateImagePreviews(): void {
    // The bridge revokes the whole scope's objects on config_changed.
    for (const session of chats.values()) {
      session.invalidateImagePreviews()
      session.invalidateStoredImages()
    }
  }

  function resetForBackendSwitch(options: { resetMode?: boolean } = {}): void {
    connectionEpoch++
    latestOpen++
    latestOpenTarget = undefined
    opening = undefined
    pendingEnterSplit = 0
    enterSplitMine = -1
    openChain = Promise.resolve()
    historySerial++
    sidebarHistorySerial++
    sidebarHistoryEpoch++
    sidebarHistoryRefreshingSerial = 0
    groupsSerial++
    skipConfigWatch = undefined
    notices.clear()
    for (const session of chats.values()) session.dispose()
    chats.clear()
    watchedTiles.clear()
    tileJobs.clear()
    pendingRestoreOrderIds.clear()
    restoreOffer.value = undefined
    deferred.clear()
    pendingRequested = undefined
    pendingSplit = false
    sidebarHistoryLoadedPages.clear()
    sidebarHistoryLoadingPages.clear()
    activeSidebarHistoryFilter = {}
    live.value = []
    history.value = []
    historyLoaded.value = false
    resolveUnsupported = false
    invalidateResolvedSessions()
    sidebarHistoryTotal.value = 0
    sidebarHistorySlots.value = []
    syncingSlotsToSidebarHistory = true
    sidebarHistory.value = []
    syncingSlotsToSidebarHistory = false
    sidebarHistoryLoaded.value = false
    sidebarHistorySynced.value = false
    historyAtTop.value = true
    historyStaleTop.value = false
    groups.value = []
    currentId.value = undefined
    if (options.resetMode) mode.value = 'single'
    zoomedId.value = undefined
    tileFocusId.value = undefined
    tileRects.value = []
    cwd.value = ''
    splitFilter.value = 'all'
  }

  async function resyncTile(session: ChatSession, epoch: number): Promise<void> {
    if (!isCurrentConnection(epoch) || chats.get(session.id) !== session) return
    if (isCurrentSession(session) || isProtectedOpening(session)) return
    const existing = tileJobs.get(session)
    if (existing) {
      await existing.catch(() => undefined)
      return
    }
    if (syncedEpoch.get(session) === epoch && session.attachment === 'watching') {
      watchedTiles.add(session)
      return
    }
    let job!: Promise<void>
    job = (async () => {
      try {
        if (
          !isCurrentConnection(epoch) ||
          chats.get(session.id) !== session ||
          isCurrentSession(session) ||
          isProtectedOpening(session) ||
          !isSplitRetained(session)
        ) {
          return
        }
        if (session.attachment === 'watching') {
          await session.resync()
        } else {
          await session.attach(false)
        }
        if (!isCurrentConnection(epoch) || chats.get(session.id) !== session) return
        if (attachmentOf(session) !== 'watching') return
        watchedTiles.add(session)
        syncedEpoch.set(session, epoch)
        if (!isProtectedOpening(session) && !isCurrentSession(session) && !isSplitRetained(session)) {
          await session.detach()
          if (isCurrentConnection(epoch) && chats.get(session.id) === session) {
            watchedTiles.delete(session)
            syncedEpoch.delete(session)
          }
        }
      } finally {
        if (tileJobs.get(session) === job) tileJobs.delete(session)
      }
    })()
    tileJobs.set(session, job)
    await job
  }

  async function reconcileAfterReconnect(epoch: number): Promise<void> {
    const targetId = currentId.value
    const currentSession = targetId !== undefined && !deferred.has(targetId) ? chats.get(targetId) : undefined
    const retainedSplitIds = mode.value === 'split' ? new Set(allSplitTileIds.value) : new Set<string>()
    const wantedSplitIds = mode.value === 'split' ? new Set(tileIds.value) : new Set<string>()

    for (const session of [...chats.values()]) {
      if (deferred.has(session.id) || session === currentSession || isProtectedOpening(session)) continue
      const keepAsTile =
        mode.value === 'split' &&
        retainedSplitIds.has(session.id) &&
        (watchedTiles.has(session) || wantedSplitIds.has(session.id))
      if (keepAsTile) continue
      watchedTiles.delete(session)
      syncedEpoch.delete(session)
      if (session.attachment !== 'detached') session.releaseAfterDisconnect()
    }

    const tasks: Promise<void>[] = []
    const isCurrentSynced = (session: ChatSession): boolean =>
      syncedEpoch.get(session) === epoch && session.attachment === 'foreground'
    if (
      currentSession &&
      chats.get(currentSession.id) === currentSession &&
      !isCurrentSynced(currentSession)
    ) {
      const mine = latestOpen
      tasks.push(
        enqueueOpen(async () => {
          if (!isCurrentOpen(currentSession, mine, epoch) || !isCurrentSession(currentSession)) return
          if (isCurrentSynced(currentSession)) return
          const active = { id: currentSession.id, mine, epoch, session: currentSession }
          opening = active
          let acquired = false
          try {
            await waitTileJob(currentSession)
            if (!isCurrentOpen(currentSession, mine, epoch) || !isCurrentSession(currentSession)) return
            if (attachmentOf(currentSession) === 'foreground') {
              await currentSession.resync()
              acquired = true
            } else {
              await currentSession.attach(true)
              acquired = true
            }
            if (!isCurrentOpen(currentSession, mine, epoch) || !isCurrentSession(currentSession)) {
              if (
                acquired &&
                isCurrentConnection(epoch) &&
                chats.get(currentSession.id) === currentSession &&
                !isCurrentSession(currentSession) &&
                attachmentOf(currentSession) === 'foreground'
              ) {
                await currentSession.detach()
              }
              return
            }
            watchedTiles.delete(currentSession)
            syncedEpoch.set(currentSession, epoch)
          } finally {
            if (opening === active) opening = undefined
          }
        }),
      )
    }

    if (mode.value === 'split') {
      const tilesToRestore = new Set<ChatSession>()
      for (const session of [...watchedTiles]) {
        if (chats.get(session.id) !== session || deferred.has(session.id)) {
          watchedTiles.delete(session)
          continue
        }
        if (session === currentSession || !retainedSplitIds.has(session.id)) {
          watchedTiles.delete(session)
          continue
        }
        tilesToRestore.add(session)
      }
      for (const id of wantedSplitIds) {
        if (deferred.has(id)) continue
        const session = chat(id)
        if (session === currentSession) continue
        tilesToRestore.add(session)
      }
      for (const session of tilesToRestore) {
        tasks.push(resyncTile(session, epoch))
      }
    }

    throwFirstRejected(await Promise.allSettled(tasks))
  }

  // Called when the connection opens. The first time, opens the requested session if given.
  async function onConnected(isReconnect: boolean, start: Startup): Promise<void> {
    if (isReconnect) connectionEpoch++
    const epoch = connectionEpoch
    resolveUnsupported = false
    invalidateResolvedSessions()
    const api = connection.getApi()
    if (connection.readonly) {
      if (isReconnect) {
        const sessions = await api.watchAll(true)
        if (!isCurrentConnection(epoch)) return
        setLive(sessions)
        const liveIds = new Set(sessions.map((session) => session.id))
        for (const id of [...chats.keys()]) {
          if (liveIds.has(id)) continue
          await discard(id)
        }
        if (!isCurrentConnection(epoch)) return
        const retained = new Set(allSplitTileIds.value)
        const resyncs: Promise<void>[] = []
        for (const session of [...chats.values()]) {
          if (chats.get(session.id) !== session) continue
          if (retained.has(session.id) && session.attachment !== 'detached') {
            resyncs.push(resyncTile(session, epoch))
          } else if (session.attachment !== 'detached') {
            session.releaseAfterDisconnect()
            watchedTiles.delete(session)
            syncedEpoch.delete(session)
          }
        }
        throwFirstRejected(await Promise.allSettled(resyncs))
        if (!isCurrentConnection(epoch)) return
        await syncTiles()
        return
      }
      const prevEffectiveCwd = effectiveCwd.value
      cwd.value = start.cwd ?? connection.hello?.cwd ?? ''
      if (effectiveCwd.value !== prevEffectiveCwd) skipNextConfigWatch(effectiveCwd.value)
      mode.value = 'split'
      tileFocusId.value = undefined
      zoomedId.value = undefined
      setLive(await api.watchAll(true))
      if (!isCurrentConnection(epoch)) return
      await syncTiles()
      return
    }
    restoreOffer.value = connection.hello?.restore_offer ?? undefined
    if (isReconnect) {
      await connection.loadConfig(effectiveCwd.value)
      if (!isCurrentConnection(epoch)) return
      const sessions = mode.value === 'split' ? await api.watchAll(true) : await api.listSessions()
      if (!isCurrentConnection(epoch)) return
      setLive(sessions)
      // A session closed while the connection was down never sent its `closed` event. One that the
      // offer brings back keeps its view until the offer is answered, shown as the backend left it,
      // and is attached again then.
      deferred.clear()
      const liveIds = new Set(sessions.map((session) => session.id))
      for (const id of [...chats.keys()]) {
        if (liveIds.has(id)) continue
        const candidate = offered(id)
        if (!candidate) {
          await discard(id)
          continue
        }
        deferred.add(id)
        chat(id).markStopped(candidate.info)
      }
      if (!isCurrentConnection(epoch)) return
      await reconcileAfterReconnect(epoch)
      if (!isCurrentConnection(epoch)) return
      void refreshGroups().catch(notices.pushError)
      // The address named a session that was still waiting for the offer. With no offer left it is
      // live again or in the history, and opens as at startup.
      if (pendingRequested !== undefined && !isOffered(pendingRequested)) {
        await openRequested(pendingRequested)
        if (pendingSplit) await enterSplit()
        pendingRequested = undefined
        pendingSplit = false
      }
      return
    }
    const prevEffectiveCwd = effectiveCwd.value
    cwd.value = start.cwd ?? connection.hello?.cwd ?? ''
    if (effectiveCwd.value !== prevEffectiveCwd) skipNextConfigWatch(effectiveCwd.value)
    await connection.loadConfig(effectiveCwd.value)
    setLive(await api.listSessions())
    void refreshAllHistory().catch(notices.pushError)
    void refreshGroups().catch(notices.pushError)
    if (start.sessionId !== undefined && isOffered(start.sessionId)) {
      // Attaching the requested session would load it and so drop the offer: it opens once the
      // offer is answered, as a view that survived a reconnect does.
      pendingRequested = start.sessionId
      pendingSplit = start.split
      return
    }
    await openRequested(start.sessionId)
    if (start.split) await enterSplit()
  }

  async function openRequested(sessionId: string | undefined): Promise<void> {
    if (!sessionId) return
    try {
      await openSession(sessionId)
    } catch (error) {
      notices.pushError(error)
    }
  }

  function offered(id: string): RestoreCandidate | undefined {
    return restoreOffer.value?.sessions.find((session) => session.info.id === id)
  }

  function isOffered(id: string): boolean {
    return offered(id) !== undefined
  }

  // A new offer shows its card. Without one the offer was answered or dropped: the views that
  // waited for it show their sessions again or close, and a window without a view of its own
  // opens the session that was last in front.
  function onRestoreOffer(frame: Extract<EventFrame, { kind: 'restore_offer' }>): void {
    const viewed = restoreOffer.value?.viewed
    restoreOffer.value = frame.offer ?? undefined
    if (frame.offer) return
    void settleRestoreOffer(frame.restored_ids, viewed).catch(notices.pushError)
  }

  async function settleRestoreOffer(
    restoredIds: readonly string[],
    viewed: string | null | undefined,
  ): Promise<void> {
    const restored = new Set(restoredIds)
    const waiting = [...deferred]
    deferred.clear()
    const restoredViews = waiting.filter((id) => restored.has(id))
    const resyncs = restoredViews.map((id) => chat(id).resync().catch(notices.pushError))
    for (const id of waiting) {
      if (!restored.has(id)) await discard(id)
    }
    await Promise.all(resyncs)

    const requested = pendingRequested // the session the address named, when it waited for the offer
    const split = pendingSplit
    pendingRequested = undefined
    pendingSplit = false
    // A requested session the answer did not bring back leaves the address: it stays in the history.
    if (requested !== undefined && !restored.has(requested)) writeLocation({ sessionId: undefined })
    // A window without a view of its own opens the session its address named, else the one that
    // was last in front, when the answer brought it back.
    const noView = currentId.value === undefined && mode.value === 'single'
    const candidates = [requested, viewed ?? undefined]
    const toOpen = candidates.find((id) => id !== undefined && restored.has(id))
    if (noView && toOpen !== undefined) await openRequested(toOpen)
    if (split) await enterSplit()
  }

  // Answers the offer: every offered session comes back, or none. Another window may answer
  // first: the request fails then, and the frame that follows tells every window alike.
  async function answerRestore(accept: boolean): Promise<void> {
    if (connection.readonly || answeringRestore.value) return
    answeringRestore.value = true
    try {
      const { failed } = await connection.getApi().answerRestore(accept)
      if (failed.length > 0) notices.push('error', restoreFailureText(failed))
    } catch (error) {
      if (!(error instanceof RefError && error.code === NO_RESTORE_OFFER)) notices.pushError(error)
    } finally {
      answeringRestore.value = false
    }
  }

  // Attaches a view that waited for the offer. The attach makes the backend drop the offer, and
  // the frame that follows leaves the view alone. An attach that fails leaves the offer in place,
  // and the view waiting for it.
  async function attachUndeferred<T>(id: string, attach: () => Promise<T>): Promise<T> {
    const wasDeferred = deferred.delete(id)
    const epoch = connectionEpoch
    const offer = restoreOffer.value
    const session = chats.get(id)
    try {
      return await attach()
    } catch (error) {
      if (
        wasDeferred &&
        epoch === connectionEpoch &&
        restoreOffer.value === offer &&
        offer !== undefined &&
        chats.get(id) === session &&
        isOffered(id)
      ) {
        deferred.add(id)
      }
      throw error
    }
  }

  // A prompt in a view that waits for the offer attaches the session first, as it was attached.
  async function attachIfDeferred(id: string): Promise<void> {
    if (!deferred.has(id)) return
    await attachUndeferred(id, () => chat(id).resync())
  }

  return {
    live,
    history,
    historyLoaded,
    sidebarHistory,
    sidebarHistoryTotal,
    sidebarHistorySlots,
    sidebarHistoryLoaded,
    sidebarHistorySynced,
    historyAtTop,
    historyStaleTop,
    historyQuery,
    historyCreator,
    historyCurrentDir,
    groups,
    splitFilter,
    currentId,
    current,
    focusedId,
    mode,
    zoomedId,
    tileFocusId,
    allSplitTileIds,
    tileIds,
    visibleSessionIds,
    cwd,
    effectiveCwd,
    chat,
    infoOf,
    onGone,
    openSession,
    resolveSessionId,
    sessionLabelById,
    resolveSessionLabel,
    hasSession,
    resolvedSessions: readonlyResolvedSessions,
    ensureSessionResolved,
    newSession,
    detachCurrent,
    closeSession,
    renameSession,
    setSessionPinned,
    deleteHistory,
    setSessionCwd,
    setModel,
    setAgent,
    setVariant,
    clearVariant,
    setGoal,
    cycleAgent,
    compact,
    exportSession,
    hasWorkingSessions,
    peerCommand,
    setPeerName,
    listDirs,
    refreshHistory,
    refreshSidebarHistory,
    ensureSidebarHistoryRange,
    setHistoryAtTop,
    moveRunningSession,
    enterSplit,
    leaveSplit,
    toggleSplit,
    zoomTile,
    unzoom,
    focusTile,
    moveTileFocus,
    setTileRects,
    setSplitFilter,
    refreshGroups,
    stashAll,
    createGroup,
    renameGroup,
    setGroupLocked,
    deleteGroup,
    addToGroup,
    moveGroupMember,
    removeFromGroup,
    mergeGroups,
    restoreGroup,
    restoreGroupMember,
    invalidateImagePreviews,
    resetForBackendSwitch,
    restoreOffer,
    answeringRestore,
    answerRestore,
    attachIfDeferred,
    onFrame,
    onConnected,
  }
})
