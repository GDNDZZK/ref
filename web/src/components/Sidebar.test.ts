import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import { info } from '../model/testMessages.ts'
import type { Todo, UpdateStatusInfo } from '../proto/generated'
import { useDialogsStore } from '../stores/dialogs.ts'
import { useLayoutStore } from '../stores/layout.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import { useUpdateStore } from '../stores/update.ts'
import { STORAGE_KEY } from '../settings/model.ts'
import type { RefApi } from '../net/api.ts'
import { metrics } from '../theme/generated/theme.ts'
import { assignRootColors, ROOT_PALETTE } from '../theme/agentColor.ts'
import Sidebar from './Sidebar.vue'

let pinia = createPinia()
const originalInnerWidth = window.innerWidth
const mounted: VueWrapper[] = []

beforeEach(() => {
  localStorage.clear()
  pinia = createPinia()
  setActivePinia(pinia)
})
afterEach(() => {
  mounted.splice(0).forEach((wrapper) => wrapper.unmount())
  vi.useRealTimers()
  Object.defineProperty(window, 'innerWidth', {
    writable: true,
    value: originalInnerWidth,
  })
  document.body.innerHTML = ''
})

function mountSidebar() {
  const workspace = useWorkspaceStore()
  workspace.onFrame({
    kind: 'sessions',
    sessions: [
      info({ id: 's1', name: 'alpha', title: '' }),
      info({ id: 's2', name: 'beta', title: '', created_at: 2, attached: 0 }),
      info({ id: 's3', name: 'gamma', title: '', created_at: 3, attached: 0 }),
    ],
  })
  const wrapper = mount(Sidebar, {
    attachTo: document.body,
    global: { plugins: [pinia, createAppI18n(['en'])] },
  })
  mounted.push(wrapper)
  return { workspace, wrapper }
}

const marked = (wrapper: ReturnType<typeof mountSidebar>['wrapper']) =>
  wrapper.findAll('.running .row.current .title').map((title) => title.text())

