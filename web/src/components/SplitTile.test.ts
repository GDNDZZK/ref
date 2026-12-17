import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import type { ChatSession } from '../model/chatSession.ts'
import { info } from '../model/testMessages.ts'
import type { SessionInfo } from '../proto/generated'
import { useWorkspaceStore } from '../stores/workspace.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { ROOT_PALETTE } from '../theme/agentColor.ts'
import SessionDot from './SessionDot.vue'
import SplitTile from './SplitTile.vue'

const PaneStub = {
  props: ['composerShown'],
  methods: { focusComposer() {} },
  template: `
    <div class="pane">
      <div class="message-text">Plain message</div>
      <button type="button" class="allow">Allow</button>
      <a href="#section" class="link">Link</a>
      <details><summary class="summary">Details</summary><p>Inner</p></details>
      <div role="button" class="tool-header">Tool</div>
      <div role="checkbox" class="question-option">Option</div>
      <div class="session-header">From peer</div>
      <div class="scroll-box"><div class="scroll-inner">Wide content</div></div>
      <div class="scroll-track"><div class="scroll-thumb" /></div>
      <div class="scrubber-track"><div class="scrubber-thumb" /></div>
      <div class="composer-area"><textarea /></div>
    </div>
  `,
}

function mockScrollBox(
  el: HTMLElement,
  opts: {
    width: number
    height: number
    clientWidth: number
    clientHeight: number
    scrollWidth: number
    scrollHeight: number
    overflowX?: string
    overflowY?: string
    scrollbarWidth?: string
    borderRightWidth?: number
    borderBottomWidth?: number
    clientLeft?: number
    clientTop?: number
  },
): void {
  el.style.overflowX = opts.overflowX ?? ''
  el.style.overflowY = opts.overflowY ?? ''
  el.style.scrollbarWidth = opts.scrollbarWidth ?? ''
  el.style.borderRightWidth = opts.borderRightWidth !== undefined ? `${opts.borderRightWidth}px` : ''
  el.style.borderBottomWidth = opts.borderBottomWidth !== undefined ? `${opts.borderBottomWidth}px` : ''
  Object.defineProperty(el, 'clientLeft', { configurable: true, value: opts.clientLeft ?? 0 })
  Object.defineProperty(el, 'clientTop', { configurable: true, value: opts.clientTop ?? 0 })
  Object.defineProperty(el, 'clientWidth', { configurable: true, value: opts.clientWidth })
  Object.defineProperty(el, 'clientHeight', { configurable: true, value: opts.clientHeight })
  Object.defineProperty(el, 'scrollWidth', { configurable: true, value: opts.scrollWidth })
  Object.defineProperty(el, 'scrollHeight', { configurable: true, value: opts.scrollHeight })
  el.getBoundingClientRect = () => ({
    left: 0,
    top: 0,
    right: opts.width,
    bottom: opts.height,
    width: opts.width,
    height: opts.height,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  })
}

const mountedWrappers: ReturnType<typeof mount>[] = []

function mountTile(options: {
  focused: boolean
  zoomed?: boolean
  attachToBody?: boolean
  sessionInfo?: SessionInfo
  live?: SessionInfo[]
}) {
  const pinia = createPinia()
  setActivePinia(pinia)
  if (options.live) {
    useWorkspaceStore().onFrame({ kind: 'sessions', sessions: options.live })
  }
  const sessionInfo = options.sessionInfo ?? info({ id: 's1' })
  const session = { id: sessionInfo.id, info: sessionInfo } as unknown as ChatSession
  const wrapper = mount(SplitTile, {
    props: {
      session,
      focused: options.focused,
      zoomed: options.zoomed ?? false,
      hidden: false,
      clearance: { left: 0, right: 0 },
    },
    attachTo: options.attachToBody ? document.body : undefined,
    global: { plugins: [pinia, createAppI18n(['en'])], stubs: { SessionPane: PaneStub } },
  })
  mountedWrappers.push(wrapper)
  return wrapper
}

