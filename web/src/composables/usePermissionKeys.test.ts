import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { defineComponent, h, reactive } from 'vue'
import { PERMISSION_GUARD_MS } from '../components/toolLimits.ts'
import { ChatSession } from '../model/chatSession.ts'
import {
  assistantMessage,
  chatSessionWith,
  question,
  questionRequest,
  snapshot,
  toolPart,
  userMessage,
} from '../model/testMessages.ts'
import type { Question } from '../proto/generated'
import { useConnectionStore } from '../stores/connection.ts'
import { usePermissionKeys } from './usePermissionKeys.ts'

const pushError = vi.fn()
const sessions = new Map<string, ChatSession>()
const workspaceStub = reactive({ focusedId: 'ses_1', visibleSessionIds: ['ses_1', 'ses_2'] })

vi.mock('../stores/workspace.ts', () => ({
  useWorkspaceStore: () => ({
    get focusedId() {
      return workspaceStub.focusedId
    },
    get visibleSessionIds() {
      return workspaceStub.visibleSessionIds
    },
    chat: (id: string) => sessions.get(id),
  }),
}))
vi.mock('../stores/notices.ts', () => ({ useNoticesStore: () => ({ pushError }) }))

const KeysHost = defineComponent({
  setup() {
    usePermissionKeys()
    return () => h('div')
  },
})

function mountKeys() {
  return mount(KeysHost, { attachTo: document.body })
}

// Opens a session that has a pending question; `id` is where the question is asked.
async function openSession(id: string, questions: Question[]) {
  const request = questionRequest(questions, { session_id: id })
  const questionReply = vi.fn().mockResolvedValue(undefined)
  const api = {
    attach: vi.fn().mockResolvedValue(
      snapshot([userMessage('u1', 'hi'), assistantMessage('a1', [toolPart('c1')])], {
        pending_questions: questions.length > 0 ? [request] : [],
      }),
    ),
    questionReply,
  }
  const session = chatSessionWith(api, id)
  await session.attach(true)
  sessions.set(id, session)
  return { questionReply, session }
}

async function ask(...questions: Question[]) {
  workspaceStub.focusedId = 'ses_1'
  const { questionReply } = await openSession('ses_1', questions)
  const host = mountKeys()
  await flushPromises()
  return { questionReply, host }
}

function press(
  key: string,
  target: EventTarget = document.body,
  init: KeyboardEventInit = {},
): KeyboardEvent {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init })
  target.dispatchEvent(event)
  return event
}

beforeEach(() => {
  setActivePinia(createPinia())
  vi.useFakeTimers()
})
afterEach(() => {
  vi.useRealTimers()
  sessions.clear()
  document.body.innerHTML = ''
  setActivePinia(undefined)
})

describe('keys for a pending question', () => {
  it('takes the default with Enter once the guard time has passed', async () => {
    const { questionReply, host } = await ask(question())
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS - 1)
    press('Enter')
    expect(questionReply).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(2)
    const event = press('Enter')
    expect(event.defaultPrevented).toBe(true)
    expect(questionReply).toHaveBeenCalledWith('ses_1', 'c1', [['B']])
    host.unmount()
  })

  it('picks with a number and moves with the arrows', async () => {
    const { questionReply, host } = await ask(question())
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    press('ArrowUp')
    press('Enter')
    expect(questionReply).toHaveBeenCalledWith('ses_1', 'c1', [['A']])
    host.unmount()
  })

  it('moves the cursor with j and k, but not inside the own-answer field', async () => {
    const { questionReply, host } = await ask(question())
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    expect(press('k').defaultPrevented).toBe(true)
    expect(
      press('j', document.body, { shiftKey: true, key: 'J' } as KeyboardEventInit).defaultPrevented,
    ).toBe(true)
    press('Enter')
    expect(questionReply).toHaveBeenCalledWith('ses_1', 'c1', [['A']])
    host.unmount()
  })

  it('dismisses with Esc', async () => {
    const { questionReply, host } = await ask(question())
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    press('Escape')
    expect(questionReply).toHaveBeenCalledWith('ses_1', 'c1', null)
    host.unmount()
  })

  it('keeps letters away from the composer but lets other keys through', async () => {
    const { questionReply, host } = await ask(question())
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    expect(press('x').defaultPrevented).toBe(true)
    expect(press('F5').defaultPrevented).toBe(false)
    expect(press('c', document.body, { ctrlKey: true }).defaultPrevented).toBe(false)
    expect(questionReply).not.toHaveBeenCalled()
    host.unmount()
  })

  it('leaves the keys of the own-answer field to the field', async () => {
    const { questionReply, host } = await ask(question())
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    const field = document.createElement('input')
    field.setAttribute('data-question-field', '')
    document.body.append(field)
    expect(press('Enter', field).defaultPrevented).toBe(false)
    expect(press('a', field).defaultPrevented).toBe(false)
    expect(questionReply).not.toHaveBeenCalled()
    host.unmount()
  })

  it('leaves Enter to a button inside the own-answer form', async () => {
    const { questionReply, host } = await ask(question())
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    const form = document.createElement('form')
    form.setAttribute('data-question-form', '')
    const button = document.createElement('button')
    button.type = 'submit'
    form.append(button)
    document.body.append(form)
    expect(press('Enter', button).defaultPrevented).toBe(false)
    expect(questionReply).not.toHaveBeenCalled()
    host.unmount()
  })

  it('walks the tabs of several questions and submits on the confirm tab', async () => {
    const { questionReply, host } = await ask(question(), question({ header: 'Two' }))
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    press('Enter') // takes B and moves to the second question
    press('1') // takes A and moves to the confirm tab
    expect(questionReply).not.toHaveBeenCalled()
    press('Enter')
    expect(questionReply).toHaveBeenCalledWith('ses_1', 'c1', [['B'], ['A']])
    host.unmount()
  })
})