describe('Sidebar', () => {
  it('marks the focused tile in split view, not the session split view returns to', async () => {
    const { workspace, wrapper } = mountSidebar()
    workspace.currentId = 's1'
    workspace.mode = 'split'
    await nextTick()
    expect(marked(wrapper)).toEqual([])

    workspace.focusTile('s2')
    await nextTick()
    expect(marked(wrapper)).toEqual(['beta'])

    workspace.focusTile('s3')
    await nextTick()
    expect(marked(wrapper)).toEqual(['gamma'])
  })
  it('colors child tile-bars consistently with assignRootColors and leaves root tile-bars neutral in split view', async () => {
    const { workspace, wrapper } = mountSidebar()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 'fg', name: 'foreground', parent: null, attached: 1, created_at: 1 }),
        info({ id: 'r1', name: 'root-one', parent: null, attached: 0, created_at: 2 }),
        info({ id: 'c1a', name: 'child-1a', parent: 'r1', attached: 0, created_at: 3 }),
        info({ id: 'c1b', name: 'child-1b', parent: 'c1a', attached: 0, created_at: 4 }),
        info({ id: 'r2', name: 'root-two', parent: null, attached: 0, created_at: 5 }),
        info({ id: 'c2', name: 'child-2', parent: 'r2', attached: 0, created_at: 6 }),
      ],
    })
    workspace.currentId = 'fg'
    workspace.mode = 'split'
    await nextTick()

    const rows = wrapper.findAll('.running .row')
    expect(rows).toHaveLength(6)
    expect(rows[0]!.find('.tile-bar').exists()).toBe(false)

    const expected = assignRootColors(['r1', 'r2'])
    const color1 = expected.get('r1')!
    const color2 = expected.get('r2')!
    expect(color1).not.toBe(color2)
    expect(ROOT_PALETTE).toContain(color1)
    expect(ROOT_PALETTE).toContain(color2)

    const root1Bar = rows[1]!.get('.tile-bar')
    const child1aBar = rows[2]!.get('.tile-bar')
    const child1bBar = rows[3]!.get('.tile-bar')
    const root2Bar = rows[4]!.get('.tile-bar')
    const child2Bar = rows[5]!.get('.tile-bar')

    expect(root1Bar.attributes('style')).toBeUndefined()
    expect(root2Bar.attributes('style')).toBeUndefined()
    expect(child1aBar.attributes('style')).toContain(color1)
    expect(child1bBar.attributes('style')).toContain(color1)
    expect(child2Bar.attributes('style')).toContain(color2)
    expect(child1aBar.attributes('style')).toBe(child1bBar.attributes('style'))
    expect(child1aBar.attributes('style')).not.toBe(child2Bar.attributes('style'))
  })
  it('detaches the active session when clicking the already-current row in single view', async () => {
    const { workspace, wrapper } = mountSidebar()
    const detachSpy = vi.spyOn(workspace, 'detachCurrent').mockResolvedValue(undefined)
    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
    workspace.currentId = 's1'
    await nextTick()

    const rows = wrapper.findAll('.running .row')
    await rows[0]!.trigger('click')
    expect(detachSpy).toHaveBeenCalledTimes(1)
    expect(openSpy).not.toHaveBeenCalled()

    await rows[1]!.trigger('click')
    expect(openSpy).toHaveBeenCalledWith('s2')
  })

  it('focuses on first click and unfocuses on second click in split mode unless zoomed', async () => {
    const { workspace, wrapper } = mountSidebar()
    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
    const focusSpy = vi.spyOn(workspace, 'focusTile')
    workspace.currentId = 's1'
    workspace.mode = 'split'
    await nextTick()

    const rows = wrapper.findAll('.running .row')
    await rows[1]!.trigger('click')
    await nextTick()
    expect(workspace.focusedId).toBe('s2')
    expect(marked(wrapper)).toEqual(['beta'])
    expect(focusSpy).toHaveBeenLastCalledWith('s2')
    expect(openSpy).not.toHaveBeenCalled()

    await rows[1]!.trigger('click')
    await nextTick()
    expect(workspace.focusedId).toBeUndefined()
    expect(marked(wrapper)).toEqual([])
    expect(focusSpy).toHaveBeenLastCalledWith(undefined)
    expect(openSpy).not.toHaveBeenCalled()

    await rows[1]!.trigger('click')
    await nextTick()
    workspace.zoomTile('s2')
    await nextTick()
    focusSpy.mockClear()
    await rows[1]!.trigger('click')
    await nextTick()
    expect(workspace.focusedId).toBe('s2')
    expect(focusSpy).toHaveBeenLastCalledWith('s2')
    expect(openSpy).not.toHaveBeenCalled()
  })

  it('shows Move to background in context menu only for the current row in single view', async () => {
    const { workspace, wrapper } = mountSidebar()
    const detachSpy = vi.spyOn(workspace, 'detachCurrent').mockResolvedValue(undefined)
    workspace.currentId = 's1'
    await nextTick()

    const rows = wrapper.findAll('.running .row')
    await rows[0]!.trigger('contextmenu')
    const currentMenu = [...document.body.querySelectorAll('[role="menuitem"]')].map((el) =>
      el.textContent?.trim(),
    )
    expect(currentMenu).toEqual(['Pin', 'Rename', 'Move to background', 'Filter spawned history', 'Close'])
    ;(document.body.querySelectorAll('[role="menuitem"]')[2] as HTMLElement).click()
    expect(detachSpy).toHaveBeenCalledTimes(1)
    await nextTick()

    await rows[1]!.trigger('contextmenu')
    const otherMenu = [...document.body.querySelectorAll('[role="menuitem"]')].map((el) =>
      el.textContent?.trim(),
    )
    expect(otherMenu).toEqual(['Pin', 'Rename', 'Filter spawned history', 'Close'])
  })

  it('confirms before closing a busy session and closes an idle session directly', async () => {
    const { workspace, wrapper } = mountSidebar()
    const dialogs = useDialogsStore()
    const closeSpy = vi.spyOn(workspace, 'closeSession').mockResolvedValue(undefined)
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 's1', name: 'busy-one', status: { state: 'busy' } }),
        info({ id: 's2', name: 'idle-one', created_at: 2 }),
      ],
    })
    await nextTick()

    const closeButtons = wrapper.findAll('.running .row button.close')
    await closeButtons[0]!.trigger('click')
    expect(dialogs.current).toEqual({ kind: 'closeSession', sessionId: 's1' })
    expect(closeSpy).not.toHaveBeenCalled()

    dialogs.close()
    await closeButtons[1]!.trigger('click')
    expect(dialogs.current).toBeUndefined()
    expect(closeSpy).toHaveBeenCalledWith('s2')
  })

  it('displays session title over peer name and renames title inline', async () => {
    const { workspace, wrapper } = mountSidebar()
    const renameSpy = vi.spyOn(workspace, 'renameSession').mockResolvedValue(undefined)
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 's1', name: 'alpha-peer', title: 'Fix parser', cwd: '/work/proj' }),
        info({ id: 's2', name: 'beta-peer', title: '', cwd: '/work/proj', created_at: 2 }),
      ],
    })
    await nextTick()

    const rows = wrapper.findAll('.running .row')
    expect(rows.map((row) => row.get('.title').text())).toEqual(['Fix parser', 'beta-peer'])
    expect(rows[0]!.get('.subtitle').text()).toBe('proj · alpha-peer')

    await rows[0]!.get('.title').trigger('dblclick')
    await nextTick()
    const input = rows[0]!.get('input.edit')
    expect((input.element as HTMLInputElement).value).toBe('Fix parser')
    await input.trigger('keydown', { key: 'Enter' })
    expect(renameSpy).not.toHaveBeenCalled()

    await rows[0]!.get('.title').trigger('dblclick')
    await nextTick()
    const editInput = rows[0]!.get('input.edit')
    await editInput.setValue('New title')
    await editInput.trigger('keydown', { key: 'Enter' })
    expect(renameSpy).toHaveBeenCalledWith('s1', 'New title')
  })

  describe('Todo section', () => {
    const todos = (...statuses: Todo['status'][]): Todo[] =>
      statuses.map((status, index) => ({ content: `step ${index + 1}`, status }))

    function mountWithTodos() {
      const { workspace, wrapper } = mountSidebar()
      const sessions = (first: Todo[], second: Todo[]) => [
        info({ id: 's1', name: 'alpha', todos: first }),
        info({ id: 's2', name: 'beta', created_at: 2, attached: 0, todos: second }),
      ]
      workspace.onFrame({
        kind: 'sessions',
        sessions: sessions(todos('completed', 'in_progress', 'pending', 'cancelled'), []),
      })
      workspace.currentId = 's1'
      return { workspace, wrapper, sessions }
    }

    it('lists the todos of the session on screen with done/total, cancelled counted in neither', async () => {
      const { wrapper } = mountWithTodos()
      await nextTick()
      const section = wrapper.get('.todo-section')
      expect(section.get('.heading').text()).toBe('Todo 1/3')
      expect(section.findAll('.todo').map((row) => row.text())).toEqual([
        'step 1',
        'step 2',
        'step 3',
        'step 4',
      ])
    })

    it('is hidden while the session has no todos', async () => {
      const { workspace, wrapper } = mountWithTodos()
      workspace.currentId = 's2'
      await nextTick()
      expect(wrapper.find('.todo-section').exists()).toBe(false)
    })

    it('follows the focused tile in split view', async () => {
      const { workspace, wrapper, sessions } = mountWithTodos()
      workspace.onFrame({
        kind: 'sessions',
        sessions: sessions(todos('completed', 'in_progress'), todos('pending', 'pending', 'pending')),
      })
      workspace.mode = 'split'
      workspace.focusTile('s2')
      await nextTick()
      expect(wrapper.get('.todo-section .heading').text()).toBe('Todo 0/3')
    })

    it('updates when the list changes', async () => {
      const { workspace, wrapper, sessions } = mountWithTodos()
      await nextTick()
      workspace.onFrame({
        kind: 'sessions',
        sessions: sessions(todos('completed', 'completed', 'completed'), []),
      })
      await nextTick()
      expect(wrapper.get('.todo-section .heading').text()).toBe('Todo 3/3')
    })
  })

  describe('restore card', () => {
    it('lists the offered sessions above Running and keeps them outside the fold', async () => {
      const { workspace, wrapper } = mountSidebar()
      expect(wrapper.find('.restore-card').exists()).toBe(false)

      const first = info({ id: 'o1', name: 'parser-fix', title: 'Fix the failing parser test' })
      const second = info({ id: 'o2', name: 'review-api', title: '' })
      workspace.restoreOffer = {
        sessions: [
          { info: first, interrupted: true },
          { info: second, interrupted: false },
        ],
        viewed: 'o1',
      }
      await nextTick()

      const card = wrapper.get('.lists .restore-card')
      const names = card.findAll('.session .name').map((name) => name.text())
      const states = card.findAll('.session .state').map((state) => state.text())
      expect(card.get('h3.title').text()).toBe('Restore 2 sessions from last time?')
      expect(names).toEqual(['Fix the failing parser test', 'review-api'])
      expect(states).toEqual(['Interrupted', 'Idle'])
      expect(wrapper.find('.running-slot .restore-card').exists()).toBe(false)

      // The card is not part of the list that folds away.
      useLayoutStore().toggleSidebarRunning()
      await nextTick()
      expect(wrapper.get('.running-slot').attributes('inert')).toBeDefined()
      expect(card.attributes('inert')).toBeUndefined()

      workspace.restoreOffer = undefined
      await nextTick()
      expect(wrapper.find('.restore-card').exists()).toBe(false)
    })

    it('names five sessions at most and counts the rest', async () => {
      const { workspace, wrapper } = mountSidebar()
      workspace.restoreOffer = {
        sessions: Array.from({ length: 7 }, (_, index) => ({
          info: info({ id: `o${index + 1}`, name: `session-${index + 1}`, title: '' }),
          interrupted: false,
        })),
      }
      await nextTick()

      const card = wrapper.get('.lists .restore-card')
      expect(card.get('h3.title').text()).toBe('Restore 7 sessions from last time?')
      const names = card.findAll('.session .name').map((name) => name.text())
      expect(names).toEqual(['session-1', 'session-2', 'session-3', 'session-4', 'session-5'])
      expect(card.get('.more').text()).toBe('and 2 more')
    })

    it('answers the offer with Restore or Ignore, one answer at a time', async () => {
      const { workspace, wrapper } = mountSidebar()
      const answer = vi.spyOn(workspace, 'answerRestore').mockResolvedValue(undefined)
      workspace.restoreOffer = {
        sessions: [{ info: info({ id: 'o1', name: 'parser-fix' }), interrupted: true }],
      }
      await nextTick()

      const buttons = wrapper.get('.lists .restore-card').findAll('button')
      expect(buttons.map((button) => button.text())).toEqual(['Restore', 'Ignore'])
      await buttons[0]!.trigger('click')
      expect(answer).toHaveBeenLastCalledWith(true)
      await buttons[1]!.trigger('click')
      expect(answer).toHaveBeenLastCalledWith(false)

      workspace.answeringRestore = true
      await nextTick()
      expect(buttons[0]!.attributes('disabled')).toBeDefined()
      expect(buttons[1]!.attributes('disabled')).toBeDefined()
    })
  })

  it('marks sidebar content inert while collapsed so Tab skips hidden controls', async () => {
    const { wrapper } = mountSidebar()
    const layout = useLayoutStore()
    if (!layout.sidebarVisible) layout.toggleSidebar()
    await nextTick()
    expect(wrapper.get('.content').attributes('inert')).toBeUndefined()

    layout.toggleSidebar()
    await nextTick()
    expect(wrapper.get('.content').attributes('inert')).toBeDefined()
  })

  it('resizes the sidebar by dragging, clamps to viewport/bounds, persists, and resets on double-click', async () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1000 })
    const { wrapper } = mountSidebar()
    const layout = useLayoutStore()
    if (!layout.sidebarVisible) layout.toggleSidebar()
    await nextTick()

    const aside = wrapper.get('aside.sidebar')
    expect(aside.attributes('style')).toContain(`--sidebar-width: ${metrics.sidebarWidth}px`)
    const handle = wrapper.get('.resize-handle')

    await handle.trigger('pointerdown', { button: 0, pointerId: 1, clientX: metrics.sidebarWidth })
    expect(aside.classes()).toContain('resizing')
    await handle.trigger('pointermove', { pointerId: 1, clientX: 350 })
    await nextTick()
    expect(layout.sidebarWidth).toBe(350)
    expect(aside.attributes('style')).toContain('--sidebar-width: 350px')
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({ sidebarWidth: 350 })

    // Clamped to min (210) and max (min(480, 1000 * 0.45) = 450).
    await handle.trigger('pointermove', { pointerId: 1, clientX: 800 })
    await nextTick()
    expect(layout.sidebarWidth).toBe(450)
    await handle.trigger('pointermove', { pointerId: 1, clientX: 50 })
    await nextTick()
    expect(layout.sidebarWidth).toBe(metrics.sidebarMinWidth)

    await handle.trigger('pointerup', { pointerId: 1 })
    expect(aside.classes()).not.toContain('resizing')

    // Double-click resets back to default sidebarWidth.
    await handle.trigger('dblclick')
    await nextTick()
    expect(layout.sidebarWidth).toBe(metrics.sidebarWidth)
    expect(aside.attributes('style')).toContain(`--sidebar-width: ${metrics.sidebarWidth}px`)

    // Collapsed or narrow drawer hides the resize handle and omits inline wide width.
    layout.toggleSidebar()
    await nextTick()
    expect(wrapper.find('.resize-handle').exists()).toBe(false)

    layout.narrow = true
    layout.toggleSidebar()
    await nextTick()
    expect(wrapper.find('.resize-handle').exists()).toBe(false)
    expect(aside.attributes('style')).toBeUndefined()
  })

  it('resets resizing state on lostpointercapture and when hidden or switched to narrow mid-drag', async () => {
    const { wrapper } = mountSidebar()
    const layout = useLayoutStore()
    if (!layout.sidebarVisible) layout.toggleSidebar()
    await nextTick()

    const aside = wrapper.get('aside.sidebar')
    await wrapper.get('.resize-handle').trigger('pointerdown', { button: 0, pointerId: 1, clientX: 264 })
    expect(aside.classes()).toContain('resizing')
    await wrapper.get('.resize-handle').trigger('lostpointercapture', { pointerId: 1 })
    expect(aside.classes()).not.toContain('resizing')

    // Unmounting the handle mid-drag (collapsing or narrow mode) clears resizing immediately.
    await wrapper.get('.resize-handle').trigger('pointerdown', { button: 0, pointerId: 2, clientX: 264 })
    expect(aside.classes()).toContain('resizing')
    layout.toggleSidebar()
    await nextTick()
    expect(aside.classes()).not.toContain('resizing')
    layout.toggleSidebar()
    await nextTick()
    expect(aside.classes()).not.toContain('resizing')

    await wrapper.get('.resize-handle').trigger('pointerdown', { button: 0, pointerId: 3, clientX: 264 })
    expect(aside.classes()).toContain('resizing')
    layout.narrow = true
    await nextTick()
    expect(aside.classes()).not.toContain('resizing')
  })

  it('toggles Todo, Running, and History sections, persists state, and keeps resize working', async () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1200 })
    const { workspace, wrapper } = mountSidebar()
    const layout = useLayoutStore()
    if (!layout.sidebarVisible) layout.toggleSidebar()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 's1', name: 'alpha', todos: [{ content: 'step 1', status: 'pending' }] })],
    })
    workspace.currentId = 's1'
    await nextTick()

    const toggles = wrapper.findAll('button.section-toggle')
    expect(toggles).toHaveLength(3)
    const [todoToggle, runningToggle, historyToggle] = toggles as [
      (typeof toggles)[number],
      (typeof toggles)[number],
      (typeof toggles)[number],
    ]
    const todoBody = wrapper.get('.todo-body')
    const runningSlot = wrapper.get('.running-slot')
    const historySlot = wrapper.get('.history-slot')
    const lists = wrapper.get('.lists')

    expect(todoToggle.attributes('aria-expanded')).toBe('true')
    expect(runningToggle.attributes('aria-expanded')).toBe('true')
    expect(historyToggle.attributes('aria-expanded')).toBe('true')
    expect(todoBody.attributes('inert')).toBeUndefined()
    expect(runningSlot.attributes('inert')).toBeUndefined()
    expect(historySlot.attributes('inert')).toBeUndefined()
    expect(lists.classes()).not.toContain('history-collapsed')

    await todoToggle.trigger('click')
    expect(todoToggle.attributes('aria-expanded')).toBe('false')
    expect(todoBody.attributes('inert')).toBeDefined()
    expect(todoBody.classes()).not.toContain('open')
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({ sidebarTodoExpanded: false })

    await runningToggle.trigger('click')
    expect(runningToggle.attributes('aria-expanded')).toBe('false')
    expect(runningSlot.attributes('inert')).toBeDefined()
    expect(runningSlot.classes()).not.toContain('open')
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({ sidebarRunningExpanded: false })

    await historyToggle.trigger('click')
    expect(historyToggle.attributes('aria-expanded')).toBe('false')
    expect(historySlot.attributes('inert')).toBeDefined()
    expect(historySlot.classes()).not.toContain('open')
    expect(lists.classes()).toContain('history-collapsed')
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({ sidebarHistoryExpanded: false })

    // Resizing still works when sections are collapsed, and double-click resets width.
    const handle = wrapper.get('.resize-handle')
    await handle.trigger('pointerdown', { button: 0, pointerId: 4, clientX: metrics.sidebarWidth })
    await handle.trigger('pointermove', { pointerId: 4, clientX: 320 })
    await handle.trigger('pointerup', { pointerId: 4 })
    expect(layout.sidebarWidth).toBe(320)
    await handle.trigger('dblclick')
    expect(layout.sidebarWidth).toBe(metrics.sidebarWidth)

    // Expand History back and verify class + inert clear.
    await historyToggle.trigger('click')
    expect(historyToggle.attributes('aria-expanded')).toBe('true')
    expect(historySlot.attributes('inert')).toBeUndefined()
    expect(lists.classes()).not.toContain('history-collapsed')
  })

  describe('running session long-press reorder', () => {
    it('still opens/detaches on a short click without triggering drag', async () => {
      vi.useFakeTimers()
      const { workspace, wrapper } = mountSidebar()
      const detachSpy = vi.spyOn(workspace, 'detachCurrent').mockResolvedValue(undefined)
      const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
      workspace.currentId = 's1'
      await nextTick()

      const rows = wrapper.findAll('.running .row')
      await rows[1]!.trigger('pointerdown', { button: 0, pointerId: 1, clientX: 40, clientY: 100 })
      vi.advanceTimersByTime(100)
      await rows[1]!.trigger('pointerup', { pointerId: 1, clientX: 40, clientY: 100 })
      await rows[1]!.trigger('click')
      expect(rows[1]!.classes()).not.toContain('dragging')
      expect(openSpy).toHaveBeenCalledWith('s2')
      expect(detachSpy).not.toHaveBeenCalled()
    })

    it('cancels the hold timer when moving more than 6px before 280ms', async () => {
      vi.useFakeTimers()
      const { workspace, wrapper } = mountSidebar()
      await nextTick()

      const row = wrapper.findAll('.running .row')[0]!
      await row.trigger('pointerdown', { button: 0, pointerId: 1, clientX: 40, clientY: 100 })
      await row.trigger('pointermove', { pointerId: 1, clientX: 40, clientY: 108 })
      vi.advanceTimersByTime(300)
      await nextTick()
      expect(row.classes()).not.toContain('dragging')
      await row.trigger('pointermove', { pointerId: 1, clientX: 40, clientY: 240 })
      expect(workspace.live.map((s) => s.id)).toEqual(['s1', 's2', 's3'])
    })

    it('reorders rows after holding >=280ms, persists to localStorage, and suppresses click on drop', async () => {
      vi.useFakeTimers()
      const { workspace, wrapper } = mountSidebar()
      const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
      const detachSpy = vi.spyOn(workspace, 'detachCurrent').mockResolvedValue(undefined)
      workspace.currentId = 's1'
      await nextTick()

      const firstRow = wrapper.findAll('.running .row')[0]!
      await firstRow.trigger('pointerdown', { button: 0, pointerId: 1, clientX: 40, clientY: 100 })
      vi.advanceTimersByTime(280)
      await nextTick()
      expect(firstRow.classes()).toContain('dragging')

      const stride = metrics.sidebarRowHeight + 2
      await firstRow.trigger('pointermove', { pointerId: 1, clientX: 40, clientY: 100 + stride * 2 })
      await nextTick()
      expect(workspace.live.map((s) => s.id)).toEqual(['s2', 's3', 's1'])
      expect(wrapper.findAll('.running .row .title').map((t) => t.text())).toEqual(['beta', 'gamma', 'alpha'])
      expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({
        sidebarRunningOrder: ['s2', 's3', 's1'],
      })

      await firstRow.trigger('pointerup', { pointerId: 1, clientX: 40, clientY: 100 + stride * 2 })
      await firstRow.trigger('click')
      expect(firstRow.classes()).not.toContain('dragging')
      expect(openSpy).not.toHaveBeenCalled()
      expect(detachSpy).not.toHaveBeenCalled()
    })

    it('cleans up dragging state on pointercancel, lostpointercapture, and section collapse', async () => {
      vi.useFakeTimers()
      const { wrapper } = mountSidebar()
      const layout = useLayoutStore()
      await nextTick()

      const row = wrapper.findAll('.running .row')[0]!
      await row.trigger('pointerdown', { button: 0, pointerId: 1, clientX: 40, clientY: 100 })
      vi.advanceTimersByTime(280)
      await nextTick()
      expect(row.classes()).toContain('dragging')
      await row.trigger('pointercancel', { pointerId: 1 })
      await nextTick()
      expect(row.classes()).not.toContain('dragging')

      await row.trigger('pointerdown', { button: 0, pointerId: 2, clientX: 40, clientY: 100 })
      vi.advanceTimersByTime(280)
      await nextTick()
      expect(row.classes()).toContain('dragging')
      await row.trigger('lostpointercapture', { pointerId: 2 })
      await nextTick()
      expect(row.classes()).not.toContain('dragging')

      await row.trigger('pointerdown', { button: 0, pointerId: 3, clientX: 40, clientY: 100 })
      vi.advanceTimersByTime(280)
      await nextTick()
      expect(row.classes()).toContain('dragging')
      layout.toggleSidebarRunning()
      await nextTick()
      expect(row.classes()).not.toContain('dragging')
    })

    it('clears .dragging and any pending .session-move class on drag end', async () => {
      vi.useFakeTimers()
      const origGetComputedStyle = window.getComputedStyle.bind(window)
      const styleSpy = vi.spyOn(window, 'getComputedStyle').mockImplementation((el, pseudo) => {
        if (el instanceof HTMLElement && el.classList.contains('session-move')) {
          return {
            ...origGetComputedStyle(el, pseudo),
            transitionProperty: 'transform',
            transitionDuration: '0.2s',
            transitionDelay: '0s',
            animationDuration: '0s',
            animationDelay: '0s',
          } as CSSStyleDeclaration
        }
        return origGetComputedStyle(el, pseudo)
      })
      const origRect = HTMLElement.prototype.getBoundingClientRect
      const rectSpy = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
        this: HTMLElement,
      ) {
        if (this.classList.contains('row') && this.parentElement?.classList.contains('running')) {
          const rows = [...this.parentElement.querySelectorAll(':scope > .row')]
          const idx = rows.indexOf(this)
          const stride = metrics.sidebarRowHeight + 2
          const top = Math.max(0, idx) * stride
          return {
            top,
            left: 0,
            x: 0,
            y: top,
            width: 248,
            height: metrics.sidebarRowHeight,
            right: 248,
            bottom: top + metrics.sidebarRowHeight,
            toJSON: () => ({}),
          } as DOMRect
        }
        return origRect.call(this)
      })
      try {
        const workspace = useWorkspaceStore()
        workspace.onFrame({
          kind: 'sessions',
          sessions: [
            info({ id: 's1', name: 'alpha' }),
            info({ id: 's2', name: 'beta', created_at: 2, attached: 0 }),
            info({ id: 's3', name: 'gamma', created_at: 3, attached: 0 }),
          ],
        })
        const wrapper = mount(Sidebar, {
          attachTo: document.body,
          global: {
            plugins: [pinia, createAppI18n(['en'])],
            stubs: { TransitionGroup: false },
          },
        })
        mounted.push(wrapper)

        const firstRow = wrapper.findAll('.running .row')[0]!
        await firstRow.trigger('pointerdown', { button: 0, pointerId: 1, clientX: 40, clientY: 20 })
        vi.advanceTimersByTime(280)
        await nextTick()
        expect(firstRow.classes()).toContain('dragging')

        const stride = metrics.sidebarRowHeight + 2
        await firstRow.trigger('pointermove', { pointerId: 1, clientX: 40, clientY: 20 + stride })
        await nextTick()
        expect(workspace.live.map((s) => s.id)).toEqual(['s2', 's1', 's3'])
        expect(wrapper.findAll('.running .row').map((r) => r.classes())).toContainEqual(
          expect.arrayContaining(['dragging', 'session-move']),
        )

        await firstRow.trigger('pointerup', { pointerId: 1, clientX: 40, clientY: 20 + stride })
        await nextTick()
        expect(wrapper.findAll('.running .row.dragging')).toHaveLength(0)
        expect(wrapper.findAll('.running .row.session-move')).toHaveLength(0)
      } finally {
        rectSpy.mockRestore()
        styleSpy.mockRestore()
      }
    })
  })

  describe('vertical section resizers', () => {
    function mockVerticalRects(heights: { body: number; lists: number; todo: number; running: number }) {
      const origRect = HTMLElement.prototype.getBoundingClientRect
      return vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
        this: HTMLElement,
      ) {
        const makeRect = (height: number): DOMRect =>
          ({
            top: 0,
            left: 0,
            x: 0,
            y: 0,
            width: 248,
            height,
            right: 248,
            bottom: height,
            toJSON: () => ({}),
          }) as DOMRect
        if (this.classList.contains('body')) return makeRect(heights.body)
        if (this.classList.contains('lists')) return makeRect(heights.lists)
        if (this.classList.contains('todo-slot')) return makeRect(heights.todo)
        if (this.classList.contains('running-slot')) return makeRect(heights.running)
        return origRect.call(this)
      })
    }

    it('drags Todo<->Running and Running<->History resizers, clamps, persists, and resets on double-click', async () => {
      const rectSpy = mockVerticalRects({ body: 600, lists: 440, todo: 120, running: 160 })
      try {
        const { workspace, wrapper } = mountSidebar()
        const layout = useLayoutStore()
        if (!layout.sidebarVisible) layout.toggleSidebar()
        workspace.onFrame({
          kind: 'sessions',
          sessions: [info({ id: 's1', name: 'alpha', todos: [{ content: 'step 1', status: 'pending' }] })],
        })
        workspace.currentId = 's1'
        await nextTick()

        const aside = wrapper.get('aside.sidebar')
        const splitters = wrapper.findAll('.section-resizer[role="separator"][aria-orientation="horizontal"]')
        expect(splitters).toHaveLength(2)
        const [todoSplitter, runningSplitter] = splitters as [
          (typeof splitters)[number],
          (typeof splitters)[number],
        ]

        // Drag Todo <-> Running from auto (measured 120px) down by 80px -> 200px.
        await todoSplitter.trigger('pointerdown', { button: 0, pointerId: 1, clientY: 120 })
        expect(aside.classes()).toContain('resizing-sections')
        expect(todoSplitter.classes()).toContain('active')
        await todoSplitter.trigger('pointermove', { pointerId: 1, clientY: 200 })
        await nextTick()
        expect(layout.sidebarTodoHeight).toBe(200)
        expect(wrapper.get('.todo-slot').classes()).toContain('custom-height')
        expect(wrapper.get('.todo-slot').attributes('style')).toContain('--todo-height: 200px')
        expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({ sidebarTodoHeight: 200 })

        // Clamps to min (66px) and max (600 - (28*2 + 6 + 56 + 6 + 32 + 4 + 44) = 396px).
        await todoSplitter.trigger('pointermove', { pointerId: 1, clientY: -200 })
        expect(layout.sidebarTodoHeight).toBe(66)
        await todoSplitter.trigger('pointermove', { pointerId: 1, clientY: 900 })
        expect(layout.sidebarTodoHeight).toBe(396)
        await todoSplitter.trigger('pointerup', { pointerId: 1 })
        expect(aside.classes()).not.toContain('resizing-sections')

        // Double-click resets Todo height back to 0 (auto).
        await todoSplitter.trigger('dblclick')
        await nextTick()
        expect(layout.sidebarTodoHeight).toBe(0)
        expect(wrapper.get('.todo-slot').classes()).not.toContain('custom-height')

        // Drag Running <-> History from auto (measured 160px) down by 50px -> 210px.
        await runningSplitter.trigger('pointerdown', { button: 0, pointerId: 2, clientY: 300 })
        expect(aside.classes()).toContain('resizing-sections')
        expect(runningSplitter.classes()).toContain('active')
        await runningSplitter.trigger('pointermove', { pointerId: 2, clientY: 350 })
        await nextTick()
        expect(layout.sidebarRunningHeight).toBe(210)
        expect(wrapper.get('.running-slot').classes()).toContain('custom-height')
        expect(wrapper.get('.running-slot').attributes('style')).toContain('--running-height: 210px')
        expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({ sidebarRunningHeight: 210 })

        // Clamps to min (56px) and max (440 - (28*2 + 6 + 32 + 4 + 44) = 298px).
        await runningSplitter.trigger('pointermove', { pointerId: 2, clientY: -100 })
        expect(layout.sidebarRunningHeight).toBe(metrics.sidebarRowHeight)
        await runningSplitter.trigger('pointermove', { pointerId: 2, clientY: 900 })
        expect(layout.sidebarRunningHeight).toBe(298)
        await runningSplitter.trigger('pointerup', { pointerId: 2 })
        expect(aside.classes()).not.toContain('resizing-sections')

        // Double-click resets Running height back to 0 (auto).
        await runningSplitter.trigger('dblclick')
        await nextTick()
        expect(layout.sidebarRunningHeight).toBe(0)
        expect(wrapper.get('.running-slot').classes()).not.toContain('custom-height')
      } finally {
        rectSpy.mockRestore()
      }
    })

    it('works in narrow drawer mode and cleans up drag state on pointercancel, lostpointercapture, and collapse', async () => {
      const rectSpy = mockVerticalRects({ body: 500, lists: 380, todo: 100, running: 140 })
      try {
        const { workspace, wrapper } = mountSidebar()
        const layout = useLayoutStore()
        layout.narrow = true
        layout.toggleSidebar() // opens drawer in narrow mode
        workspace.onFrame({
          kind: 'sessions',
          sessions: [info({ id: 's1', name: 'alpha', todos: [{ content: 'step 1', status: 'pending' }] })],
        })
        workspace.currentId = 's1'
        await nextTick()

        const aside = wrapper.get('aside.sidebar')
        const splitters = wrapper.findAll('.section-resizer')
        expect(splitters).toHaveLength(2)
        const todoSplitter = splitters[0]!
        const runningSplitter = splitters[1]!
        await todoSplitter.trigger('pointerdown', { button: 0, pointerId: 1, clientY: 100 })
        expect(aside.classes()).toContain('resizing-sections')
        await todoSplitter.trigger('pointercancel', { pointerId: 1 })
        expect(aside.classes()).not.toContain('resizing-sections')

        // lostpointercapture clears resizing-sections.
        await runningSplitter.trigger('pointerdown', { button: 0, pointerId: 2, clientY: 200 })
        expect(aside.classes()).toContain('resizing-sections')
        await runningSplitter.trigger('lostpointercapture', { pointerId: 2 })
        expect(aside.classes()).not.toContain('resizing-sections')

        // Collapsing History mid-drag hides Running<->History splitter and cleans up drag state.
        await runningSplitter.trigger('pointerdown', { button: 0, pointerId: 3, clientY: 200 })
        expect(aside.classes()).toContain('resizing-sections')
        layout.toggleSidebarHistory()
        await nextTick()
        expect(aside.classes()).not.toContain('resizing-sections')
        expect(wrapper.findAll('.section-resizer')).toHaveLength(1) // only Todo<->Running remains

        // Collapsing Running as well hides Todo<->Running splitter too.
        layout.toggleSidebarRunning()
        await nextTick()
        expect(wrapper.findAll('.section-resizer')).toHaveLength(0)
      } finally {
        rectSpy.mockRestore()
      }
    })
  })

  describe('smooth VS Code accordion collapse/expand', () => {
    it('keeps custom-height class and CSS height vars when collapsed so height transitions smoothly', async () => {
      const { workspace, wrapper } = mountSidebar()
      const layout = useLayoutStore()
      if (!layout.sidebarVisible) layout.toggleSidebar()
      workspace.onFrame({
        kind: 'sessions',
        sessions: [info({ id: 's1', name: 'alpha', todos: [{ content: 'step 1', status: 'pending' }] })],
      })
      workspace.currentId = 's1'
      layout.setSidebarTodoHeight(140)
      layout.setSidebarRunningHeight(200)
      await nextTick()

      const todoSlot = wrapper.get('.todo-slot')
      const runningSlot = wrapper.get('.running-slot')
      const body = wrapper.get('.body')
      const lists = wrapper.get('.lists')

      expect(todoSlot.classes()).toContain('open')
      expect(todoSlot.classes()).toContain('custom-height')
      expect(runningSlot.classes()).toContain('open')
      expect(runningSlot.classes()).toContain('custom-height')

      // Collapsing Todo and Running keeps custom-height so CSS transitions customHeight <-> collapsed height.
      layout.toggleSidebarTodo()
      layout.toggleSidebarRunning()
      await nextTick()
      expect(todoSlot.classes()).not.toContain('open')
      expect(todoSlot.classes()).toContain('custom-height')
      expect(todoSlot.attributes('style')).toContain('--todo-height: 140px')
      expect(runningSlot.classes()).not.toContain('open')
      expect(runningSlot.classes()).toContain('custom-height')
      expect(runningSlot.attributes('style')).toContain('--running-height: 200px')

      // Expanding Running while collapsing History lets Running fill remaining height cleanly.
      layout.toggleSidebarRunning()
      layout.toggleSidebarHistory()
      await nextTick()
      expect(lists.classes()).toContain('history-collapsed')
      expect(runningSlot.classes()).toContain('open')
      expect(runningSlot.classes()).toContain('custom-height')

      // Expanding Todo and collapsing both Running & History gives Todo .fill to occupy available space.
      layout.toggleSidebarTodo()
      layout.toggleSidebarRunning()
      await nextTick()
      expect(body.classes()).toContain('lists-collapsed')
      expect(todoSlot.classes()).toContain('open')
      expect(todoSlot.classes()).toContain('fill')
    })
  })

  describe('history filter and creator display', () => {
    it('shows creator on HistoryRow, filters via popover, persists settings, and debounces backend re-query', async () => {
      vi.useFakeTimers()
      const { workspace, wrapper } = mountSidebar()
      const layout = useLayoutStore()
      const refreshSpy = vi.spyOn(workspace, 'refreshSidebarHistory').mockResolvedValue(undefined)
      workspace.cwd = '/proj'
      workspace.onFrame({
        kind: 'sessions',
        sessions: [info({ id: 's1', name: 'lead', title: '', cwd: '/proj' })],
      })
      workspace.currentId = 's1'
      workspace.sidebarHistoryLoaded = true
      workspace.sidebarHistory = [
        info({ id: 'h1', name: 'user-hist', title: 'User work', cwd: '/proj', parent: null, live: false }),
        info({ id: 'h2', name: 'child-hist', title: 'Child work', cwd: '/other', parent: 's1', live: false }),
      ]
      workspace.history = workspace.sidebarHistory
      await nextTick()

      // First row shows peer-name without creator; second row displays · ⟲ lead · child-hist.
      const subtitles = wrapper.findAll('.history-row .subtitle').map((el) => el.text())
      expect(subtitles[0]).not.toContain('⟲')
      expect(subtitles[0]).toContain('· user-hist')
      expect(subtitles[1]).toContain('· ⟲ lead · child-hist')
      // Filter button opens popover with All, User-created, and Only current directory.
      const filterBtn = wrapper.get('button.filter-button')
      expect(filterBtn.classes()).not.toContain('active')
      await filterBtn.trigger('click')
      await nextTick()
      const items = [...document.body.querySelectorAll('[role="menuitem"]')]
      expect(items.map((el) => el.textContent?.trim())).toEqual([
        'All',
        'User-created',
        'Only current directory',
      ])

      // Pick User-created: persists, highlights filter button, filters locally, and triggers refreshSidebarHistory.
      ;(items[1] as HTMLElement).click()
      await nextTick()
      expect(layout.sidebarHistoryCreatorFilter).toBe('user')
      expect(filterBtn.classes()).toContain('active')
      expect(wrapper.findAll('.history-row .title').map((el) => el.text())).toEqual(['User work'])
      expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({
        sidebarHistoryCreatorFilter: 'user',
      })
      expect(refreshSpy).toHaveBeenCalledTimes(1)
      // Unfiltered workspace.history stays untouched.
      expect(workspace.history).toHaveLength(2)

      // Switch back to All, then toggle Only current directory.
      await filterBtn.trigger('click')
      await nextTick()
      ;(document.body.querySelectorAll('[role="menuitem"]')[0] as HTMLElement).click()
      await nextTick()
      await filterBtn.trigger('click')
      await nextTick()
      ;(document.body.querySelectorAll('[role="menuitem"]')[2] as HTMLElement).click()
      await nextTick()
      expect(layout.sidebarHistoryCurrentDir).toBe(true)
      expect(wrapper.findAll('.history-row .title').map((el) => el.text())).toEqual(['User work'])
      expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({ sidebarHistoryCurrentDir: true })
      expect(refreshSpy).toHaveBeenCalledTimes(3)

      // Search input debounces 150ms before re-querying backend.
      refreshSpy.mockClear()
      const input = wrapper.get('.search input')
      await input.setValue('User')
      expect(refreshSpy).not.toHaveBeenCalled()
      vi.advanceTimersByTime(150)
      expect(refreshSpy).toHaveBeenCalledTimes(1)
    })

    it('keeps server-matched child rows when sidebarHistorySynced is true even if parent is absent from byId', async () => {
      const { workspace, wrapper } = mountSidebar()
      workspace.sidebarHistoryLoaded = true
      workspace.sidebarHistory = [
        info({ id: 'h_child', name: 'child-only', title: 'Child task', parent: 's_missing', live: false }),
      ]
      workspace.historyQuery = 'OrchestratorRoot'
      workspace.sidebarHistorySynced = true
      await nextTick()
      expect(wrapper.findAll('.history-row .title').map((el) => el.text())).toEqual(['Child task'])
    })

    it('sets ephemeral By <creator> filter from HistoryRow and SidebarRow context menus', async () => {
      const { workspace, wrapper } = mountSidebar()
      const refreshSpy = vi.spyOn(workspace, 'refreshSidebarHistory').mockResolvedValue(undefined)
      workspace.sidebarHistoryLoaded = true
      workspace.sidebarHistory = [
        info({ id: 'h1', name: 'root-h', title: 'Root Hist', parent: null, live: false }),
        info({ id: 'h2', name: 'sub-h', title: 'Sub Hist', parent: 's1', live: false }),
      ]
      await nextTick()

      // Right-click HistoryRow with parent -> Filter history by creator.
      const histRows = wrapper.findAll('.history-row')
      await histRows[1]!.trigger('contextmenu')
      await nextTick()
      const histMenu = [...document.body.querySelectorAll('[role="menuitem"]')]
      expect(histMenu.map((el) => el.textContent?.trim())).toEqual([
        'Pin',
        'Filter history by creator',
        'Filter spawned history',
        'Delete',
      ])
      ;(histMenu[1] as HTMLElement).click()
      await nextTick()
      expect(workspace.historyCreator).toBe('s1')
      expect(wrapper.findAll('.history-row .title').map((el) => el.text())).toEqual(['Sub Hist'])
      expect(refreshSpy).toHaveBeenCalledTimes(1)

      // Filter popover now shows "By alpha" checked.
      await wrapper.get('button.filter-button').trigger('click')
      await nextTick()
      const popoverItems = [...document.body.querySelectorAll('[role="menuitem"]')]
      expect(popoverItems.map((el) => el.textContent?.trim())).toEqual([
        'All',
        'User-created',
        'By alpha',
        'Only current directory',
      ])
      expect(popoverItems[2]!.getAttribute('aria-checked')).toBe('true')
      // Close menu, then right-click SidebarRow s2 -> Filter spawned history.
      ;(popoverItems[0] as HTMLElement).click()
      await nextTick()
      await wrapper.findAll('.running .row')[1]!.trigger('contextmenu')
      await nextTick()
      const runningMenu = [...document.body.querySelectorAll('[role="menuitem"]')]
      const spawnedItem = runningMenu.find((el) => el.textContent?.trim() === 'Filter spawned history')!
      ;(spawnedItem as HTMLElement).click()
      await nextTick()
      expect(workspace.historyCreator).toBe('s2')
      expect(refreshSpy).toHaveBeenCalledTimes(3)
    })
  })

  describe('stash button', () => {
    it('shows stash-20 when 0 groups and stash-count-20 with clamped count when >= 1 groups', async () => {
      const { workspace, wrapper } = mountSidebar()
      const dialogs = useDialogsStore()
      const stashAllSpy = vi.spyOn(workspace, 'stashAll').mockResolvedValue(null)
      const btn = wrapper.get('button.stash-btn')
      expect(btn.find('.stash-count').exists()).toBe(false)
      expect(btn.get('.icon').attributes('data-icon')).toBe('stash-20')

      // Left-click when live > 0 calls stashAll().
      await btn.trigger('click')
      expect(stashAllSpy).toHaveBeenCalledTimes(1)

      // Right-click opens StashDialog.
      await btn.trigger('contextmenu')
      expect(dialogs.current).toEqual({ kind: 'stash' })
      dialogs.close()

      // With >= 1 groups and 0 live sessions, displays stash-count-20 + count and left-click opens StashDialog.
      workspace.onFrame({
        kind: 'groups_changed',
        groups: [{ id: 'g1', name: 'G1', locked: false, created_at: 1, updated_at: 1, members: [] }],
      })
      workspace.onFrame({ kind: 'sessions', sessions: [] })
      await nextTick()
      expect(btn.get('.icon').attributes('data-icon')).toBe('stash-count-20')
      expect(btn.get('.stash-count').text()).toBe('1')
      await btn.trigger('click')
      expect(dialogs.current).toEqual({ kind: 'stash' })

      // > 9 groups clamps to 9+ so it fits inside the 12px icon cavity.
      workspace.onFrame({
        kind: 'groups_changed',
        groups: Array.from({ length: 12 }, (_, idx) => ({
          id: `g${idx}`,
          name: `G${idx}`,
          locked: false,
          created_at: 1,
          updated_at: 1,
          members: [],
        })),
      })
      await nextTick()
      expect(btn.get('.stash-count').text()).toBe('9+')
    })
  })
})