describe('SplitTile', () => {
  afterEach(() => {
    for (const wrapper of mountedWrappers.splice(0)) wrapper.unmount()
    document.body.innerHTML = ''
    vi.restoreAllMocks()
  })

  it('shows the composer only while the tile is focused or zoomed', () => {
    const pane = (wrapper: ReturnType<typeof mountTile>) => wrapper.getComponent(PaneStub)
    expect(pane(mountTile({ focused: false })).props('composerShown')).toBe(false)
    expect(pane(mountTile({ focused: true })).props('composerShown')).toBe(true)
    expect(pane(mountTile({ focused: false, zoomed: true })).props('composerShown')).toBe(true)
  })

  it('allows interacting with controls, scrollbars, and text selection inside an unfocused tile without focusing', async () => {
    const wrapper = mountTile({ focused: false, attachToBody: true })

    await wrapper.get('.message-text').trigger('pointerdown')
    expect(wrapper.emitted('focus')).toBeUndefined()

    for (const selector of [
      '.allow',
      '.link',
      '.summary',
      '.tool-header',
      '.question-option',
      '.session-header',
      '.scroll-track',
      '.scroll-thumb',
      '.scrubber-track',
      '.scrubber-thumb',
      '.composer-area textarea',
    ]) {
      await wrapper.get(selector).trigger('click')
      expect(wrapper.emitted('focus'), selector).toBeUndefined()
    }

    await wrapper.get('button.zoom').trigger('click')
    expect(wrapper.emitted('zoom')).toHaveLength(1)
    expect(wrapper.emitted('focus')).toBeUndefined()

    const scrollBox = wrapper.get('.scroll-box').element as HTMLElement
    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 200,
      clientHeight: 86,
      scrollWidth: 420,
      scrollHeight: 86,
      overflowX: 'auto',
    })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 60, clientY: 94 })
    expect(wrapper.emitted('focus')).toBeUndefined()

    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 186,
      clientHeight: 100,
      scrollWidth: 186,
      scrollHeight: 320,
      overflowY: 'auto',
    })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 194, clientY: 40 })
    expect(wrapper.emitted('focus')).toBeUndefined()

    const selectionSpy = vi.spyOn(window, 'getSelection').mockReturnValue({
      isCollapsed: false,
      toString: () => 'selected text',
      anchorNode: wrapper.get('.message-text').element,
      focusNode: wrapper.get('.message-text').element,
    } as unknown as Selection)
    await wrapper.get('.message-text').trigger('click')
    expect(wrapper.emitted('focus')).toBeUndefined()
    selectionSpy.mockRestore()
  })

  it('focuses the tile and focuses the composer when clicking non-interactive content, header, or composer whitespace', async () => {
    const focusSpy = vi.spyOn(PaneStub.methods, 'focusComposer')
    const wrapper = mountTile({ focused: false, attachToBody: true })

    await wrapper.get('.message-text').trigger('click')
    await nextTick()
    expect(wrapper.emitted('focus')).toHaveLength(1)
    expect(focusSpy).toHaveBeenCalledTimes(1)

    const scrollBox = wrapper.get('.scroll-box').element as HTMLElement
    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 200,
      clientHeight: 86,
      scrollWidth: 420,
      scrollHeight: 86,
      overflowX: 'auto',
    })
    await wrapper.get('.scroll-inner').trigger('click', { clientX: 60, clientY: 40 })
    await nextTick()
    expect(wrapper.emitted('focus')).toHaveLength(2)
    expect(focusSpy).toHaveBeenCalledTimes(2)

    await wrapper.get('header.header .title').trigger('click')
    await nextTick()
    expect(wrapper.emitted('focus')).toHaveLength(3)
    expect(focusSpy).toHaveBeenCalledTimes(3)

    await wrapper.get('.composer-area').trigger('click')
    await nextTick()
    expect(wrapper.emitted('focus')).toHaveLength(4)
    expect(focusSpy).toHaveBeenCalledTimes(4)

    const outside = document.createElement('div')
    document.body.appendChild(outside)
    const externalSelectionSpy = vi.spyOn(window, 'getSelection').mockReturnValue({
      isCollapsed: false,
      toString: () => 'other tile selection',
      anchorNode: outside,
      focusNode: outside,
    } as unknown as Selection)
    await wrapper.get('.message-text').trigger('click')
    await nextTick()
    expect(wrapper.emitted('focus')).toHaveLength(5)
    expect(focusSpy).toHaveBeenCalledTimes(5)
    externalSelectionSpy.mockRestore()
  })

  it('focuses when clicking boxes with overflow hidden, scrollbar-width none, or borders instead of native scrollbars', async () => {
    const wrapper = mountTile({ focused: false, attachToBody: true })
    const scrollBox = wrapper.get('.scroll-box').element as HTMLElement

    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 186,
      clientHeight: 86,
      scrollWidth: 420,
      scrollHeight: 320,
      overflowX: 'hidden',
      overflowY: 'hidden',
    })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 194, clientY: 94 })
    expect(wrapper.emitted('focus')).toHaveLength(1)

    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 186,
      clientHeight: 86,
      scrollWidth: 420,
      scrollHeight: 320,
      overflowX: 'auto',
      overflowY: 'auto',
      scrollbarWidth: 'none',
    })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 194, clientY: 94 })
    expect(wrapper.emitted('focus')).toHaveLength(2)

    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 188,
      clientHeight: 88,
      scrollWidth: 420,
      scrollHeight: 320,
      overflowX: 'auto',
      overflowY: 'auto',
      borderRightWidth: 6,
      borderBottomWidth: 6,
      clientLeft: 6,
      clientTop: 6,
    })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 197, clientY: 40 })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 60, clientY: 97 })
    expect(wrapper.emitted('focus')).toHaveLength(4)

    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 174,
      clientHeight: 100,
      scrollWidth: 174,
      scrollHeight: 320,
      overflowY: 'auto',
      borderRightWidth: 6,
      clientLeft: 6,
    })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 197, clientY: 40 })
    expect(wrapper.emitted('focus')).toHaveLength(5)
  })

  it('ignores click after pointerdown starts on an interactive control or native scrollbar', async () => {
    const unfocused = mountTile({ focused: false, attachToBody: true })
    const unfocusedScroll = unfocused.get('.scroll-box').element as HTMLElement
    mockScrollBox(unfocusedScroll, {
      width: 200,
      height: 100,
      clientWidth: 186,
      clientHeight: 100,
      scrollWidth: 186,
      scrollHeight: 320,
      overflowY: 'auto',
    })

    await unfocused.get('.allow').trigger('pointerdown')
    await unfocused.get('.message-text').trigger('click')
    expect(unfocused.emitted('focus')).toBeUndefined()

    await unfocused.get('.scroll-box').trigger('pointerdown', { clientX: 194, clientY: 40 })
    await unfocused.get('.message-text').trigger('click')
    expect(unfocused.emitted('focus')).toBeUndefined()

    await unfocused.get('.allow').trigger('pointerdown')
    await unfocused.trigger('pointercancel')
    await unfocused.get('.message-text').trigger('click')
    expect(unfocused.emitted('focus')).toHaveLength(1)

    const focused = mountTile({ focused: true, attachToBody: true })
    const focusedScroll = focused.get('.scroll-box').element as HTMLElement
    mockScrollBox(focusedScroll, {
      width: 200,
      height: 100,
      clientWidth: 186,
      clientHeight: 100,
      scrollWidth: 186,
      scrollHeight: 320,
      overflowY: 'auto',
    })

    await focused.get('.allow').trigger('pointerdown')
    await focused.get('.message-text').trigger('click')
    expect(focused.emitted('unfocus')).toBeUndefined()

    await focused.get('.scroll-box').trigger('pointerdown', { clientX: 194, clientY: 40 })
    await focused.get('.message-text').trigger('click')
    expect(focused.emitted('unfocus')).toBeUndefined()
  })

  it('emits unfocus when clicking an already-focused tile outside interactive controls and composer area', async () => {
    const wrapper = mountTile({ focused: true, attachToBody: true })
    await wrapper.get('.title').trigger('click')
    expect(wrapper.emitted('unfocus')).toHaveLength(1)

    await wrapper.get('.message-text').trigger('click')
    expect(wrapper.emitted('unfocus')).toHaveLength(2)

    for (const selector of [
      '.allow',
      '.link',
      '.summary',
      '.tool-header',
      '.question-option',
      '.session-header',
      '.scroll-track',
      '.scrubber-track',
      '.composer-area',
      '.composer-area textarea',
      'button.zoom',
    ]) {
      await wrapper.get(selector).trigger('click')
      expect(wrapper.emitted('unfocus'), selector).toHaveLength(2)
    }

    const scrollBox = wrapper.get('.scroll-box').element as HTMLElement
    mockScrollBox(scrollBox, {
      width: 200,
      height: 100,
      clientWidth: 200,
      clientHeight: 86,
      scrollWidth: 420,
      scrollHeight: 86,
      overflowX: 'auto',
    })
    await wrapper.get('.scroll-box').trigger('click', { clientX: 60, clientY: 94 })
    expect(wrapper.emitted('unfocus')).toHaveLength(2)

    const selectionSpy = vi.spyOn(window, 'getSelection').mockReturnValue({
      isCollapsed: false,
      toString: () => 'selected text',
      anchorNode: wrapper.get('.message-text').element,
      focusNode: wrapper.get('.message-text').element,
    } as unknown as Selection)
    await wrapper.get('.message-text').trigger('click')
    expect(wrapper.emitted('unfocus')).toHaveLength(2)
    selectionSpy.mockRestore()

    const zoomed = mountTile({ focused: true, zoomed: true })
    await zoomed.get('.message-text').trigger('click')
    expect(zoomed.emitted('unfocus')).toBeUndefined()
  })

  it('leaves user-created tiles unmarked and tints spawned tiles by root task unless focused', () => {
    const root = info({ id: 's_root', name: 'lead', title: '', parent: null })
    const worker = info({ id: 's_worker', name: 'w1', title: '', parent: 's_root' })
    const leaf = info({ id: 's_leaf', name: 'leaf', title: '', parent: 's_worker' })
    const live = [root, worker, leaf]

    const plain = mountTile({ focused: false, sessionInfo: root, live })
    expect(plain.find('.root-chip').exists()).toBe(false)
    expect(plain.classes()).not.toContain('tinted')
    expect(plain.getComponent(SessionDot).props('tint')).toBeUndefined()

    const unfocusedChild = mountTile({ focused: false, sessionInfo: leaf, live })
    expect(unfocusedChild.get('.root-chip').text()).toBe('⟲ lead')
    expect(unfocusedChild.classes()).toContain('tinted')
    const dotTint = unfocusedChild.getComponent(SessionDot).props('tint')
    expect(ROOT_PALETTE).toContain(dotTint)
    expect(unfocusedChild.attributes('style')).toContain(`--root-tint: ${dotTint}`)

    const focusedChild = mountTile({ focused: true, sessionInfo: leaf, live })
    expect(focusedChild.get('.root-chip').text()).toBe('⟲ lead')
    expect(focusedChild.classes()).toContain('focused')
    expect(focusedChild.getComponent(SessionDot).props('tint')).toBeUndefined()
  })

  it('assigns distinct tints to concurrent colliding parent sessions and keeps earlier tints stable', () => {
    const rootA = info({ id: 'ses_0', name: 'root-a', parent: null })
    const childA = info({ id: 'ses_0_c', name: 'child-a', parent: 'ses_0' })
    const rootB = info({ id: 'ses_7', name: 'root-b', parent: null })
    const childB = info({ id: 'ses_7_c', name: 'child-b', parent: 'ses_7' })
    const initialLive = [rootA, childA, rootB, childB]

    const tileA = mountTile({ focused: false, sessionInfo: childA, live: initialLive })
    const tileB = mountTile({ focused: false, sessionInfo: childB, live: initialLive })
    const tintA = tileA.getComponent(SessionDot).props('tint')
    const tintB = tileB.getComponent(SessionDot).props('tint')
    expect(ROOT_PALETTE).toContain(tintA)
    expect(ROOT_PALETTE).toContain(tintB)
    expect(tintA).not.toBe(tintB)

    const rootC = info({ id: 'ses_E', name: 'root-c', parent: null })
    const childC = info({ id: 'ses_E_c', name: 'child-c', parent: 'ses_E' })
    const nextLive = [...initialLive, rootC, childC]
    const tileA2 = mountTile({ focused: false, sessionInfo: childA, live: nextLive })
    const tileB2 = mountTile({ focused: false, sessionInfo: childB, live: nextLive })
    const tileC2 = mountTile({ focused: false, sessionInfo: childC, live: nextLive })
    const tintC = tileC2.getComponent(SessionDot).props('tint')
    expect(tileA2.getComponent(SessionDot).props('tint')).toBe(tintA)
    expect(tileB2.getComponent(SessionDot).props('tint')).toBe(tintB)
    expect(ROOT_PALETTE).toContain(tintC)
    expect(new Set([tintA, tintB, tintC]).size).toBe(3)
  })

  it('filters split view via header context menu', async () => {
    const root = info({ id: 's_root', name: 'lead', title: '', parent: null })
    const worker = info({ id: 's_worker', name: 'w1', title: '', parent: 's_root' })
    const wrapper = mountTile({ focused: false, sessionInfo: worker, live: [root, worker] })
    const workspace = useWorkspaceStore()

    await wrapper.get('header.header').trigger('contextmenu')
    const items = [...document.body.querySelectorAll('[role="menuitem"]')]
    expect(items.map((el) => el.textContent?.trim())).toEqual(['Created by lead', 'Spawned by w1'])
    ;(items[0] as HTMLElement).click()
    expect(workspace.splitFilter).toBe('s_root')
  })

  it('prefers session title over peer name for tile header and root chip', () => {
    const root = info({ id: 's_root', name: 'lead', title: 'Lead Task', parent: null })
    const worker = info({ id: 's_worker', name: 'w1', title: 'Worker Task', parent: 's_root' })
    const wrapper = mountTile({ focused: false, sessionInfo: worker, live: [root, worker] })
    expect(wrapper.get('header.header .title').text()).toBe('Worker Task')
    expect(wrapper.get('.root-chip').text()).toBe('⟲ Lead Task')
  })

  it('never shows composer or focuses composer on tile click in readonly mode', async () => {
    const wrapper = mountTile({ focused: false })
    useConnectionStore().hello = { server_version: '0.2.8', cwd: '', readonly: true }
    await nextTick()
    const pane = wrapper.getComponent(PaneStub)
    const focusSpy = vi.spyOn(pane.vm, 'focusComposer')
    await wrapper.get('.message-text').trigger('click')
    expect(wrapper.emitted('focus')).toHaveLength(1)
    expect(focusSpy).not.toHaveBeenCalled()
    await wrapper.setProps({ focused: true, zoomed: true })
    expect(pane.props('composerShown')).toBe(false)
  })
})
