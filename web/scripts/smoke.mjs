// Smoke test in headless Chromium against `ref-web --mock` (a scripted model, no real LLM).
//   node scripts/smoke.mjs [scenario ...]      scenarios are mock script names (help lists them)
// Needs a built ref-web (cargo build -p ref-web) and system Chromium. Screenshots go to $SMOKE_OUT.
import { join } from 'node:path'
import { errors } from 'playwright-core'
import { INPUT, OUT, SEND_BUSY, SEND_IDLE, WAIT_MS, sendPrompt, withMockPage } from './smokeLib.mjs'
import {
  keyRotatedScenario,
  shellScenario,
  sidebarSizingScenario,
  splitComposerScenario,
  sidebarTodoScenario,
  splitFocusScenario,
} from './smokeShell.mjs'

const SCENARIOS =
  process.argv.length > 2 ? process.argv.slice(2) : ['tools', 'reasoning', 'markdown', 'permission', 'fail']
const END_TOLERANCE_PX = 1.5
const SETTLE_MS = 1500
const FAR_FROM_END_PX = 200
const SCROLLER_BLANK_X = 490 // a point inside the conversation
const SCROLLER_BLANK_Y = 300
const GUARD_WAIT_MS = 500 // longer than the 350 ms during which keys do not answer
const POLL_MS = 300
const INITIAL_PAINT_MS = 500
const SCROLL_SETTLE_MS = 600
const JUMP_SETTLE_MS = 2000
const THEME_SWITCH_MS = 800
const WHEEL_UP_PX = 2000
const MIN_HIGHLIGHT_COLORS = 3
const CONFIG_BUTTON = 'button[aria-label="Configuration (ref.json)"]'
const CONFIG_DIALOG = '.config-dialog'
const CONFIG_JSON_INPUT = '.config-dialog .json-editor textarea.editor-input'
const CONFIG_DIALOG_MAX_WIDTH_PX = 860
const CONFIG_SETTLE_MS = 400
const CONFIG_LAYOUT_TOLERANCE_PX = 1.5
const CONFIG_CENTERLINE_TOLERANCE_PX = 4
const CONFIG_VIEWPORTS = [
  { name: 'wide', width: 1280, height: 800, wide: true },
  { name: 'narrow-480', width: 480, height: 760, wide: false },
  { name: 'narrow-360', width: 360, height: 760, wide: false },
]

// A reply that ends before the check looks is fine: only a timeout is ignored.
async function waitForBusyIfAny(page) {
  try {
    await page.waitForSelector(SEND_BUSY, { timeout: WAIT_MS })
  } catch (error) {
    if (!(error instanceof errors.TimeoutError)) throw error
  }
}

// Answers every permission request until the reply ends: the first by click, the rest by the
// "a" key, which works while the composer has the focus, once the guard time has passed.
async function answerPermissions(page, scenario) {
  const allow = page.locator('.permission.open button.choice.success')
  const idle = page.locator(SEND_IDLE)
  const deadline = Date.now() + WAIT_MS * 2
  let asked = 0
  while (!(await idle.isVisible())) {
    if (Date.now() > deadline) throw new Error(`scenario ${scenario} did not finish`)
    if (await allow.isVisible()) {
      const isFirstRequest = asked === 0
      asked++
      if (isFirstRequest) {
        await page.screenshot({ path: join(OUT, `${scenario}-permission.png`) })
        await allow.click()
      } else {
        await page.waitForTimeout(GUARD_WAIT_MS)
        await page.keyboard.press('a')
      }
    }
    await page.waitForTimeout(POLL_MS)
  }
}

async function gapToEnd(page) {
  return page.evaluate(() => {
    const scroller = document.querySelector('.scroller')
    return scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop
  })
}

async function stillEasing(page) {
  return page.evaluate(
    () => [...document.querySelectorAll('.frame')].filter((frame) => frame.style.height).length,
  )
}