describe('session pinning', () => {
  it('shows pin button on running and history rows and holds unpin animation before emitting', async () => {
    vi.useFakeTimers()
    const { workspace, wrapper } = mountSidebar()
    const pinSpy = vi.spyOn(workspace, 'setSessionPinned').mockResolvedValue(undefined)
    const openSpy = vi.spyOn(workspace, 'openSession').mockResolvedValue(undefined)
    const detachSpy = vi.spyOn(workspace, 'detachCurrent').mockResolvedValue(undefined)
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 's1', name: 'alpha', pinned_at: 200 }),
        info({ id: 's2', name: 'beta', created_at: 2 }),
      ],
    })
    workspace.sidebarHistoryLoaded = true
    workspace.sidebarHistory = [
      info({ id: 'h1', name: 'hist-pinned', title: 'Pinned hist', pinned_at: 300, live: false }),
      info({ id: 'h2', name: 'hist-plain', title: 'Plain hist', live: false }),
    ]
    await nextTick()

    const runningPinButtons = wrapper.findAll('.running .row button.pin')
    expect(runningPinButtons).toHaveLength(2)
    expect(runningPinButtons[0]!.classes()).toContain('pinned')
    expect(runningPinButtons[0]!.attributes('aria-label')).toBe('Unpin')
    expect(runningPinButtons[1]!.classes()).not.toContain('pinned')
    expect(runningPinButtons[1]!.attributes('aria-label')).toBe('Pin')

    // Clicking pin on a pinned row plays the unpin animation for 340ms before emitting pin(false).
    await runningPinButtons[0]!.trigger('click')
    expect(runningPinButtons[0]!.classes()).not.toContain('pinned')
    expect(runningPinButtons[0]!.classes()).toContain('unpinning')
    expect(pinSpy).not.toHaveBeenCalled()

    // Pinning an unpinned row emits immediately.
    await runningPinButtons[1]!.trigger('click')
    expect(pinSpy).toHaveBeenNthCalledWith(1, 's2', true)

    vi.advanceTimersByTime(340)
    await nextTick()
    expect(pinSpy).toHaveBeenNthCalledWith(2, 's1', false)
    expect(runningPinButtons[0]!.classes()).not.toContain('pinned')
    expect(runningPinButtons[0]!.classes()).toContain('unpinning')
    expect(openSpy).not.toHaveBeenCalled()
    expect(detachSpy).not.toHaveBeenCalled()

    // Server confirmation clears .unpinning immediately without a second hold.
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 's1', name: 'alpha', pinned_at: null }),
        info({ id: 's2', name: 'beta', created_at: 2 }),
      ],
    })
    await nextTick()
    expect(wrapper.findAll('.running .row button.pin')[0]!.classes()).not.toContain('pinned')
    expect(wrapper.findAll('.running .row button.pin')[0]!.classes()).not.toContain('unpinning')

    const historyPinButtons = wrapper.findAll('.history .history-row button.pin')
    expect(historyPinButtons).toHaveLength(2)
    expect(historyPinButtons[0]!.classes()).toContain('pinned')
    expect(historyPinButtons[0]!.attributes('aria-label')).toBe('Unpin')
    expect(historyPinButtons[1]!.classes()).not.toContain('pinned')
    expect(historyPinButtons[1]!.attributes('aria-label')).toBe('Pin')

    await historyPinButtons[0]!.trigger('click')
    expect(historyPinButtons[0]!.classes()).not.toContain('pinned')
    expect(historyPinButtons[0]!.classes()).toContain('unpinning')
    await historyPinButtons[1]!.trigger('click')
    expect(pinSpy).toHaveBeenNthCalledWith(3, 'h2', true)
    vi.advanceTimersByTime(340)
    await nextTick()
    expect(pinSpy).toHaveBeenNthCalledWith(4, 'h1', false)
    expect(historyPinButtons[0]!.classes()).not.toContain('pinned')
    expect(historyPinButtons[0]!.classes()).toContain('unpinning')
    expect(openSpy).not.toHaveBeenCalled()

    // Without a server confirmation, the 3000ms safety timer restores the actual pinned state.
    vi.advanceTimersByTime(3000)
    await nextTick()
    expect(historyPinButtons[0]!.classes()).toContain('pinned')
    expect(historyPinButtons[0]!.classes()).not.toContain('unpinning')

    // Context menu Unpin emits immediately; external pinned_at removal holds .unpinning for 340ms.
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 's1', name: 'alpha', pinned_at: 400 }),
        info({ id: 's2', name: 'beta', created_at: 2 }),
      ],
    })
    await nextTick()
    await wrapper.findAll('.running .row')[0]!.trigger('contextmenu')
    const menuItems = [...document.body.querySelectorAll('[role="menuitem"]')]
    expect(menuItems[0]?.textContent?.trim()).toBe('Unpin')
    ;(menuItems[0] as HTMLElement).click()
    expect(pinSpy).toHaveBeenNthCalledWith(5, 's1', false)

    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 's1', name: 'alpha', pinned_at: null }),
        info({ id: 's2', name: 'beta', created_at: 2 }),
      ],
    })
    await nextTick()
    expect(wrapper.findAll('.running .row button.pin')[0]!.classes()).toContain('unpinning')
    vi.advanceTimersByTime(340)
    await nextTick()
    expect(wrapper.findAll('.running .row button.pin')[0]!.classes()).not.toContain('unpinning')
  })

  it('clamps running session drag strictly within its pin group', async () => {
    vi.useFakeTimers()
    const { workspace, wrapper } = mountSidebar()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({ id: 'p1', name: 'pin-1', pinned_at: 200 }),
        info({ id: 'u1', name: 'unpin-1', created_at: 2, attached: 0 }),
        info({ id: 'u2', name: 'unpin-2', created_at: 3, attached: 0 }),
      ],
    })
    await nextTick()

    const stride = metrics.sidebarRowHeight + 2
    const unpinnedSecond = wrapper.findAll('.running .row')[2]!
    await unpinnedSecond.trigger('pointerdown', { button: 0, pointerId: 1, clientX: 40, clientY: 200 })
    vi.advanceTimersByTime(280)
    await nextTick()
    expect(unpinnedSecond.classes()).toContain('dragging')

    await unpinnedSecond.trigger('pointermove', { pointerId: 1, clientX: 40, clientY: 200 - stride * 5 })
    await nextTick()
    expect(workspace.live.map((s) => s.id)).toEqual(['p1', 'u2', 'u1'])
    await unpinnedSecond.trigger('pointerup', { pointerId: 1, clientX: 40, clientY: 200 - stride * 5 })
  })

  it('appends distinct peer name after elapsed time on the second line without displacing it', async () => {
    vi.useFakeTimers()
    vi.setSystemTime(10_000)
    const { workspace, wrapper } = mountSidebar()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({
          id: 's1',
          name: 'alpha-peer',
          title: 'Fix parser',
          cwd: '/work/proj',
          status: { state: 'busy' },
          busy_since: 5_000,
        }),
        info({ id: 's2', name: 'beta-peer', title: 'Review PR', cwd: '/work/proj', created_at: 2 }),
        info({
          id: 's3',
          name: 'Same Name',
          title: 'Same Name',
          cwd: '/work/proj',
          status: { state: 'busy' },
          busy_since: 5_000,
          created_at: 3,
        }),
        info({ id: 's4', name: '   ', title: 'Untitled', cwd: '/work/proj', created_at: 4 }),
        info({
          id: 's5',
          name: 'perm-peer',
          title: 'Blocked',
          cwd: '/work/proj',
          status: { state: 'waiting_permission' },
          created_at: 5,
        }),
      ],
    })
    await nextTick()

    const subtitles = wrapper.findAll('.running .row .subtitle').map((el) => el.text())
    expect(subtitles).toEqual([
      'proj · 5s · alpha-peer',
      'proj · beta-peer',
      'proj · 5s',
      'proj',
      'Needs permission',
    ])
  })
})

