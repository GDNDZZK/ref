import { describe, expect, it } from 'vitest'
import type { ImageData } from '../proto/generated'
import {
  attachImage,
  clearDraft,
  deleteTokenAt,
  dropOrphanAttachments,
  emptyDraft,
  expandSelection,
  isDraftEmpty,
  replaceTextWithCommandSpan,
  restoreInto,
  snapCursor,
  submissionOf,
  syncCommandSpans,
} from './draft.ts'
function image(data: string): ImageData {
  return { mime: 'image/png', data }
}

describe('attachImage', () => {
  it('inserts a token at the cursor and returns the cursor after it', () => {
    const draft = emptyDraft()
    draft.text = 'look at  please'
    const cursor = attachImage(draft, image('a'), 'a.png', 8)
    expect(draft.text).toBe('look at [Image 1]  please')
    expect(draft.text.slice(0, cursor)).toBe('look at [Image 1] ')
  })

  it('pads the token from the word before it', () => {
    const draft = emptyDraft()
    draft.text = 'see'
    attachImage(draft, image('a'), undefined)
    expect(draft.text).toBe('see [Image 1] ')
  })

  it('numbers the tokens one after the other', () => {
    const draft = emptyDraft()
    attachImage(draft, image('a'), undefined)
    attachImage(draft, image('b'), undefined)
    expect(draft.text).toBe('[Image 1] [Image 2] ')
    expect(draft.attachments.map((a) => a.token)).toEqual(['[Image 1]', '[Image 2]'])
  })
})

describe('dropOrphanAttachments', () => {
  it('forgets images whose token was deleted and restarts the numbering when none is left', () => {
    const draft = emptyDraft()
    attachImage(draft, image('a'), undefined)
    attachImage(draft, image('b'), undefined)
    draft.text = draft.text.replace('[Image 1] ', '')
    dropOrphanAttachments(draft)
    expect(draft.attachments.map((a) => a.token)).toEqual(['[Image 2]'])
    expect(draft.imageSeq).toBe(2)

    draft.text = ''
    dropOrphanAttachments(draft)
    expect(draft.attachments).toEqual([])
    expect(draft.imageSeq).toBe(0)
  })
})

describe('restoreInto', () => {
  it('fills an empty draft', () => {
    const draft = emptyDraft()
    restoreInto(draft, 'hello', [])
    expect(draft.text).toBe('hello')
  })

  it('appends after a blank line when something is typed', () => {
    const draft = emptyDraft()
    draft.text = 'typing  '
    const cursor = restoreInto(draft, 'back', [])
    expect(draft.text).toBe('typing\n\nback')
    expect(cursor).toBe(draft.text.length)
  })

  it('renumbers the restored tokens after the draft’s own', () => {
    const draft = emptyDraft()
    attachImage(draft, image('own'), undefined)
    restoreInto(draft, 'compare [Image 2] with [Image 1]', [
      { ...image('first'), name: 'first.png' },
      { ...image('second'), name: null },
    ])
    expect(draft.text).toBe('[Image 1]\n\ncompare [Image 3] with [Image 2]')
    expect(draft.attachments.map((a) => [a.token, a.image.data, a.name])).toEqual([
      ['[Image 1]', 'own', undefined],
      ['[Image 2]', 'first', 'first.png'],
      ['[Image 3]', 'second', undefined],
    ])
  })

  it('gives a token to an image the text does not mention', () => {
    const draft = emptyDraft()
    restoreInto(draft, 'plain', [image('x')])
    expect(draft.text).toBe('plain [Image 1] ')
    expect(draft.attachments).toHaveLength(1)
  })

  it('ignores a prompt with neither text nor images', () => {
    const draft = emptyDraft()
    restoreInto(draft, '  ', [])
    expect(draft.text).toBe('')
  })
})

describe('submissionOf', () => {
  it('sends the text and the images still named in it', () => {
    const draft = emptyDraft()
    attachImage(draft, image('a'), undefined)
    attachImage(draft, image('b'), undefined)
    draft.text = draft.text.replace('[Image 1] ', 'plain ')
    expect(submissionOf(draft)).toEqual({ text: 'plain [Image 2] ', images: [image('b')] })
  })
})

