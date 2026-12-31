import { describe, expect, it } from 'vitest'
import { resolveStartup, StartupError } from './startup.ts'

const URL = 'ws://example/ws'

function environment(overrides: Partial<Parameters<typeof resolveStartup>[0]> = {}) {
  return { search: '', directUrl: undefined, directCwd: undefined, ...overrides }
}

describe('resolveStartup', () => {
  it('takes ?dir=', () => {
    const startup = resolveStartup(environment({ search: '?dir=%2Fwork%2Fa' }), URL)
    expect(startup).toEqual({ url: URL, cwd: '/work/a', sessionId: undefined, split: false })
  })

  it('leaves the directory to ref-web (sealed frame 0) without ?dir=', () => {
    expect(resolveStartup(environment(), URL).cwd).toBeUndefined()
  })

  it('reads ?view=split', () => {
    expect(resolveStartup(environment({ search: '?view=split' }), URL).split).toBe(true)
    expect(resolveStartup(environment({ search: '?view=other' }), URL).split).toBe(false)
  })

  it('reads ?session=', () => {
    expect(resolveStartup(environment({ search: '?session=ses_1' }), URL).sessionId).toBe('ses_1')
  })

  it('connecting directly takes ?cwd= or VITE_REF_CWD', () => {
    const direct = { directUrl: 'ws://127.0.0.1:1/' }
    expect(resolveStartup(environment({ ...direct, search: '?cwd=/x' }), URL).cwd).toBe('/x')
    expect(resolveStartup(environment({ ...direct, directCwd: '/y' }), URL).cwd).toBe('/y')
  })

  it('connecting directly without a directory is an error, not a default', () => {
    const attempt = () => resolveStartup(environment({ directUrl: 'ws://127.0.0.1:1/' }), URL)
    expect(attempt).toThrow(StartupError)
    expect(attempt).toThrow(expect.objectContaining({ messageKey: 'connection.noDirectory' }))
  })

  it('keeps ?server= on the Web bridge even with a direct development endpoint', () => {
    const startup = resolveStartup(
      environment({
        search: '?server=wss%3A%2F%2Fhost%3A8080%2Fws&token=abc&dir=/proj&cwd=/other&view=split&session=s1',
        directUrl: 'ws://dev/ws',
        directCwd: '/dev',
      }),
      URL,
    )
    expect(startup).toStrictEqual({
      url: URL,
      cwd: '/proj',
      sessionId: 's1',
      split: true,
      temporary: { url: 'wss://host:8080/ws', token: 'abc' },
    })
  })

  it('takes ?cwd= or the bridge directory, never the development directory, for ?server=', () => {
    const env = environment({ search: '?server=ws://other', directUrl: 'ws://dev/ws', directCwd: '/dev' })
    expect(resolveStartup(env, URL)).toStrictEqual({
      url: URL,
      cwd: undefined,
      sessionId: undefined,
      split: false,
      temporary: { url: 'ws://other/' },
    })
    expect(resolveStartup({ ...env, search: `${env.search}&cwd=/other` }, URL).cwd).toBe('/other')
  })

  it('reserves the top-level token for a development direct connection', () => {
    const search = '?token=dev-token&dir=/work'
    expect(resolveStartup(environment({ search }), URL).token).toBeUndefined()
    expect(resolveStartup(environment({ search, directUrl: 'ws://dev/ws' }), URL)).toMatchObject({
      url: 'ws://dev/ws',
      direct: true,
      token: 'dev-token',
    })
  })

  it('stops on invalid or ambiguous overrides without disclosing them or going direct', () => {
    for (const search of ['?server=', '?server=http://secret', '?server=wss://host&key=one']) {
      const env = environment({ search, directUrl: 'ws://dev/ws', hash: '#key=two' })
      expect(() => resolveStartup(env, URL)).toThrow(
        expect.objectContaining({
          messageKey: 'connection.invalidServer',
          message: 'invalid ?server= parameters',
        }),
      )
    }
  })
})