describe('HistoryRow peer-name subtitle', () => {
  it('displays distinct trimmed peer name and deduplicates empty or matching titles', async () => {
    vi.useFakeTimers()
    vi.setSystemTime(10_000)
    const { workspace, wrapper } = mountSidebar()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [info({ id: 's1', name: 'lead', title: '', cwd: '/work/proj' })],
    })
    workspace.currentId = 's1'
    workspace.sidebarHistoryLoaded = true
    workspace.sidebarHistory = [
      info({
        id: 'h1',
        name: 'alpha-peer',
        title: 'Fix parser',
        cwd: '/work/proj',
        updated_at: 10_000,
        parent: null,
        live: false,
      }),
      info({
        id: 'h2',
        name: 'beta-peer',
        title: 'Review PR',
        cwd: '/work/proj',
        updated_at: 10_000,
        parent: 's1',
        live: false,
      }),
      info({
        id: 'h3',
        name: 'Same Name',
        title: 'Same Name',
        cwd: '/work/proj',
        updated_at: 10_000,
        parent: null,
        live: false,
      }),
      info({
        id: 'h4',
        name: 'fallback-peer',
        title: '',
        cwd: '/work/proj',
        updated_at: 10_000,
        parent: null,
        live: false,
      }),
      info({
        id: 'h5',
        name: '   ',
        title: 'Blank peer',
        cwd: '/work/proj',
        updated_at: 10_000,
        parent: null,
        live: false,
      }),
      info({
        id: 'h6',
        name: '  padded-peer  ',
        title: 'Padded',
        cwd: '/work/proj',
        updated_at: 10_000,
        parent: 's1',
        live: false,
      }),
    ]
    await nextTick()

    const subtitles = wrapper.findAll('.history-row .subtitle').map((el) => el.text())
    expect(subtitles).toEqual([
      'proj · just now · alpha-peer',
      'proj · just now · ⟲ lead · beta-peer',
      'proj · just now',
      'proj · just now',
      'proj · just now',
      'proj · just now · ⟲ lead · padded-peer',
    ])
  })
})

