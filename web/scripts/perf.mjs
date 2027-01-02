// Long-conversation check in headless Chromium: puts synthetic blocks into the open ChatSession's state
// of a page connected to `ref-web --mock`, then measures first render, scrolling and streaming at
// the end. Software rendering, so read the numbers as relative.
//   node scripts/perf.mjs [blockCount] [switchIterations]
import { errors } from 'playwright-core'
import { INPUT, SEND_BUSY, SEND_IDLE, WAIT_MS, sendPrompt, withMockPage } from './smokeLib.mjs'

const RENDER_LIMIT_MS = 40000
const COUNT = Number(process.argv[2] ?? 5000)
const SWITCH_ITERATIONS = Number(process.argv[3] ?? 20)
const BYTES_PER_MB = 1048576
const DRIFT_STEPS = 40
const PROBE_MIN_TOP_PX = 200 // the probe row starts below the top edge, so it stays in view while scrolling up
const SCROLL_FRAMES = 200
const STREAM_FRAMES = 120
const BUSY_WAIT_MS = 3000
const SWITCH_SETTLE_MS = 200
const RUNNING_ROWS = '.sidebar .running .row'
const INACTIVE_ROW = '.sidebar .running .row:not(.current)'
const WAIT_OPTIONS = { timeout: WAIT_MS }

// Runs in the page, so it cannot use the module constants: they come in as `settings`.
function measure({
  count,
  RENDER_LIMIT_MS,
  BYTES_PER_MB,
  DRIFT_STEPS,
  PROBE_MIN_TOP_PX,
  SCROLL_FRAMES,
  STREAM_FRAMES,
}) {
  const app = document.querySelector('#app').__vue_app__
  // The synthetic blocks go straight into the session's reactive state (private in TypeScript).
  const store = app.config.globalProperties.$pinia._s.get('workspace').current.state
  const frames = () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)))
  const sentence = 'The quick brown fox jumps over the lazy dog while the parser reads another line. '
  const base = { messageId: 'm', streaming: false, stale: false }

  function meta(key, role) {
    return {
      ...base,
      key,
      kind: 'meta',
      role,
      source: 'human',
      time: 0,
      timeEnd: 1200,
      agent: 'build',
      model: 'model',
      variant: null,
      tokensIn: 1234,
      tokensOut: 56,
      interrupted: false,
      failed: false,
      canUndo: role === 'user',
      copyable: true,
    }
  }

  function makeBlocks() {
    const blocks = []
    for (let i = 0; blocks.length < count; i++) {
      const key = (kind) => `${kind}-${i}`
      blocks.push({
        ...base,
        key: key('user'),
        kind: 'user',
        text: `Question ${i}: ${sentence}`,
        source: 'human',
        senderId: undefined,
        senderName: undefined,
        peerMessageId: undefined,
        opensTurn: i > 0,
        images: [],
      })
      blocks.push(meta(`umeta-${i}`, 'user'))
      blocks.push({ ...base, key: key('reasoning'), kind: 'reasoning', text: sentence.repeat(3) })
      blocks.push({
        ...base,
        key: key('markdown'),
        kind: 'markdown',
        text: `**Answer ${i}.** ${sentence.repeat(4)}\n\n- one\n- two\n- \`three\``,
      })
      blocks.push({
        ...base,
        key: key('code'),
        kind: 'code',
        language: 'rust',
        text: Array.from({ length: 8 }, (_, n) => `let value_${n} = compute(${n});`).join('\n'),
      })
      blocks.push({
        ...base,
        key: key('tool'),
        kind: 'tool',
        callId: `c${i}`,
        name: 'read',
        purpose: `Read file ${i}`,
        state: 'done',
        input: { path: `src/file${i}.rs` },
        rawInput: '',
        output: sentence.repeat(2),
        meta: null,
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        images: [],
      })
      blocks.push(meta(`ameta-${i}`, 'assistant'))
    }
    return blocks.slice(0, count)
  }

  function percentile(sorted, p) {
    return sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))]
  }

  async function frameTimes(steps, onFrame) {
    const times = []
    const stepped = []
    let last = performance.now()
    for (let step = 0; step < steps; step++) {
      await new Promise((resolve) =>
        requestAnimationFrame((now) => {
          onFrame(step)
          times.push(now - last)
          stepped.push([step, now - last])
          last = now
          resolve()
        }),
      )
    }
    times.sort((a, b) => a - b)
    const slowest = stepped.sort((a, b) => b[1] - a[1]).slice(0, 3)
    return { slowest, p50: percentile(times, 0.5), p95: percentile(times, 0.95), max: times.at(-1) }
  }

  // First render of the synthetic blocks, then the cost of layout.
  async function measureRender(blocks) {
    const started = performance.now()
    store.generation++
    store.blocks = blocks
    while (
      document.querySelectorAll('.frame').length < count &&
      performance.now() - started < RENDER_LIMIT_MS
    )
      await frames()
    const rendered = document.querySelectorAll('.frame').length
    const renderMs = performance.now() - started
    const layoutStarted = performance.now()
    const scrollHeight = document.querySelector('.scroller').scrollHeight // forces style and layout
    const layoutMs = performance.now() - layoutStarted
    await frames()
    const settledMs = performance.now() - started
    const domNodes = document.getElementsByTagName('*').length
    const heapMB = performance.memory ? performance.memory.usedJSHeapSize / BYTES_PER_MB : null
    return { rendered, renderMs, scrollHeight, layoutMs, settledMs, domNodes, heapMB }
  }

  // Reading upwards from the end: a row in view must move exactly as far as the view scrolled.
  // Rows that change size above it (estimated heights becoming real) show up as drift.
  async function measureScrollUpDrift(scroller) {
    scroller.scrollTop = scroller.scrollHeight
    await frames()
    const STEP = 400
    const drifts = []
    for (let step = 0; step < DRIFT_STEPS; step++) {
      const probe = [...document.querySelectorAll('.frame')].find(
        (f) => f.getBoundingClientRect().top > PROBE_MIN_TOP_PX,
      )
      const before = probe.getBoundingClientRect().top
      scroller.scrollTop -= STEP
      await frames()
      drifts.push(Math.abs(probe.getBoundingClientRect().top - (before + STEP)))
    }
    return { max: Math.max(...drifts), total: drifts.reduce((a, b) => a + b, 0) }
  }

  function measureScrolling(scroller) {
    const stride = scroller.scrollHeight / SCROLL_FRAMES
    return frameTimes(SCROLL_FRAMES, (step) => (scroller.scrollTop = step * stride))
  }

  // The last block grows by a word per frame, as a streaming reply does.
  async function measureStreaming(blocks, scroller) {
    scroller.scrollTop = scroller.scrollHeight
    await frames()
    let current = blocks
    return frameTimes(STREAM_FRAMES, (step) => {
      current = current.slice()
      const last = current.length - 1
      current[last] = { ...current[last], streaming: true, text: current[last].text + `word${step} ` }
      store.blocks = current
    })
  }

  return (async () => {
    while (!store.loaded) await frames() // the session opening would replace the blocks
    const blocks = makeBlocks()
    const result = await measureRender(blocks)
    const scroller = document.querySelector('.scroller')
    result.scrollUpDrift = await measureScrollUpDrift(scroller)
    result.scrollFrames = await measureScrolling(scroller)
    result.streamFrames = await measureStreaming(blocks, scroller)
    return result
  })()
}