describe('keys in split view', () => {
  it('do not answer a question in a tile that is not focused', async () => {
    const { questionReply, host } = await ask(question())
    const other = await openSession('ses_2', [])
    workspaceStub.focusedId = 'ses_2'
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS * 2)
    expect(press('Enter').defaultPrevented).toBe(false)
    expect(press('Escape').defaultPrevented).toBe(false)
    expect(press('x').defaultPrevented).toBe(false) // typing in the focused tile goes on
    expect(questionReply).not.toHaveBeenCalled()
    expect(other.questionReply).not.toHaveBeenCalled()
    host.unmount()
  })

  it('answer once the tile with the question is focused and the guard time has passed', async () => {
    const { questionReply, host } = await ask(question())
    await openSession('ses_2', [])
    workspaceStub.focusedId = 'ses_2'
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    workspaceStub.focusedId = 'ses_1'
    await flushPromises()
    press('Enter') // just focused: the guard time starts again
    expect(questionReply).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS)
    press('Enter')
    expect(questionReply).toHaveBeenCalledWith('ses_1', 'c1', [['B']])
    host.unmount()
  })

  it('do not answer a permission request in a tile that is not focused', async () => {
    const permissionReply = vi.fn().mockResolvedValue(undefined)
    const request = {
      session_id: 'ses_1',
      message_id: 'a1',
      call_id: 'p1',
      tool: 'bash',
      purpose: '',
      input: {},
      time: 1,
    }
    const api = {
      attach: vi
        .fn()
        .mockResolvedValue(snapshot([userMessage('u1', 'hi')], { pending_permissions: [request] })),
      permissionReply,
    }
    const waiting = chatSessionWith(api)
    await waiting.attach(true)
    sessions.set('ses_1', waiting)
    await openSession('ses_2', [])
    workspaceStub.focusedId = 'ses_2'
    const host = mountKeys()
    await vi.advanceTimersByTimeAsync(PERMISSION_GUARD_MS * 2)
    press('Enter', document.body, { ctrlKey: true })
    press('Escape')
    expect(permissionReply).not.toHaveBeenCalled()
    workspaceStub.focusedId = 'ses_1'
    await flushPromises()
    press('Enter', document.body, { ctrlKey: true })
    expect(permissionReply).toHaveBeenCalledWith('ses_1', 'p1', true, false)
    host.unmount()
  })
})