describe('History virtual scrolling and pagination', () => {
  it('fetches initial 50 rows for total=250, renders only viewport+overscan rows, and loads scrolled page on demand', async () => {
    const makeBatch = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => {
        const n = offset + idx
        return info({
          id: `h_${n}`,
          name: `peer-${n}`,
          title: `Session ${n}`,
          live: false,
          updated_at: 10_000 - n,
        })
      })

    let resolvePage4!: (value: { sessions: ReturnType<typeof info>[]; total: number }) => void
    const listHistoryPage = vi.fn(({ offset = 0 }: { offset?: number }) => {
      if (offset === 0) return Promise.resolve({ sessions: makeBatch(0, 50), total: 250 })
      return new Promise<{ sessions: ReturnType<typeof info>[]; total: number }>((resolve) => {
        resolvePage4 = resolve
      })
    })
    const connection = useConnectionStore()
    const apiSpy = vi.spyOn(connection, 'getApi').mockReturnValue({ listHistoryPage } as unknown as RefApi)
    try {
      const { workspace, wrapper } = mountSidebar()
      await workspace.refreshSidebarHistory()
      await nextTick()

      expect(listHistoryPage).toHaveBeenCalledTimes(1)
      expect(listHistoryPage).toHaveBeenLastCalledWith({
        cwd: undefined,
        creator: undefined,
        query: undefined,
        limit: 50,
        offset: 0,
        excludeLive: true,
      })
      expect(wrapper.get('.history-virtual').attributes('style')).toContain(
        `height: ${250 * metrics.sidebarHistoryRowHeight}px`,
      )
      // With happy-dom clientHeight=0 fallback, renders at most 30 rows instead of all 250.
      expect(wrapper.findAll('.history-row')).toHaveLength(30)

      const historyEl = wrapper.get('.history').element as HTMLElement
      Object.defineProperty(historyEl, 'clientHeight', { configurable: true, get: () => 440 })
      historyEl.scrollTop = 0
      await wrapper.get('.history').trigger('scroll')
      await nextTick()
      // 11 visible rows + 8 overscan = 19 rows at top.
      expect(wrapper.findAll('.history-row')).toHaveLength(19)
      expect(wrapper.get('.history-window').attributes('style')).toContain('translateY(0px)')

      // Scroll to row 210 (9240px): window [202, 229) requests offset 200 and shows placeholders until resolved.
      historyEl.scrollTop = 210 * metrics.sidebarHistoryRowHeight
      await wrapper.get('.history').trigger('scroll')
      await nextTick()
      expect(listHistoryPage).toHaveBeenCalledTimes(2)
      expect(listHistoryPage).toHaveBeenLastCalledWith({
        cwd: undefined,
        creator: undefined,
        query: undefined,
        limit: 50,
        offset: 200,
        excludeLive: true,
      })
      expect(wrapper.get('.history-window').attributes('style')).toContain(
        `translateY(${202 * metrics.sidebarHistoryRowHeight}px)`,
      )
      expect(wrapper.findAll('.history-placeholder')).toHaveLength(27)
      expect(wrapper.findAll('.history-row')).toHaveLength(0)
      resolvePage4({ sessions: makeBatch(200, 50), total: 250 })
      await vi.waitFor(() => {
        expect(wrapper.findAll('.history-placeholder')).toHaveLength(0)
      })
      expect(wrapper.findAll('.history-row')).toHaveLength(27)
      expect(wrapper.findAll('.history-row .title')[0]!.text()).toBe('Session 202')

      // Changing search query resets history scrollTop back to 0.
      await wrapper.get('.search input').setValue('Session')
      await nextTick()
      expect(historyEl.scrollTop).toBe(0)
    } finally {
      apiSpy.mockRestore()
    }
  })

  it('automatically reloads the visible scrolled page after refreshSidebarHistory instead of leaving placeholders', async () => {
    const makeBatch = (offset: number, count: number, prefix = 'Session') =>
      Array.from({ length: count }, (_, idx) => {
        const n = offset + idx
        return info({
          id: `h_${n}`,
          name: `peer-${n}`,
          title: `${prefix} ${n}`,
          live: false,
          updated_at: 10_000 - n,
        })
      })

    let resolveRefreshedPage4!: (value: { sessions: ReturnType<typeof info>[]; total: number }) => void
    let refreshCount = 0
    const listHistoryPage = vi.fn(({ offset = 0 }: { offset?: number }) => {
      if (offset === 0) {
        refreshCount++
        return Promise.resolve({ sessions: makeBatch(0, 50), total: 250 })
      }
      if (refreshCount === 1) {
        return Promise.resolve({ sessions: makeBatch(200, 50), total: 250 })
      }
      return new Promise<{ sessions: ReturnType<typeof info>[]; total: number }>((resolve) => {
        resolveRefreshedPage4 = resolve
      })
    })
    const connection = useConnectionStore()
    const apiSpy = vi.spyOn(connection, 'getApi').mockReturnValue({ listHistoryPage } as unknown as RefApi)
    try {
      const { workspace, wrapper } = mountSidebar()
      await workspace.refreshSidebarHistory()
      await nextTick()

      const historyEl = wrapper.get('.history').element as HTMLElement
      Object.defineProperty(historyEl, 'clientHeight', { configurable: true, get: () => 440 })
      historyEl.scrollTop = 210 * metrics.sidebarHistoryRowHeight
      await wrapper.get('.history').trigger('scroll')
      await vi.waitFor(() => {
        expect(wrapper.findAll('.history-row')).toHaveLength(27)
      })
      expect(wrapper.findAll('.history-row .title')[0]!.text()).toBe('Session 202')

      listHistoryPage.mockClear()
      await workspace.refreshSidebarHistory()
      await vi.waitFor(() => {
        expect(listHistoryPage).toHaveBeenCalledTimes(2)
      })
      expect(listHistoryPage).toHaveBeenNthCalledWith(1, {
        cwd: undefined,
        creator: undefined,
        query: undefined,
        limit: 50,
        offset: 0,
        excludeLive: true,
      })
      expect(listHistoryPage).toHaveBeenNthCalledWith(2, {
        cwd: undefined,
        creator: undefined,
        query: undefined,
        limit: 50,
        offset: 200,
        excludeLive: true,
      })
      expect(wrapper.findAll('.history-placeholder')).toHaveLength(27)

      resolveRefreshedPage4({ sessions: makeBatch(200, 50, 'Refreshed'), total: 250 })
      await vi.waitFor(() => {
        expect(wrapper.findAll('.history-placeholder')).toHaveLength(0)
      })
      expect(wrapper.findAll('.history-row')).toHaveLength(27)
      expect(wrapper.findAll('.history-row .title')[0]!.text()).toBe('Refreshed 202')
    } finally {
      apiSpy.mockRestore()
    }
  })
  it('tracks historyAtTop on scroll, defers stale top updates, and silently refreshes page 0 when scrolled back to top', async () => {
    const makeBatch = (offset: number, count: number, prefix = 'Session') =>
      Array.from({ length: count }, (_, idx) => {
        const n = offset + idx
        return info({
          id: `h_${n}`,
          name: `peer-${n}`,
          title: `${prefix} ${n}`,
          live: false,
          closed_at: 10_000 - n,
          updated_at: 10_000 - n,
        })
      })

    const listHistoryPage = vi.fn(({ offset = 0 }: { offset?: number }) => {
      if (offset === 0) return Promise.resolve({ sessions: makeBatch(0, 50), total: 100 })
      return Promise.resolve({ sessions: makeBatch(50, 50), total: 100 })
    })
    const connection = useConnectionStore()
    const apiSpy = vi.spyOn(connection, 'getApi').mockReturnValue({ listHistoryPage } as unknown as RefApi)
    try {
      const { workspace, wrapper } = mountSidebar()
      const setAtTopSpy = vi.spyOn(workspace, 'setHistoryAtTop')
      const historyEl = wrapper.get('.history').element as HTMLElement
      Object.defineProperty(historyEl, 'clientHeight', { configurable: true, get: () => 440 })

      // Empty list always reports atTop = true even if scrollTop > 0.
      historyEl.scrollTop = metrics.sidebarHistoryRowHeight * 3
      await wrapper.get('.history').trigger('scroll')
      expect(setAtTopSpy).toHaveBeenLastCalledWith(true)
      expect(workspace.historyAtTop).toBe(true)

      await workspace.refreshSidebarHistory()
      await nextTick()
      listHistoryPage.mockClear()
      setAtTopSpy.mockClear()

      // Scroll past HISTORY_ROW_HEIGHT -> setHistoryAtTop(false).
      historyEl.scrollTop = metrics.sidebarHistoryRowHeight + 1
      await wrapper.get('.history').trigger('scroll')
      await nextTick()
      expect(setAtTopSpy).toHaveBeenLastCalledWith(false)
      expect(workspace.historyAtTop).toBe(false)

      // Scroll down to page 1 and receive an incremental update while away from top.
      historyEl.scrollTop = 60 * metrics.sidebarHistoryRowHeight
      await wrapper.get('.history').trigger('scroll')
      await vi.waitFor(() => {
        expect(wrapper.findAll('.history-row')).toHaveLength(27)
      })
      const firstVisibleTitle = wrapper.findAll('.history-row .title')[0]!.text()
      listHistoryPage.mockClear()

      const fresh = info({
        id: 'h_fresh',
        name: 'peer-fresh',
        title: 'Fresh Session',
        live: false,
        closed_at: 20_000,
        updated_at: 20_000,
      })
      workspace.onFrame({ kind: 'history_changed', change: { kind: 'upserted', session: fresh }, total: 101 })
      await nextTick()
      expect(workspace.historyStaleTop).toBe(true)
      expect(workspace.sidebarHistoryTotal).toBe(101)
      expect(wrapper.findAll('.history-row .title')[0]!.text()).toBe(firstVisibleTitle)
      expect(listHistoryPage).not.toHaveBeenCalled()

      // Scroll back within HISTORY_ROW_HEIGHT -> setHistoryAtTop(true) and silent page 0 refresh.
      listHistoryPage.mockResolvedValueOnce({ sessions: [fresh, ...makeBatch(0, 49)], total: 101 })
      historyEl.scrollTop = metrics.sidebarHistoryRowHeight
      await wrapper.get('.history').trigger('scroll')
      expect(setAtTopSpy).toHaveBeenLastCalledWith(true)
      expect(workspace.historyAtTop).toBe(true)
      expect(workspace.historyStaleTop).toBe(false)
      await vi.waitFor(() => {
        expect(listHistoryPage).toHaveBeenCalledTimes(1)
        expect(wrapper.findAll('.history-row .title')[0]!.text()).toBe('Fresh Session')
      })
    } finally {
      apiSpy.mockRestore()
    }
  })

  it('shows sidebar footer update button only when an update is available and aligns footer icon order', async () => {
    const { wrapper } = mountSidebar()
    const dialogs = useDialogsStore()
    const update = useUpdateStore()
    await nextTick()

    const labels = () => wrapper.findAll('.footer-actions button').map((btn) => btn.attributes('aria-label'))
    expect(wrapper.find('.footer-actions .update-action').exists()).toBe(false)
    expect(labels()).toEqual(['Reload configuration', 'Configuration (ref.json)', 'Settings'])

    const available: UpdateStatusInfo = {
      current_version: '0.2.7',
      is_release_build: true,
      release_target: 'x86_64-unknown-linux-gnu',
      latest_version: '0.2.8',
      latest_tag: 'v0.2.8',
      latest_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.8',
      latest_prerelease: false,
      has_update: true,
      can_apply_update: true,
      cannot_apply_reason: null,
      phase: 'idle',
      downloaded_bytes: 0,
      total_bytes: null,
      error: null,
      checked_at: 1760000120000,
      just_updated_from: null,
    }
    for (const [next, label] of [
      [available, 'Update available: 0.2.8'],
      [{ ...available, latest_version: null, can_apply_update: false }, 'Update available'],
      [
        { ...available, phase: 'downloading', downloaded_bytes: 50, total_bytes: 100 },
        'Update available: 0.2.8',
      ],
    ] as const) {
      update.handleUpdateStatus(next)
      await nextTick()
      expect(labels()).toEqual([label, 'Reload configuration', 'Configuration (ref.json)', 'Settings'])

      const button = wrapper.get('.footer-actions button.update-action')
      expect(button.attributes('title')).toBe(button.attributes('aria-label'))
      expect(button.findAll('svg')).toHaveLength(1)
      expect(button.findAll('.update-dot')).toHaveLength(1)
      const glyph = button.get('.update-glyph')
      expect(glyph.get('[data-icon="info-16"]').attributes('aria-hidden')).toBe('true')
      expect(glyph.get('.update-dot').attributes('aria-hidden')).toBe('true')
    }

    update.handleUpdateStatus({ ...available, has_update: false })
    await nextTick()
    expect(wrapper.find('.footer-actions .update-action').exists()).toBe(false)
    expect(labels()).toEqual(['Reload configuration', 'Configuration (ref.json)', 'Settings'])

    update.handleUpdateStatus(available)
    await nextTick()
    await wrapper.get('.footer-actions button.update-action').trigger('click')
    expect(dialogs.current).toEqual({ kind: 'update' })
  })

  it('places SidebarRow close button in row 2 and keeps status and pin inside row 1 aside without hiding status on hover', async () => {
    const { workspace, wrapper } = mountSidebar()
    workspace.onFrame({
      kind: 'sessions',
      sessions: [
        info({
          id: 's1',
          name: 'alpha',
          pinned_at: 100,
          todos: [{ content: 'step', status: 'completed' }],
        }),
      ],
    })
    await nextTick()

    const row = wrapper.get('.running .row')
    expect(row.find('.aside .status .progress').exists()).toBe(true)
    expect(row.find('.aside button.pin').exists()).toBe(true)
    expect(row.find('.aside button.close').exists()).toBe(false)
    expect(row.get('button.close').element.parentElement).toBe(row.element)

    const source = readFileSync(resolve(process.cwd(), 'src/components/SidebarRow.vue'), 'utf8')
    expect(source).not.toMatch(/\.row:hover\s+\.status\s*[,{]/)
    expect(source).not.toMatch(/\.row:focus-within\s+\.status\s*[,{]/)
    expect(source).toMatch(/\.row\s*\{[^}]*row-gap:\s*3px;/s)
    expect(source).toMatch(
      /\.action\s*\{[^}]*position:\s*relative;[^}]*z-index:\s*1;[^}]*width:\s*20px;[^}]*height:\s*20px;/s,
    )
    expect(source).toMatch(/\.action:hover\s*\{[^}]*z-index:\s*2;/s)
    expect(source).toMatch(/\.close\s*\{[^}]*grid-row:\s*2;[^}]*grid-column:\s*3;/s)
  })

  it('invalidates cached releases catalog when sidebar reloadConfig fallback succeeds', async () => {
    const { wrapper } = mountSidebar()
    const connection = useConnectionStore()
    const update = useUpdateStore()
    update.releases = [
      {
        tag: 'v0.2.7',
        name: 'v0.2.7',
        body: '',
        published_at: '2026-03-01T00:00:00Z',
        html_url: 'https://github.com/GDNDZZK/ref/releases/tag/v0.2.7',
        prerelease: false,
        is_current: true,
        has_matching_asset: true,
      },
    ]
    update.releasesLoaded = true
    update.releasesIncludePrerelease = false
    const reloadSpy = vi.spyOn(connection, 'reloadConfig').mockResolvedValue({
      config: {
        agents: [],
        default_agent: 'build',
        models: [],
        commands: [],
        mcp: [],
        tui: null,
        warnings: [],
      },
      warnings: [],
    })

    await wrapper.get('button[aria-label="Reload configuration"]').trigger('click')
    await flushPromises()
    expect(reloadSpy).toHaveBeenCalledTimes(1)
    expect(update.releases).toEqual([])
    expect(update.releasesLoaded).toBe(false)
    expect(update.releasesIncludePrerelease).toBeNull()
  })
})