// Scrolling up releases the end, the jump button brings it back, and a reply that streams in
// meanwhile does not pull the view down.
async function checkScrolling(page, problems) {
  await page.mouse.move(SCROLLER_BLANK_X, SCROLLER_BLANK_Y)
  await page.mouse.wheel(0, -WHEEL_UP_PX)
  await page.waitForTimeout(SCROLL_SETTLE_MS)
  if (!(await page.locator('.jump.shown').count())) problems.push('scrolling up did not show the jump button')
  await page.screenshot({ path: join(OUT, 'scrolled-up.png') })
  await page.click('.jump.shown button')
  await page.waitForTimeout(JUMP_SETTLE_MS)
  if ((await gapToEnd(page)) > END_TOLERANCE_PX)
    problems.push('the jump button did not bring the view to the end')

  await sendPrompt(page, 'slow')
  await page.waitForSelector(SEND_BUSY, { timeout: WAIT_MS })
  await page.mouse.wheel(0, -WHEEL_UP_PX)
  await page.waitForTimeout(SETTLE_MS)
  const gap = await gapToEnd(page)
  if (gap < FAR_FROM_END_PX)
    problems.push(`a streaming reply pulled the view back down (${gap}px from the end)`)
  await page.click(SEND_BUSY) // stop
  await page.waitForSelector(SEND_IDLE, { timeout: WAIT_MS })

  // The keyboard scrolls like the wheel: a streaming reply does not pull the view back.
  await page.click('.jump.shown button')
  await page.waitForTimeout(SETTLE_MS)
  await sendPrompt(page, 'slow')
  await page.waitForSelector(SEND_BUSY, { timeout: WAIT_MS })
  await page.mouse.click(SCROLLER_BLANK_X, SCROLLER_BLANK_Y)
  await page.keyboard.press('PageUp')
  await page.waitForTimeout(SETTLE_MS)
  const keyGap = await gapToEnd(page)
  if (keyGap < FAR_FROM_END_PX)
    problems.push(`a streaming reply pulled the view back down after PageUp (${keyGap}px from the end)`)
  await page.click(SEND_BUSY) // stop
  await page.waitForSelector(SEND_IDLE, { timeout: WAIT_MS })
}

// Code blocks get their grammar and colors (checked in the light theme).
async function checkHighlighting(page, problems) {
  const distinctColorCount = () =>
    page.evaluate(
      () =>
        new Set([...document.querySelectorAll('.code .token')].map((e) => getComputedStyle(e).color)).size,
    )
  const lightColorCount = await distinctColorCount()
  if (lightColorCount < MIN_HIGHLIGHT_COLORS)
    problems.push(`code blocks use only ${lightColorCount} color(s): not highlighted`)
}

// Every message has a footer, and Undo takes the last prompt back into the input box.
async function checkUndo(page, problems) {
  const footers = page.locator('.meta')
  if ((await footers.count()) === 0) problems.push('messages have no footer')
  const prompts = page.locator('.meta.user')
  const before = await prompts.count()
  const undoPrompt = 'reasoning'
  await sendPrompt(page, undoPrompt)
  await waitForBusyIfAny(page)
  await page.waitForSelector(SEND_IDLE, { timeout: WAIT_MS })
  await prompts.last().hover()
  await prompts.last().locator('.action').click()
  await page
    .waitForFunction((count) => document.querySelectorAll('.meta.user').length === count, before, {
      timeout: WAIT_MS,
    })
    .catch(() => problems.push('undo did not remove the message'))
  const draft = await page.inputValue(INPUT)
  if (draft !== undoPrompt) problems.push(`undo put "${draft}" in the input box, not the prompt`)
  await page.fill(INPUT, '')
}

