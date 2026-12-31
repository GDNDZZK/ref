import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createAppI18n } from '../i18n/index.ts'
import { BACKEND_STORAGE_KEY } from '../net/backend.ts'
import { keys } from '../net/keystore.ts'
import { boot } from './boot.ts'
import { useConnectionStore } from './connection.ts'
import { useNoticesStore } from './notices.ts'

const onConnected = vi.fn().mockResolvedValue(undefined)
vi.mock('./workspace.ts', () => ({ useWorkspaceStore: () => ({ onConnected }) }))
vi.mock('./notifications.ts', () => ({ useNotificationsStore: () => ({ start: vi.fn() }) }))
vi.mock('./mcp.ts', () => ({ useMcpStore: () => ({}) }))

const replaceState = vi.fn()

function setup(path: string) {
  vi.stubGlobal('location', new URL(path, 'https://bridge.test:8443'))
  const connection = useConnectionStore()
  const start = vi.spyOn(connection, 'start').mockImplementation(() => {})
  const opened = vi.spyOn(connection, 'onOpen')
  const setKey = vi.spyOn(keys, 'setKey').mockImplementation(() => {})
  return { start, opened, setKey }
}

function cleaned(): URL {
  expect(replaceState).toHaveBeenCalledOnce()
  return new URL(String(replaceState.mock.calls[0]![2]))
}

beforeEach(() => {
  localStorage.clear()
  setActivePinia(createPinia())
  createAppI18n(['en'])
  vi.stubGlobal('history', { replaceState })
  vi.stubGlobal('WebSocket', vi.fn())
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => {} }))
  vi.stubEnv('VITE_REF_URL', '')
})

afterEach(() => {
  useConnectionStore().$dispose()
  useNoticesStore().clear()
  vi.restoreAllMocks()
  vi.clearAllMocks()
  vi.unstubAllEnvs()
  vi.unstubAllGlobals()
})

describe('boot credentials', () => {
  it('separates the Web login from the temporary target and gives neither credential to workspace', async () => {
    vi.stubEnv('VITE_REF_URL', 'ws://dev/ws')
    const { start, opened, setKey } = setup(
      '/?server=wss://other/ws&token=up-secret&session=s&view=split#key=web-secret&tab=a',
    )
    expect(await boot()).toBeUndefined()
    expect(setKey).toHaveBeenCalledExactlyOnceWith('web-secret')
    expect(start).toHaveBeenCalledWith('wss://bridge.test:8443/ws', undefined, {
      direct: undefined,
      token: undefined,
      temporary: { url: 'wss://other/ws', token: 'up-secret' },
    })
    expect(cleaned().href).toBe('https://bridge.test:8443/?session=s&view=split#tab=a')
    expect(localStorage.getItem(BACKEND_STORAGE_KEY)).toBeNull()
    opened.mock.calls[0]![0](false)
    expect(onConnected).toHaveBeenCalledWith(false, {
      url: 'wss://bridge.test:8443/ws',
      cwd: undefined,
      sessionId: 's',
      split: true,
    })
    const warnings = useNoticesStore()
      .notices.map((notice) => notice.text)
      .join(' ')
    expect(warnings).toContain('access logs')
    expect(warnings).not.toMatch(/secret|other|clear text/)
  })

  it('cleans the address without treating a lone upstream token as a Web key', async () => {
    const { setKey } = setup('/?server=ws://host&token=up&dir=/work')
    await boot()
    expect(setKey).not.toHaveBeenCalled()
    expect([...cleaned().searchParams]).toEqual([['dir', '/work']])
  })

  it('keeps the old Web ?token= bookmark when no server is specified', async () => {
    const { setKey, start } = setup('/login?token=old&session=s')
    await boot()
    expect(setKey).toHaveBeenCalledExactlyOnceWith('old')
    expect(cleaned().href).toBe('https://bridge.test:8443/login?session=s')
    expect(start).toHaveBeenCalledWith('wss://bridge.test:8443/ws', undefined, {
      direct: undefined,
      token: undefined,
      temporary: undefined,
    })
  })

  it('still warns on a cleartext Web ?key= and separates ?token=', async () => {
    const { setKey } = setup('http://bridge.test/?server=ws://host&token=up&key=login')
    await boot()
    expect(setKey).toHaveBeenCalledExactlyOnceWith('login')
    expect(cleaned().search).toBe('')
    expect(useNoticesStore().notices.some((notice) => notice.text.includes('key in clear text'))).toBe(true)
  })

  it('cleans even invalid overrides and stops before changing login or falling back', async () => {
    vi.stubEnv('VITE_REF_URL', 'ws://dev/ws')
    localStorage.setItem(BACKEND_STORAGE_KEY, JSON.stringify({ url: 'ws://saved/ws', token: 'saved' }))
    const { setKey, start } = setup('/?server=&server=ws://other&token=secret&view=split#key=login')
    expect(await boot()).toMatchObject({ messageKey: 'connection.invalidServer' })
    expect(setKey).not.toHaveBeenCalled()
    expect(start).not.toHaveBeenCalled()
    expect(cleaned().href).toBe('https://bridge.test:8443/?view=split')
  })

  it('does not turn a direct development token into Web login or an upstream override', async () => {
    vi.stubEnv('VITE_REF_URL', 'ws://dev/ws')
    const { setKey, start } = setup('/?token=dev&dir=/proj')
    expect(await boot()).toBeUndefined()
    expect(setKey).not.toHaveBeenCalled()
    expect(start).toHaveBeenCalledWith('ws://dev/ws', '/proj', {
      direct: true,
      token: 'dev',
      temporary: undefined,
    })
  })
})
