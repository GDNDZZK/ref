// Answers the oldest pending permission request from the keyboard: Ctrl/Cmd+Enter = allow,
// Ctrl/Cmd+Shift+Enter = allow for the session, Esc = deny (unless the composer closes a popup
// or leaves shell mode first). A pending question takes the keys of its form instead
// (questionForm.ts): arrows, numbers, Enter, Esc, guarded for PERMISSION_GUARD_MS so typing
// does not accidentally submit it. When neither is waiting and the newest tool call is delayed,
// Ctrl/Cmd+Enter runs it now and Esc outside the composer cancels it.
// The keys only act on the focused pane (the zoomed tile, or the focused one in split view).

import { onBeforeUnmount, onMounted, watch } from 'vue'
import { PERMISSION_GUARD_MS } from '../components/toolLimits.ts'
import type { ChatSession } from '../model/chatSession.ts'
import type { QuestionRequest } from '../proto/generated'
import { useNoticesStore } from '../stores/notices.ts'
import { useConnectionStore } from '../stores/connection.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import { Key } from '../keys.ts'

const IME_PROCESSING_KEY_CODE = 229

// A key that types a character has a one-character name; the others are named ("Enter", "F1").
function isCharacterKey(event: KeyboardEvent): boolean {
  return event.key.length === 1
}

function inDialog(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest('[role="dialog"]') !== null
}

function inComposer(target: EventTarget | null): Element | null {
  return target instanceof Element ? target.closest('.composer') : null
}

function isComposerBusyWithEscape(composer: Element | null): boolean {
  if (!composer) return false
  if (composer.querySelector('[role="listbox"]') !== null) return true
  const shellMode = composer.getAttribute('data-shell-mode')
  return (shellMode !== null && shellMode !== 'false') || composer.classList.contains('shell')
}

// The field for an own answer handles its keys itself.
function inQuestionField(target: EventTarget | null): boolean {
  if (target instanceof HTMLInputElement && target.hasAttribute('data-question-field')) return true
  return target instanceof HTMLButtonElement && target.closest('[data-question-form]') !== null
}

function isPlainEscape(event: KeyboardEvent): boolean {
  return !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key === Key.Escape
}

export function usePermissionKeys(): void {
  const workspace = useWorkspaceStore()
  const notices = useNoticesStore()
  const connection = useConnectionStore()
  let armedAt = 0

  function focusedSession(): ChatSession | undefined {
    const id = workspace.focusedId
    if (id === undefined) return undefined
    return workspace.chat(id)
  }

  // Each new question request starts its own guard time.
  watch(
    () => {
      const session = focusedSession()
      const callId = session?.pendingQuestion?.call_id
      return callId ? `${session.id}:${callId}` : undefined
    },
    (key) => {
      if (key) armedAt = performance.now() + PERMISSION_GUARD_MS
    },
    { immediate: true },
  )

  function answerQuestion(session: ChatSession, request: QuestionRequest, event: KeyboardEvent): void {
    const outcome = session.questionForm(request).press(event.key, event.shiftKey)
    if (outcome === 'ignored') {
      if (isCharacterKey(event)) event.preventDefault() // a letter: not for the composer now
      return
    }
    event.preventDefault()
    event.stopPropagation()
    if (outcome === 'handled') return
    const answers = outcome === 'submit' ? session.questionForm(request).answers() : null
    session.answerQuestion(request.call_id, answers).catch((error) => notices.pushError(error))
  }

  function onKeydown(event: KeyboardEvent): void {
    if (connection.readonly) return
    if (event.isComposing || event.keyCode === IME_PROCESSING_KEY_CODE) return
    if (inDialog(event.target)) return
    const session = focusedSession()
    if (!session) return

    const mod = (event.ctrlKey || event.metaKey) && !event.altKey
    const request = session.pendingPermission
    if (request) {
      if (mod && event.key === Key.Enter) {
        event.preventDefault()
        event.stopPropagation()
        if (!event.repeat) {
          session
            .answerPermission(request.call_id, true, event.shiftKey)
            .catch((error) => notices.pushError(error))
        }
        return
      }
      if (isPlainEscape(event)) {
        const composer = inComposer(event.target)
        if (isComposerBusyWithEscape(composer)) return
        event.preventDefault()
        event.stopPropagation()
        if (!event.repeat) {
          session.answerPermission(request.call_id, false, false).catch((error) => notices.pushError(error))
        }
      }
      return
    }

    const question = session.pendingQuestion
    if (question) {
      if (performance.now() < armedAt) return
      if (event.ctrlKey || event.metaKey || event.altKey) return
      if (!inQuestionField(event.target)) answerQuestion(session, question, event)
      return
    }

    if (session.lastToolDelayed || session.lastDelayedCallId !== undefined) {
      if (mod && !event.shiftKey && event.key === Key.Enter) {
        event.preventDefault()
        event.stopPropagation()
        if (!event.repeat) {
          session.runDelayedTool(session.lastDelayedCallId).catch((error) => notices.pushError(error))
        }
        return
      }
      if (isPlainEscape(event) && !inComposer(event.target)) {
        event.preventDefault()
        event.stopPropagation()
        if (!event.repeat) {
          session.stop().catch((error) => notices.pushError(error))
        }
      }
    }
  }

  // Capture phase: before the composer sees the key.
  onMounted(() => window.addEventListener('keydown', onKeydown, true))
  onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown, true))
}