async function scenarios(page, problems) {
  await page.waitForTimeout(INITIAL_PAINT_MS)
  await page.screenshot({ path: join(OUT, 'empty.png') })

  for (const scenario of SCENARIOS) {
    await sendPrompt(page, scenario)
    await waitForBusyIfAny(page)
    await answerPermissions(page, scenario)
    await page.waitForTimeout(SETTLE_MS)
    await page.screenshot({ path: join(OUT, `${scenario}.png`) })
    const gap = await gapToEnd(page)
    if (gap > END_TOLERANCE_PX) problems.push(`${scenario}: ${gap}px short of the end`)
    const easing = await stillEasing(page)
    if (easing > 0) problems.push(`${scenario}: ${easing} block(s) still easing their height`)
    if (scenario === 'markdown') await checkHighlighting(page, problems)
    console.log(`scenario ${scenario}: done`)
  }

  await checkScrolling(page, problems)
  await checkUndo(page, problems)
  await checkConfigLayout(page, problems)
  await page.click('button[aria-label="Switch to dark theme"]')
  await page.waitForTimeout(THEME_SWITCH_MS)
  await page.screenshot({ path: join(OUT, 'dark.png') })
}

// Runs in the page to attach a sanitized in-memory subscription fixture when the mock profile has none.
function installConfigLayoutFixture() {
  const pinia = document.querySelector('#app')?.__vue_app__?.config?.globalProperties?.$pinia
  const connection = pinia?._s?.get('connection')
  if (!connection || typeof connection.getConfigFiles !== 'function') return false
  const original = connection.getConfigFiles
  window.__refOrigGetConfigFiles = original
  connection.getConfigFiles = async (...args) => {
    const info = await original.apply(connection, args)
    const selected = info?.files?.find((entry) => entry.file === info.selected_file)
    if (!selected || selected.subscription) return info
    return {
      ...info,
      files: info.files.map((entry) => {
        if (entry.file !== info.selected_file) return entry
        return {
          ...entry,
          subscription: {
            url: 'https://config.example.invalid/team/profile.json',
            auto_update: true,
            interval_minutes: 60,
            update_on_startup: true,
            last_updated_at: 1760000060000,
          },
        }
      }),
      subscription_edits: {
        revision: 'smoke-layout-r1',
        status: 'ready',
        changes: [{ id: 'smoke-pin-1', path: ['model'], kind: 'set', blocked: false }],
      },
    }
  }
  return true
}

function restoreConfigLayoutFixture() {
  const pinia = document.querySelector('#app')?.__vue_app__?.config?.globalProperties?.$pinia
  const connection = pinia?._s?.get('connection')
  if (connection && typeof window.__refOrigGetConfigFiles === 'function') {
    connection.getConfigFiles = window.__refOrigGetConfigFiles
  }
  delete window.__refOrigGetConfigFiles
}

