// Starts the app: connects, then opens the requested session if given.

import { translate } from '../i18n/index.ts'
import { SERVER_PARAM, TOKEN_PARAM } from '../net/backend.ts'
import { keys, sentKeyInClear, takeKeyFromAddress } from '../net/keystore.ts'
import { StartupError, browserEnvironment, resolveStartup } from '../net/startup.ts'
import { useConnectionStore } from './connection.ts'
import { useMcpStore } from './mcp.ts'
import { useNoticesStore } from './notices.ts'
import { useNotificationsStore } from './notifications.ts'
import { useWorkspaceStore } from './workspace.ts'

// Only a bookmark without ?server= can use ?token= as a legacy Web login key.
function takeKeyFromLocation(url: URL, direct: boolean, acceptKey = true): void {
  if (direct) return
  const original = url.href
  const temporary = url.searchParams.has(SERVER_PARAM)
  const upstreamToken = temporary && url.searchParams.getAll(TOKEN_PARAM).some(Boolean)
  if (temporary) {
    url.searchParams.delete(SERVER_PARAM)
    url.searchParams.delete(TOKEN_PARAM)
  }
  const found = takeKeyFromAddress(url)
  if (found.cleaned.href !== original) history.replaceState(history.state, '', found.cleaned)
  if (acceptKey && found.key !== undefined) keys.setKey(found.key)
  if (upstreamToken) useNoticesStore().push('warn', translate('key.upstreamInQuery'))
  if (found.inQuery && sentKeyInClear(found.cleaned)) {
    useNoticesStore().push('warn', translate('key.sentInClear'))
  }
}

export async function boot(): Promise<StartupError | undefined> {
  const url = new URL(location.href)
  const environment = browserEnvironment(url)
  const connection = useConnectionStore()
  const workspace = useWorkspaceStore()
  const notices = useNoticesStore()
  const mcp = useMcpStore()

  let resolved
  try {
    resolved = resolveStartup(environment)
  } catch (error) {
    if (url.searchParams.has(SERVER_PARAM)) takeKeyFromLocation(url, false, false)
    if (error instanceof StartupError) return error
    throw error
  }
  const { token, temporary, ...startup } = resolved
  takeKeyFromLocation(url, startup.direct === true)

  // A backend restarted after "too old" is the first usable connection, though not the first one.
  let loaded = false
  connection.onBeforeSwitch(({ leavingReadonly }) => {
    loaded = false
    workspace.resetForBackendSwitch({ resetMode: leavingReadonly })
    mcp.reset()
  })
  connection.onOpen((isReconnect) => {
    if (connection.backendTooOld) return
    const wasLoaded = loaded
    loaded = true
    workspace.onConnected(isReconnect && wasLoaded, startup).catch((error) => notices.pushError(error))
  })
  connection.onFrame((frame) => {
    if (frame.kind === 'toast') {
      notices.push(frame.level, frame.text)
      return
    }
    if (frame.kind === 'config_changed') {
      workspace.invalidateImagePreviews()
      if (connection.readonly) return
      const disposition = connection.noteConfigChanged()
      if (disposition === 'external') {
        for (const warning of frame.warnings) notices.push('warn', warning)
        connection.loadConfig(workspace.effectiveCwd, { silentWarnings: true }).catch(notices.pushError)
        mcp.refresh().catch(notices.pushError)
      }
      return
    }
    workspace.onFrame(frame)
  })
  useNotificationsStore().start()
  connection.start(startup.url, startup.cwd, { direct: startup.direct, token, temporary })
  return undefined
}