function summarizeTimings(values) {
  if (values.length === 0) return { p50: 0, p95: 0, max: 0 }
  const sorted = [...values].sort((a, b) => a - b)
  const at = (p) => sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))]
  return { p50: at(0.5), p95: at(0.95), max: sorted.at(-1) }
}

async function waitForRunningCount(page, minCount) {
  await page.waitForFunction(
    ([sel, wanted]) => document.querySelectorAll(sel).length >= wanted,
    [RUNNING_ROWS, minCount],
    WAIT_OPTIONS,
  )
}

async function sendAndWait(page, prompt) {
  await sendPrompt(page, prompt)
  try {
    await page.waitForSelector(SEND_BUSY, { timeout: BUSY_WAIT_MS })
  } catch (error) {
    if (!(error instanceof errors.TimeoutError)) throw error
  }
  await page.waitForSelector(SEND_IDLE, WAIT_OPTIONS)
  await page.waitForSelector('.frame', WAIT_OPTIONS)
}

function installSessionSwitchObserver() {
  const tasks = []
  let observer = null
  try {
    observer = new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        tasks.push({ start: entry.startTime, duration: entry.duration })
      }
    })
    observer.observe({ entryTypes: ['longtask'] })
  } catch {
    observer = null
  }
  window.__refPerfSwitch = { tasks, observer }
}

