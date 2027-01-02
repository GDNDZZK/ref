// Shared by the headless-Chromium checks (smoke.mjs, perf.mjs): a private `ref-web --mock` on
// temporary state directories, and a browser signed in to it with the key.
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, mkdirSync, readFileSync, rmSync } from 'node:fs'
import { unlink } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { chromium } from 'playwright-core'

const REF_WEB = process.env.REF_WEB_BIN ?? '../target/debug/ref-web'
const DEFAULT_CHROMIUM = '/usr/bin/chromium'
const DEFAULT_PORT = 17480
const CHROMIUM = process.env.CHROMIUM ?? DEFAULT_CHROMIUM
const PORT = Number(process.env.SMOKE_PORT ?? DEFAULT_PORT)
const VIEWPORT = { width: 980, height: 760 }
const REPORTED_CONSOLE_TYPES = ['error', 'warning']
const HTTP_BAD_REQUEST = 400
const TOKEN_ATTEMPTS = 100
const TOKEN_RETRY_MS = 100
const CSP_REPORT_BINDING = '__refReportCspViolation'

export const OUT = process.env.SMOKE_OUT ?? '/tmp/ref-web-smoke'
export const WAIT_MS = 15000
export const INPUT = 'textarea'
export const SEND_BUSY = 'button.send.busy'
export const SEND_IDLE = 'button.send:not(.busy)'

// Types `text` into the input box (the page's only one unless `input` says which) and sends it.
export async function sendPrompt(page, text, input = page.locator(INPUT)) {
  await input.fill(text)
  await page.keyboard.press('Enter')
}

const tokenFile = (root) => join(root, 'state', 'web', 'login-token')

// The key: the login token ref-web creates on first start.
async function readToken(root) {
  const file = tokenFile(root)
  for (let attempt = 0; attempt < TOKEN_ATTEMPTS; attempt++) {
    try {
      return readFileSync(file, 'utf8').trim()
    } catch {
      await new Promise((resolve) => setTimeout(resolve, TOKEN_RETRY_MS))
    }
  }
  throw new Error(`no login token at ${file}`)
}

function formatCspProblem(record, stage) {
  const effective = record.effectiveDirective || ''
  const violated = record.violatedDirective || ''
  let directive = effective || violated || 'unknown'
  if (effective && violated && effective !== violated) {
    directive = `${effective} (${violated})`
  }
  const source = record.sourceFile ? `${record.sourceFile}:${record.line}:${record.column}` : 'unknown'
  const stageTag = record.readyState ? `${stage}/${record.readyState}` : stage
  return `CSP violation [${stageTag}] directive=${directive} resource=${record.resource} source=${source}`
}

// Runs inside the page before navigation to collect sanitized CSP diagnostics without sample/body text.
function installCspListener(bindingName) {
  if (window.__refCspListenerInstalled) return
  window.__refCspListenerInstalled = true

  const resourceCategory = (raw) => {
    if (typeof raw !== 'string' || !raw) return 'none'
    const lower = raw.toLowerCase()
    if (lower === 'inline' || lower === 'eval' || lower === 'about') return lower
    if (lower === 'data' || lower.startsWith('data:')) return 'data'
    if (lower === 'blob' || lower.startsWith('blob:')) return 'blob'
    if (lower === 'filesystem' || lower.startsWith('filesystem:')) return 'filesystem'
    if (
      lower.startsWith('chrome-extension:') ||
      lower.startsWith('moz-extension:') ||
      lower.startsWith('safari-extension:')
    ) {
      return 'extension'
    }
    try {
      const parsed = new URL(raw, location.href)
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
        return parsed.origin === location.origin ? 'same-origin' : 'cross-origin'
      }
      if (parsed.protocol === 'ws:' || parsed.protocol === 'wss:') return 'websocket'
      if (parsed.protocol === 'about:') return 'about'
      return 'other'
    } catch {
      return 'other'
    }
  }

  const sanitizeSourceFile = (raw) => {
    if (typeof raw !== 'string' || !raw) return ''
    try {
      const parsed = new URL(raw, location.href)
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
        if (parsed.origin === location.origin) return parsed.pathname
        return `${parsed.protocol}//${parsed.host}${parsed.pathname}`
      }
      if (parsed.protocol === 'data:' || parsed.protocol === 'blob:') {
        return parsed.protocol.slice(0, -1)
      }
      return `${parsed.protocol}${parsed.pathname}`
    } catch {
      return raw.split(/[?#]/, 1)[0] ?? ''
    }
  }

  document.addEventListener('securitypolicyviolation', (event) => {
    const record = {
      effectiveDirective: typeof event.effectiveDirective === 'string' ? event.effectiveDirective : '',
      violatedDirective: typeof event.violatedDirective === 'string' ? event.violatedDirective : '',
      resource: resourceCategory(event.blockedURI),
      sourceFile: sanitizeSourceFile(event.sourceFile),
      line: typeof event.lineNumber === 'number' ? event.lineNumber : 0,
      column: typeof event.columnNumber === 'number' ? event.columnNumber : 0,
      readyState: document.readyState || 'unknown',
    }
    const report = window[bindingName]
    if (typeof report === 'function') report(record)
  })
}