function measureConfigGeometry({ wide, maxDialogWidth, tolerance, centerlineTolerance }) {
  const issues = []
  const dialog = document.querySelector('.config-dialog')
  if (!dialog) return { issues: ['config dialog is not open'], hasSubscription: false, hasResets: false }
  const dialogRect = dialog.getBoundingClientRect()
  if (dialogRect.width > maxDialogWidth + tolerance) {
    issues.push(`dialog width ${Math.round(dialogRect.width)}px exceeds ${maxDialogWidth}px`)
  }
  if (dialogRect.right > window.innerWidth + tolerance) {
    issues.push(`dialog overflows viewport (${Math.round(dialogRect.right)} > ${window.innerWidth})`)
  }
  const bar = dialog.querySelector('.subscription-bar')
  const header = bar?.querySelector(':scope > .sub-header')
  if (!bar || !header) return { issues, hasSubscription: false, hasResets: false }

  if (bar.querySelectorAll('.sub-main').length > 0) {
    issues.push('subscription bar still contains a second .sub-main row')
  }

  const barRect = bar.getBoundingClientRect()
  const meta = header.querySelector(':scope > .sub-meta')
  const controls = header.querySelector(':scope > .sub-controls')
  if (!meta || !controls) {
    issues.push('missing .sub-meta or .sub-controls inside .sub-header')
    return { issues, hasSubscription: true, hasResets: false }
  }

  const rect = (el) => el.getBoundingClientRect()
  const centerY = (r) => r.top + r.height / 2
  const overlaps = (a, b) =>
    a.left < b.right - tolerance &&
    a.right > b.left + tolerance &&
    a.top < b.bottom - tolerance &&
    a.bottom > b.top + tolerance

  const urlEl = meta.querySelector('.sub-url')
  if (!urlEl || rect(urlEl).width <= 0 || rect(urlEl).height <= 0) {
    issues.push('.sub-url is not visible')
  }
  const timeEl = meta.querySelector('.sub-time')
  if (timeEl && (rect(timeEl).width <= 0 || rect(timeEl).height <= 0)) {
    issues.push('.sub-time is not visible')
  }

  const leafSelector = '.sub-host, .sub-meta > .sub-pill, .sub-time, .sub-resets > *, .sub-actions > *'
  const leaves = [...header.querySelectorAll(leafSelector)]
    .map((el) => ({ label: el.className || el.tagName, box: rect(el) }))
    .filter((item) => item.box.width > 0 && item.box.height > 0)

  for (const item of leaves) {
    if (item.box.left < barRect.left - tolerance || item.box.right > barRect.right + tolerance) {
      issues.push(`${item.label} overflows .subscription-bar horizontally`)
    }
  }
  for (let i = 0; i < leaves.length; i++) {
    for (let j = i + 1; j < leaves.length; j++) {
      if (overlaps(leaves[i].box, leaves[j].box)) {
        issues.push(`${leaves[i].label} overlaps ${leaves[j].label}`)
      }
    }
  }

  const metaBox = rect(meta)
  const controlsBox = rect(controls)
  const resets = controls.querySelector(':scope > .sub-resets')
  const actions = controls.querySelector(':scope > .sub-actions')

  if (wide) {
    if (Math.abs(centerY(metaBox) - centerY(controlsBox)) > centerlineTolerance) {
      issues.push('wide .sub-header meta and controls are not aligned on one row')
    }
    if (metaBox.right > controlsBox.left + tolerance) {
      issues.push('wide .sub-meta collides with .sub-controls')
    }
    if (resets && actions) {
      const resetsBox = rect(resets)
      const actionsBox = rect(actions)
      if (resetsBox.right > actionsBox.left + tolerance) {
        issues.push('wide .sub-resets is not positioned left of .sub-actions')
      }
      if (Math.abs(centerY(resetsBox) - centerY(actionsBox)) > centerlineTolerance) {
        issues.push('wide .sub-resets and .sub-actions do not share a centerline')
      }
    }
  } else {
    if (overlaps(metaBox, controlsBox)) {
      issues.push('narrow .sub-meta overlaps .sub-controls')
    }
    if (resets && actions && overlaps(rect(resets), rect(actions))) {
      issues.push('narrow .sub-resets overlaps .sub-actions')
    }
  }

  return { issues, hasSubscription: true, hasResets: Boolean(resets) }
}

function measureConfigJsonEditor() {
  const issues = []
  const dialog = document.querySelector('.config-dialog')
  if (!dialog) return ['config dialog is not open in JSON mode']
  const textareas = [...dialog.querySelectorAll('textarea')]
  if (textareas.length !== 1) {
    issues.push(`expected 1 textarea in ConfigJsonEditor, found ${textareas.length}`)
  }
  const editor = dialog.querySelector('.json-editor textarea.editor-input')
  if (!editor) {
    issues.push('missing .json-editor textarea.editor-input')
  } else {
    const box = editor.getBoundingClientRect()
    if (editor.disabled || editor.readOnly) {
      issues.push('ConfigJsonEditor textarea is not editable')
    }
    if (box.width <= 0 || box.height <= 0) {
      issues.push('ConfigJsonEditor textarea has zero layout size')
    }
    if (editor.getAttribute('wrap') !== 'off') {
      issues.push('ConfigJsonEditor textarea does not preserve wrap="off"')
    }
  }
  const legacyText = dialog.textContent ?? ''
  if (legacyText.includes('Indented preview') || legacyText.includes('Edit original')) {
    issues.push('legacy read-only preview toggle text is still present in ConfigDialog')
  }
  return issues
}

async function waitForGone(page, selector) {
  await page.waitForFunction((sel) => !document.querySelector(sel), selector, { timeout: WAIT_MS })
}

