// The connection to the backend: state, handshake result and the typed API.

import { defineStore } from 'pinia'
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { readFilesInfo, saveRow } from '../config/subscriptionEdits.ts'
import { translate } from '../i18n/index.ts'
import { RefApi } from '../net/api.ts'
import {
  clearSavedBackend,
  maskToken,
  readSavedBackend,
  resolveBackend,
  subscribeBackendStorage,
  validateBackendUrl,
  writeSavedBackend,
} from '../net/backend.ts'
import type { BackendConfig, BackendSource } from '../net/backend.ts'
import { channelTransport } from '../net/channel.ts'
import type { UpstreamTarget } from '../net/channel.ts'
import { RefConnection, RefError, RefFrameError, protocolOf } from '../net/connection.ts'
import type { ConnectionState, EventFrame, HelloResult } from '../net/connection.ts'
import { abortImageBindings, logoutImageSession } from '../net/imageGet.ts'
import { keys } from '../net/keystore.ts'
import { webSocket, webSocketTransport } from '../net/transport.ts'
import type { BridgeIssue, ServerInfo } from '../net/transport.ts'
import { PROTOCOL_VERSION } from '../proto/generated'
import type {
  ConfigFilesInfo,
  ConfigResetPreview,
  ConfigSubscriptionInput,
  ResetTarget,
  ServerConfigInfo,
} from '../proto/generated'
import { useDialogsStore } from './dialogs.ts'
import { useNoticesStore } from './notices.ts'
import { useSettingsStore } from './settings.ts'

const CLIENT_NAME = 'ref-web'

export type SwitchBackendAction =
  | { mode: 'temporary'; url: string; token?: string }
  | { mode: 'saveDefault'; url: string; token?: string }
  | { mode: 'restoreDefault' }

export interface BeforeSwitchContext {
  leavingReadonly: boolean
}

export interface StartOptions {
  direct?: boolean
  token?: string
  temporary?: BackendConfig
}