// Runs `body(page, problems, { restartServer, setCspStage })`; reports console errors, failed requests,
// CSP violations and exceptions as problems. Stops only the processes it started. Returns true when there
// were no problems.
async function waitForPort() {
  for (let attempt = 0; attempt < TOKEN_ATTEMPTS; attempt++) {
    try {
      await fetch(`http://127.0.0.1:${PORT}/api/ping`)
      return
    } catch {
      await new Promise((resolve) => setTimeout(resolve, TOKEN_RETRY_MS))
    }
  }
  throw new Error(`ref-web did not come back on port ${PORT}`)
}

export async function withMockPage(body) {
  const root = mkdtempSync(join(tmpdir(), 'ref-web-smoke-'))
  mkdirSync(OUT, { recursive: true })
  const start = () =>
    spawn(REF_WEB, ['--mock', '--no-open', '--port', String(PORT)], {
      env: { ...process.env, REF_STATE_DIR: join(root, 'state'), REF_DATA_DIR: join(root, 'data') },
      stdio: ['pipe', 'inherit', 'inherit'], // stdin stays open: closing it stops the mock backend
    })
  let server = start()
  // Stops the ref-web started above and starts another one, with a new key when `rotateKey`.
  // Returns the key.
  const restartServer = async ({ rotateKey = false } = {}) => {
    server.kill() // only the process started above
    await once(server, 'exit')
    if (rotateKey) await unlink(tokenFile(root))
    server = start()
    const key = await readToken(root)
    await waitForPort()
    return key
  }
  const problems = []
  try {
    const token = await readToken(root)
    const browser = await chromium.launch({ executablePath: CHROMIUM, headless: true })
    try {
      const page = await browser.newPage({ viewport: VIEWPORT, locale: 'en-US' })
      let cspStage = 'boot'
      const setCspStage = (stage) => {
        cspStage = String(stage || 'unknown')
      }
      await page.exposeFunction(CSP_REPORT_BINDING, (record) => {
        problems.push(formatCspProblem(record, cspStage))
      })
      await page.addInitScript(installCspListener, CSP_REPORT_BINDING)
      page.on('console', (message) => {
        if (REPORTED_CONSOLE_TYPES.includes(message.type()))
          problems.push(`console ${message.type()}: ${message.text()}`)
      })
      page.on('response', (response) => {
        if (response.status() >= HTTP_BAD_REQUEST)
          problems.push(`HTTP ${response.status()}: ${response.url()}`)
      })
      page.on('pageerror', (error) => problems.push(`page error: ${error.message}`))
      // The key goes in the fragment, as in the address ref-web prints.
      await page.goto(`http://127.0.0.1:${PORT}/#key=${token}`)
      await page.locator('.empty-workspace').waitFor({ timeout: WAIT_MS })
      await page.keyboard.press('Alt+KeyN')
      await page.waitForSelector(INPUT, { timeout: WAIT_MS })
      setCspStage('run')
      await body(page, problems, { restartServer, setCspStage })
    } finally {
      await browser.close()
    }
  } catch (error) {
    problems.push(`failed: ${error instanceof Error ? error.message : error}`)
  } finally {
    server.kill() // only the process started above
    rmSync(root, { recursive: true, force: true })
  }
  for (const problem of problems) console.error(problem)
  return problems.length === 0
}