async function closeConfigDialog(page, problems) {
  if ((await page.locator(CONFIG_DIALOG).count()) === 0) return
  await page.keyboard.press('Escape')
  try {
    await waitForGone(page, CONFIG_DIALOG)
    return
  } catch {
    // Fall through to the explicit close button below.
  }
  if ((await page.locator(`${CONFIG_DIALOG} .close-btn`).count()) > 0) {
    await page.click(`${CONFIG_DIALOG} .close-btn`)
    try {
      await waitForGone(page, CONFIG_DIALOG)
      return
    } catch {
      // Fall through to record the failure.
    }
  }
  problems.push('config dialog did not close')
}

// Configuration dialog: subscription bar stays aligned on wide windows, wraps cleanly on narrow
// windows without overlap or overflow, and JSON mode uses one editable ConfigJsonEditor textarea.
async function checkConfigLayout(page, problems) {
  const originalViewport = page.viewportSize()
  const fixtureInstalled = await page.evaluate(installConfigLayoutFixture)
  try {
    const wideViewport = { width: CONFIG_VIEWPORTS[0].width, height: CONFIG_VIEWPORTS[0].height }
    await page.setViewportSize(wideViewport)
    await page.click(CONFIG_BUTTON)
    await page.waitForSelector(CONFIG_DIALOG, { timeout: WAIT_MS })
    await waitForGone(page, '.config-dialog .loading-pane')

    for (const vp of CONFIG_VIEWPORTS) {
      await page.setViewportSize({ width: vp.width, height: vp.height })
      await page.waitForTimeout(CONFIG_SETTLE_MS)
      const report = await page.evaluate(measureConfigGeometry, {
        wide: vp.wide,
        maxDialogWidth: CONFIG_DIALOG_MAX_WIDTH_PX,
        tolerance: CONFIG_LAYOUT_TOLERANCE_PX,
        centerlineTolerance: CONFIG_CENTERLINE_TOLERANCE_PX,
      })
      if (fixtureInstalled) {
        if (!report.hasSubscription) {
          problems.push(`config layout (${vp.name}): subscription bar did not mount for fixture`)
        } else if (!report.hasResets) {
          problems.push(`config layout (${vp.name}): subscription reset group (.sub-resets) did not mount`)
        }
      }
      for (const issue of report.issues) {
        problems.push(`config layout (${vp.name}): ${issue}`)
      }
      if (vp.name === 'wide' || vp.name === 'narrow-360') {
        await page.screenshot({ path: join(OUT, `config-${vp.name}.png`) })
      }
    }

    await page.setViewportSize(wideViewport)
    await page.waitForTimeout(CONFIG_SETTLE_MS)
    await page.click(`${CONFIG_DIALOG} [role="radio"]:has-text("JSON")`)
    await page.waitForSelector(CONFIG_JSON_INPUT, { timeout: WAIT_MS })
    await page.waitForTimeout(CONFIG_SETTLE_MS)
    const editorIssues = await page.evaluate(measureConfigJsonEditor)
    for (const issue of editorIssues) {
      problems.push(`config editor: ${issue}`)
    }
  } finally {
    if (fixtureInstalled) {
      await page.evaluate(restoreConfigLayoutFixture).catch(() => undefined)
    }
    await closeConfigDialog(page, problems)
    if (originalViewport) {
      await page.setViewportSize(originalViewport)
      await page.waitForTimeout(CONFIG_SETTLE_MS)
    }
  }
}

const passed = await withMockPage(async (page, problems, { restartServer }) => {
  await scenarios(page, problems)
  await shellScenario(page, problems)
  await splitComposerScenario(page, problems)
  await splitFocusScenario(page, problems)
  await sidebarTodoScenario(page, problems)
  await sidebarSizingScenario(page, problems)
  await keyRotatedScenario(page, problems, restartServer)
})
console.log(passed ? `smoke passed, screenshots in ${OUT}` : 'smoke found problems')
process.exit(passed ? 0 : 1)
