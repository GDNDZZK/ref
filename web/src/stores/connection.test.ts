// The way to a signed-in connection through ref-web's channel, with a fake ref-web in place of
// the WebSocket: no key, a wrong key (4401, no retrying), the right key, and a reload.

import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import { snapshot, userMessage } from '../model/testMessages.ts'
import {
  KIND_BINARY,
  KIND_TEXT,
  Opener,
  Sealer,
  authMac,
  channelKeys,
  fromHex,
  utf8,
} from '../net/channelCrypto.ts'
import { BACKEND_STORAGE_KEY } from '../net/backend.ts'
import { CLOSE_KEY_REJECTED } from '../net/channel.ts'
import { KeyStore, STORAGE_KEY, keys } from '../net/keystore.ts'
import { PROTOCOL_VERSION } from '../proto/generated'
import fixture from '../../../crates/web/fixtures/channel.json'
import { useConnectionStore } from './connection.ts'
import { useDialogsStore } from './dialogs.ts'
import { useNoticesStore } from './notices.ts'
import { useWorkspaceStore } from './workspace.ts'

const hex = (text: string, length: number): Uint8Array => fromHex(text, length)!
const ROOT = hex(fixture.root, 32)
const SN = hex(fixture.sn, 16)
const CWD = '/srv/work'
const DERIVE_TIMEOUT_MS = 15_000

// ref-web as the page sees it, keyed with the fixture's key and salt.
class FakeRefWeb {
  static opened: FakeRefWeb[] = []
  static readonlyInfo = false
  static readonlyHello = false
  static failUpstream = false
  static rejectHello = false
  static deferInfo = false
  static bridgeClose?: number
  readonly url: string
  authAttempts = 0
  control?: Record<string, unknown>
  hello?: Record<string, unknown>
  resumeInfo?: () => void
  binaryType = 'blob'
  onopen: (() => void) | null = null
  onmessage: ((event: { data: unknown }) => void) | null = null
  onclose: ((event: { code: number; reason: string }) => void) | null = null
  private sealer: Sealer | undefined
  private opener: Opener | undefined

  constructor(url: string) {
    this.url = url
    FakeRefWeb.opened.push(this)
    setTimeout(() => {
      this.onopen?.()
      const hello = { t: 'hello', v: 1, salt: fixture.salt, sn: fixture.sn }
      this.onmessage?.({ data: JSON.stringify(hello) })
    })
  }

  send(data: string | Uint8Array): void {
    if (typeof data === 'string') {
      const frame = JSON.parse(data) as Record<string, unknown>
      if (frame.op === 'hello') {
        this.hello = frame // unsealed development connection
        return
      }
      this.authAttempts++
      return this.auth(data)
    }
    const opened = this.opener!.open(data)
    const request = JSON.parse(new TextDecoder().decode(opened.plaintext)) as Record<string, unknown>
    if (opened.kind === KIND_BINARY) {
      this.control = request
      const code = FakeRefWeb.bridgeClose
      if (code !== undefined) {
        setTimeout(() => this.onclose?.({ code, reason: 'hidden' }))
        return
      }
      const reply = FakeRefWeb.failUpstream
        ? { op: 'upstream_error', error: 'upstream unavailable' }
        : { op: 'upstream_ready', cwd: CWD }
      this.sendSealed(reply, KIND_BINARY)
      return
    }
    if (request.op === 'hello') {
      this.hello = request
      if (FakeRefWeb.rejectHello) {
        this.sendSealed({ kind: 'response', id: request.id, ok: false, error: 'invalid token' })
        return
      }
    }
    const result = {
      server_version: '0.2.1',
      protocol: PROTOCOL_VERSION,
      cwd: CWD,
      readonly: FakeRefWeb.readonlyHello,
    }
    this.sendSealed({ kind: 'response', id: request.id, ok: true, result })
  }

  close(): void {}

  private auth(text: string): void {
    const { cn, mac } = JSON.parse(text) as { cn: string; mac: string }
    const cnBytes = hex(cn, 16)
    const expected = Array.from(authMac(ROOT, SN, cnBytes), (b) => b.toString(16).padStart(2, '0')).join('')
    if (mac !== expected) {
      setTimeout(() => this.onclose?.({ code: 4401, reason: 'key rejected' }))
      return
    }
    const { toServer, toPage } = channelKeys(ROOT, SN, cnBytes)
    this.sealer = new Sealer(toPage)
    this.opener = new Opener(toServer)
    const infoPayload: Record<string, unknown> = {
      version: '0.2.1',
      cwd: CWD,
      mock: false,
      channel_control: true,
    }
    if (FakeRefWeb.readonlyInfo) infoPayload.readonly = true
    if (FakeRefWeb.deferInfo) this.resumeInfo = () => this.sendSealed(infoPayload)
    else this.sendSealed(infoPayload)
  }

  private sendSealed(value: unknown, kind: typeof KIND_TEXT | typeof KIND_BINARY = KIND_TEXT): void {
    const wire = this.sealer!.seal(kind, utf8(JSON.stringify(value)))
    setTimeout(() =>
      this.onmessage?.({ data: wire.buffer.slice(wire.byteOffset, wire.byteOffset + wire.length) }),
    )
  }
}

async function until(condition: () => boolean): Promise<void> {
  await vi.waitFor(() => expect(condition()).toBe(true), { timeout: DERIVE_TIMEOUT_MS })
}