export const useConnectionStore = defineStore('connection', () => {
  const notices = useNoticesStore()
  const settings = useSettingsStore()
  const dialogs = useDialogsStore()
  const deferredDefault = ref(false)
  const state = ref<ConnectionState>('connecting')
  const detail = ref('')
  const bridgeIssue = ref<BridgeIssue>()
  const hello = shallowRef<HelloResult>()
  const config = shallowRef<ServerConfigInfo>()
  const serverInfo = shallowRef<ServerInfo>()
  const protocol = computed(() => protocolOf(hello.value))
  const readonly = computed(() => serverInfo.value?.readonly === true || hello.value?.readonly === true)
  const backendTooOld = computed(() => hello.value !== undefined && protocol.value < PROTOCOL_VERSION)
  const fatal = ref<string>() // i18n key of an error that stops the app before it connects
  const keyRequired = ref(false) // ref-web needs a key we do not have: the key-entry page shows
  const reconnected = ref(0) // counts the times the connection came back after a loss

  const temporaryBackend = shallowRef<BackendConfig>()
  const savedBackend = shallowRef<BackendConfig | undefined>(readSavedBackend())
  const observerDefault = ref(false)
  const frameListeners = new Set<(frame: EventFrame) => void>()
  const openListeners = new Set<(isReconnect: boolean) => void>()
  const beforeSwitchListeners = new Set<(context: BeforeSwitchContext) => void>()
  let connection: RefConnection | undefined
  let api: RefApi | undefined
  let opened = false

  let reloadingCount = 0
  let configSerial = 0
  const address = shallowRef<{ url: string; cwd: string | undefined; direct?: boolean; token?: string }>()
  let keyOutcome: ((accepted: boolean) => void) | undefined

  const resolved = computed(() => {
    const addr = address.value
    return resolveBackend({
      directUrl: addr?.direct ? addr.url : undefined,
      temporary: observerDefault.value ? undefined : temporaryBackend.value,
      saved: observerDefault.value ? undefined : savedBackend.value,
      defaultUrl: addr?.url ?? '',
    })
  })
  const backendSource = computed<BackendSource>(() => resolved.value.source)
  const activeBackendUrl = computed(() =>
    resolved.value.direct ? resolved.value.url : (resolved.value.upstreamUrl ?? ''),
  )
  const activeBackendToken = computed(() =>
    resolved.value.direct ? address.value?.token : resolved.value.token,
  )
  const maskedBackendToken = computed(() => maskToken(activeBackendToken.value))
  function settleKey(accepted: boolean): void {
    keyOutcome?.(accepted)
    keyOutcome = undefined
  }

  // A refused key is refused again: stop retrying and ask for a key.
  async function giveUpWithoutKey(): Promise<boolean> {
    if (!keys.required) return false
    abortImageBindings()
    if (!address.value?.direct) logoutImageSession()
    keyRequired.value = true
    settleKey(false)
    return true
  }

  // `cwd`: the directory new sessions start in; ref-web's own is used when there is none.
  function start(url: string, cwd?: string, options: StartOptions = {}): void {
    observerDefault.value = false
    temporaryBackend.value = options.direct ? undefined : options.temporary
    address.value = options.direct ? { url, cwd, direct: true, token: options.token } : { url, cwd }
    const target = resolved.value

    if (!target.direct && !keys.hasKey()) {
      keys.required = true
      keyRequired.value = true
      return
    }

    const upstreamTarget: UpstreamTarget | undefined =
      !target.direct && target.upstreamUrl
        ? { mode: 'explicit', url: target.upstreamUrl, token: target.token }
        : undefined
    const onAuthenticated = (info: ServerInfo): void => {
      if (created !== connection) return
      serverInfo.value = info
      if (info.readonly) {
        observerDefault.value = true
        temporaryBackend.value = undefined
      }
      // The Web key is valid even if the upstream is unavailable or rejects hello.
      keyRequired.value = false
      settleKey(true)
    }

    const created = new RefConnection({
      connect: target.direct
        ? webSocketTransport(target.url)
        : channelTransport(webSocket(target.url), keys, undefined, upstreamTarget, onAuthenticated),
      client: CLIENT_NAME,
      cwd,
      // The bridge authenticates the explicit upstream during the WS upgrade, not in hello.
      token: target.direct ? options.token : undefined,
      notifyKinds: () => settings.notifyKinds,
      giveUp: giveUpWithoutKey,
    })
    connection = created
    api = new RefApi(created, { direct: target.direct })

    created.onState((next, why) => {
      if (created !== connection) return
      bridgeIssue.value = created.bridgeIssue
      state.value = next
      detail.value = why
      if (next !== 'open') return
      hello.value = created.hello
      serverInfo.value = created.transportInfo
      const isReconnect = opened
      opened = true
      if (isReconnect) reconnected.value++
      for (const listener of openListeners) listener(isReconnect)
    })
    created.onFrame((frame) => {
      if (created !== connection) return
      for (const listener of frameListeners) listener(frame)
    })
    created.onError((error) => {
      if (created !== connection) return
      if (error instanceof RefFrameError) notices.push('error', translate('connection.unrecognizedFrame'))
      else notices.pushError(error)
    })
    created.open()
  }

  function resetConnectionState(): void {
    deferredDefault.value = false
    const leavingReadonly = readonly.value
    settleKey(false)
    abortImageBindings()
    connection?.close()
    connection = undefined
    api = undefined
    opened = false
    reloadingCount = 0
    configSerial++
    config.value = undefined
    hello.value = undefined
    serverInfo.value = undefined
    observerDefault.value = false
    fatal.value = undefined
    state.value = 'connecting'
    detail.value = ''
    bridgeIssue.value = undefined
    for (const listener of beforeSwitchListeners) listener({ leavingReadonly })
  }

  function signOut(): void {
    if (backendSource.value === 'direct') return
    keys.clear()
    if (readonly.value || deferredDefault.value) savedBackend.value = readSavedBackend()
    temporaryBackend.value = undefined
    resetConnectionState()
    logoutImageSession()
    keyRequired.value = true
  }

  function switchBackend(action: SwitchBackendAction): void {
    if (readonly.value || address.value?.direct) return
    let target: BackendConfig | undefined
    if (action.mode === 'restoreDefault') {
      if (!temporaryBackend.value && !savedBackend.value && !deferredDefault.value) return
    } else {
      const checked = validateBackendUrl(action.url)
      if (!checked.ok) throw new Error(checked.errorKey)
      const token = action.token?.trim()
      target = token ? { url: checked.url, token } : { url: checked.url }
    }
    if (dialogs.current?.kind === 'config') {
      dialogs.requestClose('button')
      // A veto cancels this action, including its credentials. Never replay it.
      if (dialogs.current) return
    }
    if (action.mode === 'temporary') {
      if (deferredDefault.value) savedBackend.value = readSavedBackend()
      temporaryBackend.value = target
    } else {
      if (target) savedBackend.value = writeSavedBackend(target)
      else {
        clearSavedBackend()
        savedBackend.value = undefined
      }
      temporaryBackend.value = undefined
    }
    resetConnectionState()
    const addr = address.value
    if (!addr) return
    start(addr.url, addr.cwd, { temporary: temporaryBackend.value })
  }

  function syncDefault(next: BackendConfig | undefined): void {
    if (readonly.value) return
    const previous = savedBackend.value
    if (previous?.url === next?.url && previous?.token === next?.token) return
    const addr = address.value
    if (!addr || addr.direct || temporaryBackend.value || keyRequired.value) {
      savedBackend.value = next
      return
    }
    if (dialogs.current?.kind === 'config') {
      if (!deferredDefault.value) notices.push('warn', translate('config.editor.defaultChanged'))
      deferredDefault.value = true
      return
    }
    savedBackend.value = next
    resetConnectionState()
    start(addr.url, addr.cwd)
  }

  onScopeDispose(subscribeBackendStorage(syncDefault))
  // Watch the flag too: config can open and close in one tick. Let explicit switches reset it first.
  watch([deferredDefault, () => dialogs.current?.kind], ([pending, kind]) => {
    if (!pending || kind === 'config') return
    deferredDefault.value = false
    syncDefault(readSavedBackend())
  })

  // The key-entry page: signs in with the typed key. True when ref-web accepted it.
  function submitKey(key: string): Promise<boolean> {
    return new Promise((resolve) => {
      const addr = address.value
      if (!addr || addr.direct) return resolve(false)
      keys.setKey(key)
      settleKey(false)
      keyOutcome = resolve
      abortImageBindings()
      connection?.close()
      start(addr.url, addr.cwd, { temporary: temporaryBackend.value })
    })
  }

  function pushWarnings(warnings: readonly string[]): void {
    for (const warning of warnings) notices.push('warn', warning)
  }

  async function loadConfig(cwd?: string, options?: { silentWarnings?: boolean }): Promise<ServerConfigInfo> {
    const serial = ++configSerial
    const loaded = await getApi().getConfig(cwd)
    if (serial === configSerial) {
      config.value = loaded
      if (!options?.silentWarnings) pushWarnings(loaded.warnings)
    }
    return loaded
  }

  async function reloadConfig(cwd?: string): Promise<{ config: ServerConfigInfo; warnings: string[] }> {
    const serial = ++configSerial
    reloadingCount++
    try {
      const result = await getApi().reloadConfig(cwd)
      if (serial === configSerial) {
        config.value = result.config
        pushWarnings(result.warnings)
      }
      return result
    } finally {
      reloadingCount--
    }
  }

  // Classifies an incoming `config_changed` broadcast so local reloads never toast twice.
  function noteConfigChanged(): 'ignored' | 'external' {
    return reloadingCount > 0 ? 'ignored' : 'external'
  }

  async function getConfigFiles(file?: string, cwd?: string): Promise<ConfigFilesInfo> {
    const info = readFilesInfo(await getApi().getConfigFiles(file, cwd), file)
    if (info === 'stale') throw new RefError('Invalid configuration selection', 'config_stale')
    if (!info) throw new RefError('Invalid configuration snapshot')
    return info
  }

  function previewConfigReset(
    file: string,
    expectedRevision: string,
    content: string,
    releaseIds: string[],
    target: ResetTarget,
  ): Promise<ConfigResetPreview> {
    return getApi().previewConfigReset(file, expectedRevision, content, releaseIds, target)
  }

  async function configFileResult(
    result: Promise<ConfigFilesInfo>,
    save?: { file: string; content: string; revision?: string },
  ): Promise<ConfigFilesInfo> {
    const source = api
    const session = hello.value
    const info = await result
    if (save && !saveRow(info, save.file, save.content, save.revision)) {
      throw new RefError('Unconfirmed save', 'config_commit_unknown')
    }
    if (save && (hello.value !== session || state.value !== 'open')) return info
    // The editor presents a safe subscription warning; don't toast arbitrary server text.
    if (api === source && !info.files.some((entry) => entry.subscription)) pushWarnings(info.warnings)
    return info
  }

  async function saveConfigFile(
    file: string,
    content: string,
    cwd?: string,
    expectedRevision?: string,
    releaseIds?: string[],
  ): Promise<ConfigFilesInfo> {
    return configFileResult(getApi().saveConfigFile(file, content, cwd, expectedRevision, releaseIds), {
      file,
      content,
      revision: expectedRevision,
    })
  }

  async function createConfigFile(
    options: {
      label?: string
      cloneCurrent?: boolean
      content?: string
      file?: string
      subscription?: ConfigSubscriptionInput
      cwd?: string
    } = {},
  ): Promise<ConfigFilesInfo> {
    return configFileResult(getApi().createConfigFile(options))
  }

  async function selectConfigFile(file: string, cwd?: string): Promise<ConfigFilesInfo> {
    return configFileResult(getApi().selectConfigFile(file, cwd))
  }

  async function deleteConfigFile(
    file: string,
    cwd?: string,
    expectedRevision?: string,
  ): Promise<ConfigFilesInfo> {
    return configFileResult(getApi().deleteConfigFile(file, cwd, expectedRevision))
  }

  async function setConfigSubscription(
    file: string,
    subscription: ConfigSubscriptionInput | null,
    cwd?: string,
    expectedRevision?: string,
  ): Promise<ConfigFilesInfo> {
    return configFileResult(getApi().setConfigSubscription(file, subscription, cwd, expectedRevision))
  }

  async function refreshConfigSubscription(file: string, cwd?: string): Promise<ConfigFilesInfo> {
    return configFileResult(getApi().refreshConfigSubscription(file, cwd))
  }

  function listBinaries(query: string, limit?: number): Promise<string[]> {
    return getApi().listBinaries(query, limit)
  }

  function getApi(): RefApi {
    if (!api) throw new Error('the connection has not been started')
    return api
  }

  // Stops the backend; the answer may never arrive, as the connection ends with it.
  function shutdownServer(): Promise<void> {
    return getApi().shutdown()
  }

  function onFrame(listener: (frame: EventFrame) => void): () => void {
    frameListeners.add(listener)
    return () => {
      frameListeners.delete(listener)
    }
  }

  // Called each time the connection opens, with true when it is a reconnect.
  function onOpen(listener: (isReconnect: boolean) => void): () => void {
    openListeners.add(listener)
    return () => {
      openListeners.delete(listener)
    }
  }

  function onBeforeSwitch(listener: (context: BeforeSwitchContext) => void): () => void {
    beforeSwitchListeners.add(listener)
    return () => {
      beforeSwitchListeners.delete(listener)
    }
  }

  function stop(): void {
    abortImageBindings()
    connection?.close()
  }

  return {
    state,
    detail,
    bridgeIssue,
    hello,
    serverInfo,
    protocol,
    readonly,
    config,
    backendTooOld,
    reconnected,
    backendSource,
    temporaryBackend,
    savedBackend,
    activeBackendUrl,
    activeBackendToken,
    maskedBackendToken,
    fatal,
    keyRequired,
    start,
    signOut,
    switchBackend,
    submitKey,
    stop,
    loadConfig,
    reloadConfig,
    noteConfigChanged,
    getConfigFiles,
    previewConfigReset,
    saveConfigFile,
    createConfigFile,
    selectConfigFile,
    deleteConfigFile,
    setConfigSubscription,
    refreshConfigSubscription,
    listBinaries,
    getApi,
    shutdownServer,
    onFrame,
    onOpen,
    onBeforeSwitch,
  }
})