function cleanupSessionSwitchProbe() {
  window.__refPerfSwitch?.observer?.disconnect()
  delete window.__refPerfSwitch
  delete window.__refSwitchDone
}

// Runs in the page to capture click -> active-row response -> painted interactive frame for one switch.
function armSessionSwitchProbe([selector, timeoutMs]) {
  const target = document.querySelector(selector)
  if (!target) return false
  let clickAt = performance.now()
  const onClick = () => {
    clickAt = performance.now()
  }
  target.addEventListener('click', onClick, { capture: true, once: true })
  window.__refSwitchDone = new Promise((resolve, reject) => {
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      observer.disconnect()
      clearTimeout(timer)
      const responseAt = performance.now()
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          const interactiveAt = performance.now()
          const tasks = window.__refPerfSwitch?.tasks ?? []
          const overlapping = tasks.filter(
            (task) => task.start + task.duration >= clickAt && task.start <= interactiveAt,
          )
          resolve({
            clickToResponseMs: Math.max(0, responseAt - clickAt),
            responseToInteractiveMs: Math.max(0, interactiveAt - responseAt),
            totalMs: Math.max(0, interactiveAt - clickAt),
            longTaskCount: overlapping.length,
            maxLongTaskMs: overlapping.reduce((max, task) => Math.max(max, task.duration), 0),
          })
        })
      })
    }
    const observer = new MutationObserver(() => {
      if (target.classList.contains('current')) finish()
    })
    observer.observe(target, { attributes: true, attributeFilter: ['class'] })
    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      observer.disconnect()
      target.removeEventListener('click', onClick, { capture: true })
      reject(new Error('session switch timed out'))
    }, timeoutMs)
  })
  return true
}

// Measures real UI session switching across live sessions populated via the mock backend:
// click -> active session response -> painted interactive frame, plus overlapping long tasks.
async function measureSessionSwitches(page, iterations = SWITCH_ITERATIONS) {
  if (iterations <= 0) {
    return {
      iterations: 0,
      clickToResponseMs: summarizeTimings([]),
      responseToInteractiveMs: summarizeTimings([]),
      totalMs: summarizeTimings([]),
      longTaskCount: 0,
      maxLongTaskMs: 0,
    }
  }

  await sendAndWait(page, 'markdown')
  await page.keyboard.press('Alt+KeyN')
  await waitForRunningCount(page, 2)
  await page.waitForSelector(INPUT, WAIT_OPTIONS)
  await sendAndWait(page, 'tools')
  await page.waitForTimeout(SWITCH_SETTLE_MS)

  await page.evaluate(installSessionSwitchObserver)

  const samples = []
  try {
    for (let step = 0; step < iterations; step++) {
      const armed = await page.evaluate(armSessionSwitchProbe, [INACTIVE_ROW, WAIT_MS])
      if (!armed) throw new Error('expected at least two running sessions to switch between')
      await page.locator(INACTIVE_ROW).first().click()
      const sample = await page.evaluate(() => window.__refSwitchDone)
      samples.push(sample)
    }
  } finally {
    await page.evaluate(cleanupSessionSwitchProbe).catch(() => undefined)
  }

  return {
    iterations: samples.length,
    clickToResponseMs: summarizeTimings(samples.map((s) => s.clickToResponseMs)),
    responseToInteractiveMs: summarizeTimings(samples.map((s) => s.responseToInteractiveMs)),
    totalMs: summarizeTimings(samples.map((s) => s.totalMs)),
    longTaskCount: samples.reduce((sum, s) => sum + s.longTaskCount, 0),
    maxLongTaskMs: samples.reduce((max, s) => Math.max(max, s.maxLongTaskMs), 0),
  }
}

const passed = await withMockPage(async (page) => {
  const sessionSwitches = await measureSessionSwitches(page, SWITCH_ITERATIONS)
  const beforeRows = await page.locator(RUNNING_ROWS).count()
  await page.keyboard.press('Alt+KeyN')
  await waitForRunningCount(page, beforeRows + 1)
  await page.waitForSelector(INPUT, WAIT_OPTIONS)
  const result = await page.evaluate(measure, {
    count: COUNT,
    RENDER_LIMIT_MS,
    BYTES_PER_MB,
    DRIFT_STEPS,
    PROBE_MIN_TOP_PX,
    SCROLL_FRAMES,
    STREAM_FRAMES,
  })
  console.log(JSON.stringify({ blocks: COUNT, ...result, sessionSwitches }, null, 2))
})
process.exit(passed ? 0 : 1)