beforeEach(() => {
  setActivePinia(createPinia())
  FakeRefWeb.opened = []
  FakeRefWeb.readonlyInfo = false
  FakeRefWeb.readonlyHello = false
  FakeRefWeb.failUpstream = false
  FakeRefWeb.rejectHello = false
  FakeRefWeb.deferInfo = false
  FakeRefWeb.bridgeClose = undefined
  vi.stubGlobal('WebSocket', FakeRefWeb)
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ status: 204 }))
  localStorage.clear()
  keys.rejected()
  keys.required = false
})

afterEach(() => {
  const connection = useConnectionStore()
  connection.stop()
  connection.$dispose()
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.unstubAllEnvs()
})

function withStoredKey() {
  localStorage.setItem(STORAGE_KEY, JSON.stringify({ salt: fixture.salt, root: fixture.root }))
  return useConnectionStore()
}

describe('connection store through ref-web', () => {
  it('without a key it asks for one and does not connect', () => {
    const connection = useConnectionStore()
    connection.start('ws://ref-web/ws')
    expect(connection.keyRequired).toBe(true)
    expect(FakeRefWeb.opened).toHaveLength(0)
  })

  it(
    'a wrong key is refused once, without retrying; the right one opens and is stored',
    async () => {
      const connection = useConnectionStore()
      const temporary = { url: 'wss://upstream/ws', token: 'only-upstream' }
      connection.start('ws://ref-web/ws', undefined, { temporary })
      expect(FakeRefWeb.opened).toHaveLength(0)

      expect(await connection.submitKey('a wrong key of some length')).toBe(false)
      expect(connection.keyRequired).toBe(true)
      expect(FakeRefWeb.opened[0]!.control).toBeUndefined()
      expect(connection.serverInfo).toBeUndefined()
      expect(FakeRefWeb.opened[0]!.hello).toBeUndefined()
      expect(localStorage.getItem(STORAGE_KEY)).toBeNull()
      const attempts = FakeRefWeb.opened.length
      await new Promise((resolve) => setTimeout(resolve, 1500)) // past the first retry delay
      expect(FakeRefWeb.opened.length).toBe(attempts)

      expect(await connection.submitKey(fixture.key)).toBe(true)
      expect(connection.keyRequired).toBe(false)
      await until(() => connection.state === 'open')
      expect(connection.hello?.cwd).toBe(CWD)
      const socket = FakeRefWeb.opened.at(-1)!
      expect(socket.url).toBe('ws://ref-web/ws')
      expect(socket.control).toEqual({ op: 'connect_upstream', mode: 'explicit', ...temporary })
      expect(socket.hello).toMatchObject({ token: null })
      expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBeNull()
      expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toEqual({
        salt: fixture.salt,
        root: fixture.root,
      })
    },
    DERIVE_TIMEOUT_MS * 2,
  )

  it(
    'accepts the key only on frame 0 and allows switching away from an unavailable upstream',
    async () => {
      FakeRefWeb.deferInfo = true
      FakeRefWeb.failUpstream = true
      const connection = useConnectionStore()
      const onOpen = vi.fn()
      connection.onOpen(onOpen)
      const temporary = { url: 'ws://offline/ws', token: 'upstream' }
      connection.start('ws://ref-web/ws', undefined, { temporary })
      const accepted = vi.fn()
      void connection.submitKey(fixture.key).then(accepted)
      const socket = FakeRefWeb.opened[0]!
      await until(() => !!socket.resumeInfo)
      expect(accepted).not.toHaveBeenCalled()
      expect(connection.keyRequired).toBe(true)
      expect(connection.serverInfo).toBeUndefined()
      expect(socket.control).toBeUndefined()

      socket.resumeInfo!()
      await until(() => connection.detail.includes('upstream unavailable'))
      expect(accepted).toHaveBeenCalledExactlyOnceWith(true)
      expect(connection.keyRequired).toBe(false)
      expect(connection.serverInfo?.channel_control).toBe(true)
      expect(connection.readonly).toBe(false)
      expect(connection.state).toBe('connecting')
      expect(connection.hello).toBeUndefined()
      expect(onOpen).not.toHaveBeenCalled()

      FakeRefWeb.deferInfo = false
      FakeRefWeb.failUpstream = false
      connection.switchBackend({ mode: 'restoreDefault' })
      await until(() => connection.state === 'open')
      expect(FakeRefWeb.opened.at(-1)?.control).toEqual({ op: 'connect_upstream', mode: 'auto' })
      expect(onOpen).toHaveBeenCalledExactlyOnceWith(false)
      expect(connection.reconnected).toBe(0)
      expect(accepted).toHaveBeenCalledOnce()
    },
    DERIVE_TIMEOUT_MS,
  )

  it(
    'keeps Web login separate from a rejected upstream hello and allows sign-out',
    async () => {
      FakeRefWeb.rejectHello = true
      const connection = useConnectionStore()
      const onOpen = vi.fn()
      connection.onOpen(onOpen)
      const temporary = { url: 'ws://upstream/ws', token: 'wrong-token' }
      connection.start('ws://ref-web/ws', undefined, { temporary })
      expect(await connection.submitKey(fixture.key)).toBe(true)
      await until(() => connection.state === 'closed')
      expect(connection.detail).toBe('invalid token')
      expect(connection.keyRequired).toBe(false)
      expect(connection.hello).toBeUndefined()
      expect(onOpen).not.toHaveBeenCalled()
      const socket = FakeRefWeb.opened[0]!
      expect(socket.control).toEqual({ op: 'connect_upstream', mode: 'explicit', ...temporary })
      expect(socket.hello).toMatchObject({ token: null })
      connection.signOut()
      expect(connection.keyRequired).toBe(true)
      expect(connection.serverInfo).toBeUndefined()
      expect(keys.hasKey()).toBe(false)
    },
    DERIVE_TIMEOUT_MS,
  )

  it(
    'signs in an observer without exposing a temporary target or permitting switches on failure',
    async () => {
      FakeRefWeb.readonlyInfo = true
      FakeRefWeb.failUpstream = true
      const connection = useConnectionStore()
      const temporary = { url: 'ws://other/ws', token: 'private' }
      connection.start('ws://ref-web/ws', undefined, { temporary })
      expect(await connection.submitKey(fixture.key)).toBe(true)
      expect(connection.keyRequired).toBe(false)
      expect(connection.readonly).toBe(true)
      expect(connection.temporaryBackend).toBeUndefined()
      expect(connection.activeBackendToken).toBeUndefined()
      expect(FakeRefWeb.opened[0]!.control).toEqual({ op: 'connect_upstream', mode: 'cli_default' })
      await until(() => connection.detail.includes('upstream unavailable'))
      connection.switchBackend({ mode: 'temporary', ...temporary })
      expect(connection.backendSource).toBe('auto')
      expect(connection.state).toBe('connecting')
      connection.signOut()
      expect(connection.keyRequired).toBe(true)
      expect(connection.readonly).toBe(false)
    },
    DERIVE_TIMEOUT_MS,
  )

  it(
    'cancels pending logins on resubmission and sign-out, ignoring late frame 0',
    async () => {
      FakeRefWeb.deferInfo = true
      FakeRefWeb.readonlyInfo = true
      const connection = useConnectionStore()
      connection.start('ws://ref-web/ws')
      const first = connection.submitKey(fixture.key)
      const old = FakeRefWeb.opened[0]!
      await until(() => !!old.resumeInfo)

      FakeRefWeb.readonlyInfo = false
      const second = connection.submitKey(fixture.key)
      expect(await first).toBe(false)
      const current = FakeRefWeb.opened[1]!
      await until(() => !!current.resumeInfo)
      old.resumeInfo!()
      await new Promise((resolve) => setTimeout(resolve, 0))
      expect(connection.keyRequired).toBe(true)
      expect(connection.serverInfo).toBeUndefined()
      expect(old.control).toBeUndefined()

      connection.signOut()
      expect(await second).toBe(false)
      current.resumeInfo!()
      await new Promise((resolve) => setTimeout(resolve, 0))
      expect(connection.keyRequired).toBe(true)
      expect(connection.serverInfo).toBeUndefined()
      expect(current.control).toBeUndefined()
    },
    DERIVE_TIMEOUT_MS * 2,
  )

  it.each(['startup', 'submit'] as const)('signOut wins during derive #%#', async (scenario) => {
    vi.useFakeTimers()
    let resume!: () => void
    const gate = new Promise<void>((resolve) => {
      resume = resolve
    })
    let attempts = 0
    const store = new KeyStore(localStorage, async (key) => {
      attempts++
      if (attempts === 1) await gate
      return key === fixture.key ? ROOT : new Uint8Array(ROOT.length)
    })
    const connection = useConnectionStore()
    const required = Object.getOwnPropertyDescriptor(keys, 'required')!
    try {
      Object.defineProperty(keys, 'required', {
        get: () => store.required,
        set: (value: boolean) => {
          store.required = value
        },
      })
      vi.spyOn(keys, 'setKey').mockImplementation(store.setKey.bind(store))
      vi.spyOn(keys, 'hasKey').mockImplementation(store.hasKey.bind(store))
      vi.spyOn(keys, 'rootFor').mockImplementation(store.rootFor.bind(store))
      vi.spyOn(keys, 'clear').mockImplementation(store.clear.bind(store))
      vi.spyOn(keys, 'rejected').mockImplementation(store.rejected.bind(store))

      const opened = vi.fn()
      connection.onOpen(opened)
      const first = vi.fn()
      if (scenario === 'startup') keys.setKey(fixture.key)
      connection.start('ws://ref-web/ws')
      if (scenario === 'submit') void connection.submitKey('previous').then(first)
      await vi.advanceTimersByTimeAsync(1)
      expect(attempts).toBe(1)
      expect(first).not.toHaveBeenCalled()
      const old = FakeRefWeb.opened[0]!
      connection.signOut()
      await vi.advanceTimersByTimeAsync(1)
      if (scenario === 'submit') expect(first).toHaveBeenCalledExactlyOnceWith(false)

      resume()
      await vi.advanceTimersByTimeAsync(60_000)
      expect(FakeRefWeb.opened.length).toBe(1)
      expect(old.authAttempts).toBe(0)
      expect(old.control === undefined).toBe(true)
      expect(old.hello === undefined).toBe(true)
      expect(opened).not.toHaveBeenCalled()
      expect(connection.keyRequired).toBe(true)
      expect(connection.serverInfo === undefined).toBe(true)
      expect(connection.hello === undefined).toBe(true)
      expect(keys.required).toBe(true)
      expect(keys.hasKey()).toBe(false)
      expect(new KeyStore(localStorage).hasKey()).toBe(false)

      const next = vi.fn()
      void connection.submitKey(fixture.key).then(next)
      await vi.advanceTimersByTimeAsync(100)
      expect(attempts).toBe(2)
      expect(FakeRefWeb.opened.length).toBe(2)
      expect(FakeRefWeb.opened[1]!.authAttempts).toBe(1)
      expect(next).toHaveBeenCalledExactlyOnceWith(true)
      expect(connection.keyRequired).toBe(false)
      expect(connection.state).toBe('open')
      expect(opened).toHaveBeenCalledExactlyOnceWith(false)
      expect(first).toHaveBeenCalledTimes(scenario === 'submit' ? 1 : 0)
    } finally {
      connection.stop()
      resume()
      vi.restoreAllMocks()
      Object.defineProperty(keys, 'required', required)
      store.clear()
    }
  })

  it('retries a 4401 after frame 0 without forgetting the Web key', async () => {
    vi.useFakeTimers()
    FakeRefWeb.bridgeClose = CLOSE_KEY_REJECTED
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws')
    await vi.advanceTimersByTimeAsync(100)
    expect(FakeRefWeb.opened.length).toBe(1)
    expect(FakeRefWeb.opened[0]!.control !== undefined).toBe(true)
    expect(FakeRefWeb.opened[0]!.hello === undefined).toBe(true)
    expect(connection.detail.includes('hidden')).toBe(false)
    expect(connection.bridgeIssue).toBeUndefined()
    expect(connection.keyRequired).toBe(false)
    expect(keys.hasKey()).toBe(true)

    FakeRefWeb.bridgeClose = undefined
    await vi.advanceTimersByTimeAsync(500)
    expect(FakeRefWeb.opened.length).toBe(2)
    expect(FakeRefWeb.opened[1]!.authAttempts).toBe(1)
    expect(connection.state).toBe('open')
  })

  it(
    'accepts the key once on a full bridge, then retries the original target',
    async () => {
      FakeRefWeb.deferInfo = true
      FakeRefWeb.bridgeClose = 4429
      const temporary = { url: 'ws://temp/ws', token: 'only-upstream' }
      const connection = useConnectionStore()
      connection.start('ws://ref-web/ws', undefined, { temporary })
      const accepted = vi.fn()
      void connection.submitKey(fixture.key).then(accepted)
      const first = FakeRefWeb.opened[0]!
      await until(() => !!first.resumeInfo)
      expect(accepted).not.toHaveBeenCalled()
      vi.useFakeTimers()
      first.resumeInfo!()
      await vi.advanceTimersByTimeAsync(4999)
      expect(FakeRefWeb.opened).toHaveLength(1)
      expect(connection.bridgeIssue).toBe('busy')
      expect(connection.keyRequired).toBe(false)
      expect(keys.hasKey()).toBe(true)
      expect(connection.state).toBe('connecting')
      expect(connection.detail).not.toContain('hidden')
      expect(connection.hello).toBeUndefined()
      expect(accepted).toHaveBeenCalledExactlyOnceWith(true)
      FakeRefWeb.bridgeClose = undefined
      FakeRefWeb.deferInfo = false
      await vi.advanceTimersByTimeAsync(100)
      expect(connection.state).toBe('open')
      expect(FakeRefWeb.opened).toHaveLength(2)
      const target = { op: 'connect_upstream', mode: 'explicit', ...temporary }
      expect(first.control).toEqual(target)
      expect(first.hello).toBeUndefined()
      expect(FakeRefWeb.opened[1]!.control).toEqual(target)
      expect(connection.bridgeIssue).toBeUndefined()
      expect(accepted).toHaveBeenCalledOnce()
    },
    DERIVE_TIMEOUT_MS,
  )

  it('never sends a temporary token for a busy observer and cancels backoff on logout', async () => {
    vi.useFakeTimers()
    FakeRefWeb.bridgeClose = 4429
    FakeRefWeb.readonlyInfo = true
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws', undefined, { temporary: { url: 'ws://temp/ws', token: 'private' } })
    await vi.advanceTimersByTimeAsync(4999)
    expect(FakeRefWeb.opened).toHaveLength(1)
    expect(FakeRefWeb.opened[0]!.control).toEqual({ op: 'connect_upstream', mode: 'cli_default' })
    expect(connection.temporaryBackend).toBeUndefined()
    expect(connection.bridgeIssue).toBe('busy')
    connection.signOut()
    await vi.advanceTimersByTimeAsync(60_000)
    expect(FakeRefWeb.opened).toHaveLength(1)
    expect(connection.bridgeIssue).toBeUndefined()
  })

  it('stops before hello on a bridge limit, retaining the key until a manual switch', async () => {
    vi.useFakeTimers()
    FakeRefWeb.bridgeClose = 4413
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(connection.state).toBe('closed')
    expect(connection.bridgeIssue).toBe('limit')
    expect(connection.keyRequired).toBe(false)
    expect(keys.hasKey()).toBe(true)
    expect(FakeRefWeb.opened).toHaveLength(1)
    expect(FakeRefWeb.opened[0]!.hello).toBeUndefined()
    FakeRefWeb.bridgeClose = undefined
    connection.switchBackend({ mode: 'temporary', url: 'ws://other/ws' })
    await vi.advanceTimersByTimeAsync(100)
    expect(connection.bridgeIssue).toBeUndefined()
    expect(connection.state).toBe('open')
  })

  it('suspends visible images immediately on a live bridge limit', async () => {
    createAppI18n(['en'])
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    const chat = useWorkspaceStore().chat('ses_1')
    const id = 'u1:1:0'
    const prompt = userMessage('u1', 'image')
    prompt.parts.push({ type: 'image', name: null, mime: 'image/png', data: '', id, size: 12 })
    const api = connection.getApi()
    vi.spyOn(api, 'attach').mockResolvedValue(snapshot([prompt]))
    vi.spyOn(api, 'getImage').mockResolvedValue({
      url: `${location.origin}/api/image/v1/${'b'.repeat(64)}`,
      size: 12,
      mime: 'image/png',
    })
    await chat.attach(true)
    await chat.imageUrl(id)
    expect(chat.storedUrl(id)).toBeDefined()
    FakeRefWeb.opened[0]!.onclose?.({ code: 4413, reason: 'hidden' })
    expect(connection.bridgeIssue).toBe('limit')
    expect(chat.storedUrl(id)).toBeUndefined()
    expect(chat.storedImagesEnabled).toBe(false)
    chat.dispose()
  })

  it('does not apply bridge policy to direct development sockets', async () => {
    vi.useFakeTimers()
    const connection = useConnectionStore()
    connection.start('ws://direct/ws', '/work', { direct: true })
    FakeRefWeb.opened[0]!.onclose?.({ code: 4413, reason: 'direct' })
    await vi.advanceTimersByTimeAsync(500)
    expect(FakeRefWeb.opened).toHaveLength(2)
    expect(connection.bridgeIssue).toBeUndefined()
  })

  it('decodes raw get_image replies over direct development connections', async () => {
    const revoke = vi.spyOn(URL, 'revokeObjectURL')
    const connection = useConnectionStore()
    connection.start('ws://direct-image/ws', '/work', { direct: true })
    await until(() => FakeRefWeb.opened.at(-1)?.hello !== undefined)
    const socket = FakeRefWeb.opened.at(-1)!
    socket.onmessage?.({
      data: JSON.stringify({
        kind: 'response',
        id: socket.hello!.id,
        ok: true,
        result: { server_version: '0.2.1', protocol: PROTOCOL_VERSION, cwd: CWD },
      }),
    })
    await until(() => connection.state === 'open')

    const sent: Record<string, unknown>[] = []
    vi.spyOn(socket, 'send').mockImplementation((data) => {
      const frame = JSON.parse(String(data)) as Record<string, unknown>
      sent.push(frame)
      if (frame.op === 'get_image') {
        socket.onmessage?.({
          data: JSON.stringify({
            kind: 'response',
            id: frame.id,
            ok: true,
            result: { image: { mime: 'image/png', data: 'iVBORw0KGgo=' } },
          }),
        })
      }
    })

    const link = await connection.getApi().getImage('ses_1', 'u:1:0')
    expect(sent).toEqual([
      expect.objectContaining({ op: 'get_image', session_id: 'ses_1', image_id: 'u:1:0' }),
    ])
    expect(sent[0]).not.toHaveProperty('web_retry')
    expect(link.url.startsWith('blob:')).toBe(true)
    expect(link.mime).toBe('image/png')
    expect(link.size).toBe(8)
    link.revoke?.()
    expect(revoke).toHaveBeenCalledWith(link.url)
    revoke.mockRestore()
  })

  it('signs in from the stored root alone', async () => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ salt: fixture.salt, root: fixture.root }))
    const connection = useConnectionStore()
    connection.start('ws://ref-web/ws')
    expect(connection.keyRequired).toBe(false)
    await until(() => connection.state === 'open')
  })

  it('hot-switches backend temporarily, saves default, and restores local default', async () => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ salt: fixture.salt, root: fixture.root }))
    const connection = useConnectionStore()
    const beforeSwitch = vi.fn()
    connection.onBeforeSwitch(beforeSwitch)
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    expect(connection.backendSource).toBe('auto')
    expect(connection.activeBackendUrl).toBe('')

    connection.switchBackend({ mode: 'temporary', url: 'ws://temp-host:9000/ws', token: 'secret-99' })
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(connection.backendSource).toBe('temporary')
    expect(connection.activeBackendUrl).toBe('ws://temp-host:9000/ws')
    expect(connection.maskedBackendToken).toBe('••••t-99')
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBeNull()
    await until(() => connection.state === 'open')

    connection.switchBackend({ mode: 'saveDefault', url: 'wss://saved-host:9443/ws', token: 'tok-saved' })
    expect(connection.backendSource).toBe('saved')
    expect(connection.activeBackendUrl).toBe('wss://saved-host:9443/ws')
    expect(JSON.parse(localStorage.getItem(BACKEND_STORAGE_KEY)!)).toEqual({
      url: 'wss://saved-host:9443/ws',
      token: 'tok-saved',
    })
    await until(() => connection.state === 'open')

    connection.switchBackend({ mode: 'restoreDefault' })
    expect(connection.backendSource).toBe('auto')
    expect(connection.activeBackendUrl).toBe('')
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBeNull()
    await until(() => connection.state === 'open')
  })

  it('keeps activeBackendUrl reactive and enforces direct > temporary > saved > auto precedence', async () => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ salt: fixture.salt, root: fixture.root }))
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify({ url: 'ws://saved/ws', token: 'tok' }))
    const connection = useConnectionStore()
    expect(connection.backendSource).toBe('saved')
    expect(connection.activeBackendUrl).toBe('ws://saved/ws')

    connection.start('ws://ref-web/ws')
    expect(connection.backendSource).toBe('saved')
    expect(connection.activeBackendUrl).toBe('ws://saved/ws')
    await until(() => connection.state === 'open')

    connection.start('ws://direct-cli/ws', '/work', { direct: true, token: 'direct-tok' })
    expect(connection.backendSource).toBe('direct')
    expect(connection.activeBackendUrl).toBe('ws://direct-cli/ws')
    await until(() => FakeRefWeb.opened.at(-1)?.hello?.token === 'direct-tok')
  })

  it('syncs cross-tab storage updates when next is defined', async () => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ salt: fixture.salt, root: fixture.root }))
    const connection = useConnectionStore()
    const beforeSwitch = vi.fn()
    connection.onBeforeSwitch(beforeSwitch)
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    expect(connection.backendSource).toBe('auto')
    expect(connection.activeBackendUrl).toBe('')
    const nextPayload = JSON.stringify({ url: 'ws://other-tab:9000/ws', token: 'tab-tok' })
    localStorage.setItem(BACKEND_STORAGE_KEY, nextPayload)
    window.dispatchEvent(new StorageEvent('storage', { key: BACKEND_STORAGE_KEY, newValue: nextPayload }))
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(connection.backendSource).toBe('saved')
    expect(connection.activeBackendUrl).toBe('ws://other-tab:9000/ws')
    await until(() => connection.state === 'open')
    expect(FakeRefWeb.opened.at(-1)?.control).toEqual({
      op: 'connect_upstream',
      mode: 'explicit',
      url: 'ws://other-tab:9000/ws',
      token: 'tab-tok',
    })
    expect(FakeRefWeb.opened.at(-1)?.hello).toMatchObject({ token: null })
  })

  it('defers cross-tab default changes until config closes and then reads the latest pair', async () => {
    createAppI18n(['en'])
    const saved = { url: 'wss://old/ws', token: 'old' }
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify(saved))
    const connection = withStoredKey()
    const dialogs = useDialogsStore()
    const guard = vi.fn(() => false)
    const beforeSwitch = vi.fn()
    connection.onBeforeSwitch(beforeSwitch)
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    const hello = connection.hello
    expect(hello).toBeDefined()
    dialogs.open({ kind: 'config' })
    dialogs.setCloseGuard(guard)
    connection.switchBackend({ mode: 'restoreDefault' })
    connection.switchBackend({ mode: 'saveDefault', url: 'ws://veto/ws', token: 'cancel' })
    expect(guard).toHaveBeenCalledTimes(2)
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBe(JSON.stringify(saved))
    const newValue = JSON.stringify({ url: 'wss://other/ws', token: 'sentinel' })
    localStorage.setItem(BACKEND_STORAGE_KEY, newValue)
    window.dispatchEvent(new StorageEvent('storage', { key: BACKEND_STORAGE_KEY, newValue }))
    expect(guard).toHaveBeenCalledTimes(2)
    expect(connection.hello).toBe(hello)
    expect(connection.savedBackend).toEqual(saved)
    expect(connection.activeBackendToken).toBe('old')
    expect(beforeSwitch).not.toHaveBeenCalled()
    expect(FakeRefWeb.opened).toHaveLength(1)
    const warning = useNoticesStore().notices.at(-1)?.text
    expect(warning).toContain('another tab')
    expect(warning).not.toContain('sentinel')
    const latest = { url: 'wss://latest/ws', token: 'latest' }
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify(latest))
    dialogs.close()
    await nextTick()
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(FakeRefWeb.opened).toHaveLength(2)
    await until(() => connection.state === 'open' && connection.hello !== hello)
    expect(connection.hello).toBeDefined()
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(FakeRefWeb.opened).toHaveLength(2)
    expect(FakeRefWeb.opened[1]!.control).toEqual({ op: 'connect_upstream', mode: 'explicit', ...latest })
  })

  it('coalesces cross-tab changes across ticks until the last config closes', async () => {
    createAppI18n(['en'])
    const saved = { url: 'wss://old/ws', token: 'old' }
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify(saved))
    const connection = withStoredKey()
    const dialogs = useDialogsStore()
    const guard = vi.fn(() => false)
    const beforeSwitch = vi.fn()
    connection.onBeforeSwitch(beforeSwitch)
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    const hello = connection.hello
    expect(hello).toBeDefined()
    dialogs.open({ kind: 'config' })
    dialogs.setCloseGuard(guard)
    await nextTick()

    for (const change of [
      { url: 'wss://first/ws', token: 'first' },
      { url: 'wss://second/ws', token: 'second' },
    ]) {
      const newValue = JSON.stringify(change)
      localStorage.setItem(BACKEND_STORAGE_KEY, newValue)
      window.dispatchEvent(new StorageEvent('storage', { key: BACKEND_STORAGE_KEY, newValue }))
      await nextTick()
    }
    expect(useNoticesStore().notices).toMatchObject([{ level: 'warn', repeats: 0 }])
    expect(guard).not.toHaveBeenCalled()
    expect(connection.savedBackend).toEqual(saved)
    expect(connection.hello).toBe(hello)
    expect(beforeSwitch).not.toHaveBeenCalled()
    expect(FakeRefWeb.opened).toHaveLength(1)

    dialogs.close()
    dialogs.open({ kind: 'config' })
    dialogs.setCloseGuard(guard)
    await nextTick()
    expect(guard).not.toHaveBeenCalled()
    expect(connection.hello).toBe(hello)
    expect(beforeSwitch).not.toHaveBeenCalled()
    expect(FakeRefWeb.opened).toHaveLength(1)

    const latest = { url: 'wss://latest/ws' }
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify(latest))
    dialogs.close()
    await nextTick()
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(FakeRefWeb.opened).toHaveLength(2)
    await until(() => connection.state === 'open' && connection.hello !== hello)
    expect(connection.hello).toBeDefined()
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(FakeRefWeb.opened).toHaveLength(2)
    expect(connection.savedBackend).toEqual(latest)
    expect(connection.activeBackendToken).toBeUndefined()
    expect(FakeRefWeb.opened[1]!.control).toEqual({ op: 'connect_upstream', mode: 'explicit', ...latest })
  })

  it('does not replay a deferred default during an accepted explicit switch', async () => {
    createAppI18n(['en'])
    const saved = { url: 'wss://old/ws', token: 'old' }
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify(saved))
    const connection = withStoredKey()
    const dialogs = useDialogsStore()
    const guard = vi.fn(() => true)
    const beforeSwitch = vi.fn()
    connection.onBeforeSwitch(beforeSwitch)
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    const hello = connection.hello
    expect(hello).toBeDefined()
    dialogs.open({ kind: 'config' })
    dialogs.setCloseGuard(guard)
    const newValue = JSON.stringify({ url: 'wss://other/ws', token: 'other' })
    localStorage.setItem(BACKEND_STORAGE_KEY, newValue)
    window.dispatchEvent(new StorageEvent('storage', { key: BACKEND_STORAGE_KEY, newValue }))
    await nextTick()
    expect(guard).not.toHaveBeenCalled()
    expect(connection.savedBackend).toEqual(saved)
    expect(connection.hello).toBe(hello)
    expect(beforeSwitch).not.toHaveBeenCalled()
    expect(FakeRefWeb.opened).toHaveLength(1)

    const latest = { url: 'wss://latest/ws', token: 'latest' }
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify(latest))
    const temporary = { url: 'wss://temp/ws', token: 'temporary' }
    connection.switchBackend({ mode: 'temporary', ...temporary })
    await nextTick()
    expect(guard).toHaveBeenCalledOnce()
    expect(dialogs.current).toBeUndefined()
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(FakeRefWeb.opened).toHaveLength(2)
    await until(() => connection.state === 'open' && connection.hello !== hello)
    expect(connection.hello).toBeDefined()
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(FakeRefWeb.opened).toHaveLength(2)
    expect(connection.backendSource).toBe('temporary')
    expect(connection.savedBackend).toEqual(latest)
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBe(JSON.stringify(latest))
    expect(FakeRefWeb.opened[1]!.control).toEqual({ op: 'connect_upstream', mode: 'explicit', ...temporary })
  })

  it('never replays a postponed switch after signing out of an open editor', async () => {
    createAppI18n(['en'])
    const connection = withStoredKey()
    const dialogs = useDialogsStore()
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    dialogs.open({ kind: 'config' })
    const newValue = JSON.stringify({ url: 'wss://other/ws', token: 'old' })
    window.dispatchEvent(new StorageEvent('storage', { key: BACKEND_STORAGE_KEY, newValue }))
    const invalidated = vi.fn()
    connection.onBeforeSwitch(invalidated)
    connection.signOut()
    dialogs.close()
    await Promise.resolve()
    expect(invalidated).toHaveBeenCalledTimes(1)
    expect(connection.hello).toBeUndefined()
    expect(connection.activeBackendToken).toBeUndefined()
    expect(connection.keyRequired).toBe(true)
    expect(FakeRefWeb.opened).toHaveLength(1)
  })

  it('never borrows a token, including when the same endpoint is saved or DEV is configured', async () => {
    vi.stubEnv('VITE_REF_URL', 'ws://dev/ws')
    const url = 'wss://same/ws'
    const saved = JSON.stringify({ url, token: 'saved' })
    localStorage.setItem(BACKEND_STORAGE_KEY, saved)
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws', undefined, { token: 'stale', temporary: { url } })
    await until(() => connection.state === 'open')
    const first = FakeRefWeb.opened[0]!
    expect(first.url).toBe('ws://ref-web/ws')
    expect(first.control).toEqual({ op: 'connect_upstream', mode: 'explicit', url })
    expect(first.hello).toMatchObject({ token: null })
    expect(connection.activeBackendToken).toBeUndefined()
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBe(saved)
    connection.signOut()
    expect(connection.temporaryBackend).toBeUndefined()
    expect(connection.backendSource).toBe('saved')
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBe(saved)
  })

  it('keeps a temporary pair on reconnect, ignores tab changes, then drops it on switch and logout', async () => {
    const connection = withStoredKey()
    const temporary = { url: 'ws://first/ws', token: 'first' }
    connection.start('ws://ref-web/ws', undefined, { temporary })
    await until(() => connection.state === 'open')
    const newValue = JSON.stringify({ url: 'ws://tab/ws', token: 'other-tab' })
    window.dispatchEvent(new StorageEvent('storage', { key: BACKEND_STORAGE_KEY, newValue }))
    expect(FakeRefWeb.opened).toHaveLength(1)
    vi.mocked(fetch).mockClear()
    FakeRefWeb.opened[0]!.onclose?.({ code: 1006, reason: 'lost' })
    await until(() => connection.reconnected === 1)
    expect(fetch).not.toHaveBeenCalled()
    expect(FakeRefWeb.opened[1]!.control).toEqual({ op: 'connect_upstream', mode: 'explicit', ...temporary })
    expect(FakeRefWeb.opened[1]!.hello).toMatchObject({ token: null })
    const url = 'ws://second/ws'
    connection.switchBackend({ mode: 'temporary', url })
    await until(() => connection.state === 'open')
    expect(FakeRefWeb.opened[2]!.control).toEqual({ op: 'connect_upstream', mode: 'explicit', url })
    expect(FakeRefWeb.opened[2]!.hello).toMatchObject({ token: null })
    expect(connection.activeBackendToken).toBeUndefined()
    connection.switchBackend({ mode: 'temporary', ...temporary })
    await until(() => connection.state === 'open')
    connection.signOut()
    expect(connection.temporaryBackend).toBeUndefined()
    expect(connection.activeBackendToken).not.toBe('first')
  })

  it('discards temporary credentials as soon as observer Info arrives, even if setup fails', async () => {
    FakeRefWeb.readonlyInfo = true
    FakeRefWeb.failUpstream = true
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws', undefined, { temporary: { url: 'ws://other/ws', token: 'private' } })
    await until(() => connection.detail.includes('upstream unavailable'))
    expect(connection.temporaryBackend).toBeUndefined()
    expect(connection.readonly).toBe(true)
    expect(FakeRefWeb.opened[0]!.control).toEqual({ op: 'connect_upstream', mode: 'cli_default' })
    expect(FakeRefWeb.opened[0]!.hello).toBeUndefined()
    FakeRefWeb.readonlyInfo = false
    FakeRefWeb.failUpstream = false
    await until(() => connection.state === 'open')
    expect(FakeRefWeb.opened.at(-1)?.control).toEqual({ op: 'connect_upstream', mode: 'auto' })
  })

  it('ignores late observer Info from a replaced connection', async () => {
    FakeRefWeb.deferInfo = true
    FakeRefWeb.readonlyInfo = true
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws')
    const old = FakeRefWeb.opened[0]!
    await until(() => !!old.resumeInfo)
    FakeRefWeb.deferInfo = false
    FakeRefWeb.readonlyInfo = false
    const temporary = { url: 'ws://new/ws', token: 'new-upstream' }
    connection.switchBackend({ mode: 'temporary', ...temporary })
    old.resumeInfo!()
    await until(() => connection.state === 'open')
    expect(connection.readonly).toBe(false)
    expect(connection.temporaryBackend).toEqual(temporary)
    expect(old.control).toBeUndefined()
  })

  it('respects a readonly upstream hello even with a full Web key', async () => {
    FakeRefWeb.readonlyHello = true
    const saved = { url: 'wss://view/ws', token: 'view' }
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify(saved))
    const connection = withStoredKey()
    connection.start('ws://ref-web/ws')
    await until(() => connection.state === 'open')
    expect(connection.readonly).toBe(true)
    connection.switchBackend({ mode: 'restoreDefault' })
    const newValue = JSON.stringify({ url: 'ws://different/ws', token: 'different' })
    localStorage.setItem(BACKEND_STORAGE_KEY, newValue)
    window.dispatchEvent(new StorageEvent('storage', { key: BACKEND_STORAGE_KEY, newValue }))
    expect(connection.activeBackendUrl).toBe(saved.url)
    expect(connection.activeBackendToken).toBe(saved.token)
    expect(FakeRefWeb.opened).toHaveLength(1)
    connection.signOut()
    expect(connection.savedBackend?.url).toBe('ws://different/ws')
  })

  it('signs out by clearing the key and returning to key entry, except in direct mode', async () => {
    const saved = JSON.stringify({ url: 'ws://saved/ws', token: 'saved-private' })
    localStorage.setItem(BACKEND_STORAGE_KEY, saved)
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ salt: fixture.salt, root: fixture.root }))
    FakeRefWeb.readonlyInfo = true
    const connection = useConnectionStore()
    const beforeSwitch = vi.fn()
    connection.onBeforeSwitch(beforeSwitch)
    connection.start('ws://ref-web/ws', undefined, { temporary: { url: 'ws://temp/ws', token: 'private' } })
    await until(() => connection.state === 'open')
    expect(connection.readonly).toBe(true)
    expect(FakeRefWeb.opened[0]!.control).toEqual({ op: 'connect_upstream', mode: 'cli_default' })
    expect(FakeRefWeb.opened[0]!.hello).toMatchObject({ token: null, notify: [] })
    expect(connection.temporaryBackend).toBeUndefined()
    expect(connection.activeBackendUrl).toBe('')
    expect(connection.activeBackendToken).toBeUndefined()
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBe(saved)

    // switchBackend is a no-op in readonly mode, so backendSource stays 'auto'.
    connection.switchBackend({ mode: 'temporary', url: 'ws://other:9000/ws' })
    expect(connection.backendSource).toBe('auto')

    vi.mocked(fetch).mockClear()
    connection.signOut()
    expect(fetch).toHaveBeenCalledExactlyOnceWith(
      `${location.origin}/api/image/v1/logout`,
      expect.objectContaining({
        method: 'POST',
        mode: 'same-origin',
        referrerPolicy: 'origin',
        credentials: 'same-origin',
      }),
    )
    expect(beforeSwitch).toHaveBeenCalledTimes(1)
    expect(beforeSwitch).toHaveBeenLastCalledWith({ leavingReadonly: true })
    expect(connection.keyRequired).toBe(true)
    expect(connection.readonly).toBe(false)
    expect(connection.hello).toBeUndefined()
    expect(connection.serverInfo).toBeUndefined()
    expect(localStorage.getItem(STORAGE_KEY)).toBeNull()
    expect(keys.hasKey()).toBe(false)

    connection.start('ws://direct-cli/ws', '/work', { direct: true })
    connection.keyRequired = false
    vi.mocked(fetch).mockClear()
    connection.signOut()
    expect(fetch).not.toHaveBeenCalled()
    expect(connection.keyRequired).toBe(false)
  })
})