describe('draft state', () => {
  it('is empty with only whitespace and no images', () => {
    const draft = emptyDraft()
    draft.text = ' \n'
    expect(isDraftEmpty(draft)).toBe(true)
    attachImage(draft, image('a'), undefined)
    expect(isDraftEmpty(draft)).toBe(false)
  })

  it('clears everything', () => {
    const draft = emptyDraft()
    draft.shell = true
    attachImage(draft, image('a'), undefined)
    clearDraft(draft)
    expect(draft).toEqual(emptyDraft())
  })
})

describe('commandSpans', () => {
  it('registers, shifts, and drops commandSpans accurately across edits', () => {
    const draft = emptyDraft()
    draft.text = 'please /rev and /te'
    const cursor1 = replaceTextWithCommandSpan(draft, 7, 11, '/review', 'review')
    expect(draft.text).toBe('please /review and /te')
    expect(cursor1).toBe(14)
    expect(draft.commandSpans).toEqual([{ start: 7, end: 14, name: 'review' }])

    const cursor2 = replaceTextWithCommandSpan(draft, 19, 22, '/test', 'test')
    expect(draft.text).toBe('please /review and /test')
    expect(cursor2).toBe(24)
    expect(draft.commandSpans).toEqual([
      { start: 7, end: 14, name: 'review' },
      { start: 19, end: 24, name: 'test' },
    ])

    // Inserting before shifts both spans; deleting inside drops only the damaged span.
    let next = 'now ' + draft.text
    draft.commandSpans = syncCommandSpans(draft.text, next, draft.commandSpans, 4)
    draft.text = next
    expect(draft.commandSpans).toEqual([
      { start: 11, end: 18, name: 'review' },
      { start: 23, end: 28, name: 'test' },
    ])

    // Editing inside /review drops /review while shifting /test back.
    next = draft.text.slice(0, 14) + draft.text.slice(16)
    draft.commandSpans = syncCommandSpans(draft.text, next, draft.commandSpans, 14)
    draft.text = next
    expect(draft.text).toBe('now please /reew and /test')
    expect(draft.commandSpans).toEqual([{ start: 21, end: 26, name: 'test' }])
  })

  it('handles repeated-character insertion before a leading span using cursor disambiguation', () => {
    const draft = emptyDraft()
    draft.text = '/rev'
    replaceTextWithCommandSpan(draft, 0, 4, '/review', 'review')
    const next = '//review'
    draft.commandSpans = syncCommandSpans(draft.text, next, draft.commandSpans, 1)
    expect(draft.commandSpans).toEqual([{ start: 1, end: 8, name: 'review' }])
  })

  it('snaps cursors, expands selections, and atomically deletes command tokens and image tokens', () => {
    const draft = emptyDraft()
    draft.text = 'look /rev here'
    replaceTextWithCommandSpan(draft, 5, 9, '/review', 'review')
    expect(snapCursor(draft, 6, 5)).toBe(12)
    expect(snapCursor(draft, 11, 12)).toBe(5)
    expect(snapCursor(draft, 7)).toBe(5) // nearest edge on click
    expect(snapCursor(draft, 10)).toBe(12)

    expect(expandSelection(draft, 2, 8)).toEqual({ start: 2, end: 12, changed: true })
    expect(deleteTokenAt(draft, 12, true)).toBe(5) // Backspace at end removes token + trailing space
    expect(draft.text).toBe('look here')
    expect(draft.commandSpans).toEqual([])

    draft.text = 'check /te'
    replaceTextWithCommandSpan(draft, 6, 9, '/test', 'test')
    expect(deleteTokenAt(draft, 6, false)).toBe(5) // Delete at start removes leading space + token at end
    expect(draft.text).toBe('check')
    expect(draft.commandSpans).toEqual([])
  })

  it('preserves and shifts commandSpans in restoreInto even across image renumbering', () => {
    const draft = emptyDraft()
    attachImage(draft, image('own'), undefined)
    restoreInto(
      draft,
      '[Image 1] /review',
      [{ ...image('x'), name: 'x.png' }],
      [{ start: 10, end: 17, name: 'review' }],
    )
    expect(draft.text).toBe('[Image 1]\n\n[Image 2] /review')
    expect(draft.commandSpans).toEqual([{ start: 21, end: 28, name: 'review' }])
  })
})