describe('keys for a pending permission', () => {
  async function askPermission(id = 'ses_1') {
    workspaceStub.focusedId = id
    const permissionReply = vi.fn().mockResolvedValue(undefined)
    const request = {
      session_id: id,
      message_id: 'a1',
      call_id: 'p1',
      tool: 'bash',
      purpose: '',
      input: {},
      time: 1,
    }
    const api = {
      attach: vi
        .fn()
        .mockResolvedValue(snapshot([userMessage('u1', 'hi')], { pending_permissions: [request] })),
      permissionReply,
    }
    const session = chatSessionWith(api, id)
    await session.attach(true)
    sessions.set(id, session)
    const host = mountKeys()
    await flushPromises()
    return { permissionReply, session, host }
  }

  it('answers immediately without waiting 350ms on Ctrl/Cmd+Enter, Ctrl/Cmd+Shift+Enter, and Esc', async () => {
    const cases: [KeyboardEventInit, [boolean, boolean]][] = [
      [{ ctrlKey: true }, [true, false]],
      [{ metaKey: true }, [true, false]],
      [{ ctrlKey: true, shiftKey: true }, [true, true]],
      [{ metaKey: true, shiftKey: true }, [true, true]],
    ]
    for (const [init, expected] of cases) {
      const { permissionReply, host } = await askPermission()
      const event = press('Enter', document.body, init)
      expect(event.defaultPrevented).toBe(true)
      expect(permissionReply).toHaveBeenCalledWith('ses_1', 'p1', ...expected)
      host.unmount()
    }

    const { permissionReply, host } = await askPermission()
    const escEvent = press('Escape')
    expect(escEvent.defaultPrevented).toBe(true)
    expect(permissionReply).toHaveBeenCalledWith('ses_1', 'p1', false, false)
    host.unmount()
  })

  it('lets a/s/d, plain Enter, and IME composing keys pass through without preventDefault', async () => {
    const { permissionReply, host } = await askPermission()
    expect(press('a').defaultPrevented).toBe(false)
    expect(press('s').defaultPrevented).toBe(false)
    expect(press('d').defaultPrevented).toBe(false)
    expect(press('x').defaultPrevented).toBe(false)
    expect(press('Enter').defaultPrevented).toBe(false)
    expect(press('Enter', document.body, { ctrlKey: true, isComposing: true }).defaultPrevented).toBe(false)
    expect(press('Escape', document.body, { keyCode: 229 }).defaultPrevented).toBe(false)
    expect(permissionReply).not.toHaveBeenCalled()
    host.unmount()
  })

  it('defers Esc to the composer when a completion listbox or shell mode is active', async () => {
    const composer = document.createElement('div')
    composer.className = 'composer'
    const listbox = document.createElement('div')
    listbox.setAttribute('role', 'listbox')
    const textarea = document.createElement('textarea')
    composer.append(listbox, textarea)
    document.body.append(composer)

    const first = await askPermission()
    expect(press('Escape', textarea).defaultPrevented).toBe(false)
    expect(first.permissionReply).not.toHaveBeenCalled()
    listbox.remove()
    composer.setAttribute('data-shell-mode', 'true')
    expect(press('Escape', textarea).defaultPrevented).toBe(false)
    expect(first.permissionReply).not.toHaveBeenCalled()
    composer.removeAttribute('data-shell-mode')
    expect(press('Escape', textarea).defaultPrevented).toBe(true)
    expect(first.permissionReply).toHaveBeenCalledWith('ses_1', 'p1', false, false)
    composer.remove()
    first.host.unmount()
  })
})

describe('keys for a delayed tool', () => {
  it('triggers session.runDelayedTool(callId) on Ctrl+Enter and stops on Esc outside composer', async () => {
    workspaceStub.focusedId = 'ses_1'
    const runToolNow = vi.fn().mockResolvedValue(true)
    const abort = vi.fn().mockResolvedValue(undefined)
    const api = {
      attach: vi
        .fn()
        .mockResolvedValue(
          snapshot([userMessage('u1', 'hi'), assistantMessage('a1', [toolPart('c_del', 'delayed')])]),
        ),
      runToolNow,
      abort,
    }
    const session = chatSessionWith(api, 'ses_1')
    await session.attach(true)
    sessions.set('ses_1', session)
    const host = mountKeys()
    await flushPromises()

    const runEvent = press('Enter', document.body, { ctrlKey: true })
    expect(runEvent.defaultPrevented).toBe(true)
    expect(runToolNow).toHaveBeenCalledWith('ses_1', 'c_del')

    const composer = document.createElement('div')
    composer.className = 'composer'
    const textarea = document.createElement('textarea')
    composer.append(textarea)
    document.body.append(composer)
    expect(press('Escape', textarea).defaultPrevented).toBe(false)
    expect(abort).not.toHaveBeenCalled()

    expect(press('Escape', document.body).defaultPrevented).toBe(true)
    expect(abort).toHaveBeenCalledTimes(1)
    composer.remove()
    host.unmount()
  })
})

describe('observer mode (readonly)', () => {
  it('ignores permission, question, and delayed tool shortcuts when readonly', async () => {
    useConnectionStore().hello = { server_version: '0.2.8', cwd: '', readonly: true }
    workspaceStub.focusedId = 'ses_1'
    const permissionReply = vi.fn().mockResolvedValue(undefined)
    const api = {
      attach: vi.fn().mockResolvedValue(
        snapshot([userMessage('u1', 'hi')], {
          pending_permissions: [
            {
              session_id: 'ses_1',
              message_id: 'a1',
              call_id: 'p1',
              tool: 'bash',
              purpose: '',
              input: {},
              time: 1,
            },
          ],
        }),
      ),
      permissionReply,
    }
    const session = chatSessionWith(api, 'ses_1')
    await session.attach(true)
    sessions.set('ses_1', session)
    const host = mountKeys()
    await flushPromises()

    const enterEvent = press('Enter', document.body, { ctrlKey: true })
    const escEvent = press('Escape')
    expect(enterEvent.defaultPrevented).toBe(false)
    expect(escEvent.defaultPrevented).toBe(false)
    expect(permissionReply).not.toHaveBeenCalled()
    host.unmount()
  })
})
