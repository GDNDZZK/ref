// Where to connect and which directory a new session starts in.
//
//   via ref-web:   /ws here, optional ?server= upstream; cwd from ?dir=, ?cwd= or ref-web
//   dev, direct:   VITE_REF_URL (a ref-server); cwd from ?dir=, ?cwd= or VITE_REF_CWD, else an error

import { type BackendConfig, directBackendFromEnvironment, temporaryFromSearch } from './backend.ts'
import { SESSION_PARAM, SPLIT_VIEW, VIEW_PARAM } from './location.ts'
import { defaultServerUrl, directServerUrl } from './transport.ts'

export interface Startup {
  url: string
  cwd: string | undefined // undefined: ask ref-web, when the connection opens
  sessionId: string | undefined // ?session=<id> opens that session instead of a new one
  split: boolean // ?view=split starts in split view (the `-w` of the TUI)
  direct?: boolean
  token?: string
  temporary?: BackendConfig
}

export class StartupError extends Error {
  readonly messageKey: string

  constructor(messageKey: string, detail: string) {
    super(detail)
    this.messageKey = messageKey
  }
}

interface Environment {
  search: string
  hash?: string
  directUrl: string | undefined
  directCwd: string | undefined
}

export function resolveStartup(environment: Environment, url: string = defaultServerUrl()): Startup {
  const params = new URLSearchParams(environment.search)
  let temporary
  try {
    temporary = temporaryFromSearch(environment.search)
  } catch {
    throw new StartupError('connection.invalidServer', 'invalid ?server= parameters')
  }
  const sessionId = params.get(SESSION_PARAM) ?? undefined
  const split = params.get(VIEW_PARAM) === SPLIT_VIEW
  const cwd = params.get('dir') || params.get('cwd') || undefined
  if (temporary) {
    const fragment = new URLSearchParams(environment.hash?.slice(1))
    if (params.getAll('key').length + fragment.getAll('key').length > 1) {
      throw new StartupError('connection.invalidServer', 'invalid ?server= parameters')
    }
    return { url, cwd, sessionId, split, temporary }
  }
  const direct = directBackendFromEnvironment(environment)
  if (!direct) return { url, cwd, sessionId, split }
  const directCwd = cwd ?? environment.directCwd
  if (!directCwd) throw new StartupError('connection.noDirectory', 'no ?dir=, ?cwd= or VITE_REF_CWD')
  return { ...direct, cwd: directCwd, sessionId, split, direct: true }
}

export function browserEnvironment(url: URL = new URL(location.href)): Environment {
  return {
    search: url.search,
    hash: url.hash,
    directUrl: directServerUrl(),
    directCwd: import.meta.env.VITE_REF_CWD as string | undefined,
  }
}
