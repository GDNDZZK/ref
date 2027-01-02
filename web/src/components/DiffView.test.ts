import { flushPromises, mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'
import type { Ref } from 'vue'
import { paneVisibleKey } from '../composables/chatSessionContext.ts'
import type { RowTokens } from '../highlight/rowTokens.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { DiffRow } from '../model/toolContent.ts'
import { useNoticesStore } from '../stores/notices.ts'
import CopyArea from './CopyArea.vue'
import DiffView from './DiffView.vue'
import { PREVIEW_LINES } from './toolLimits.ts'

interface HighlightCall {
  rows: readonly DiffRow[]
  path: string
  signal: AbortSignal | undefined
  resolve: (tokens: RowTokens | undefined) => void
  reject: (error: unknown) => void
}

const mocks = vi.hoisted(() => ({
  calls: [] as HighlightCall[],
  autoResolve: false,
}))

function fakeTokens(rows: readonly DiffRow[], label = 'tok'): RowTokens {
  return rows.map((row) =>
    row.kind === 'added' || row.kind === 'removed' || row.kind === 'context'
      ? [{ content: `${label}:${row.text}`, style: { '--shiki-light': '#000' } }]
      : undefined,
  )
}

vi.mock('../highlight/rowTokens.ts', () => ({
  highlightDiffRows: (rows: readonly DiffRow[], path: string, signal?: AbortSignal) => {
    if (mocks.autoResolve) {
      const entry: HighlightCall = {
        rows,
        path,
        signal,
        resolve: () => {},
        reject: () => {},
      }
      mocks.calls.push(entry)
      return Promise.resolve(signal?.aborted ? undefined : fakeTokens(rows))
    }
    return new Promise<RowTokens | undefined>((resolve, reject) => {
      mocks.calls.push({ rows, path, signal, resolve, reject })
    })
  },
}))

afterEach(() => {
  mocks.calls.length = 0
  mocks.autoResolve = false
})

function makeDiff(lineCount: number, prefix = 'v'): string {
  const lines = ['@@ -1,1 +1,1 @@']
  for (let i = 1; i < lineCount; i++) {
    lines.push(i % 2 === 1 ? `+const ${prefix}${i} = ${i};` : `-const old_${prefix}${i} = ${i};`)
  }
  return lines.join('\n')
}

function mountDiffView(
  props: { diff: string; maxRows?: number; path?: string; active?: boolean },
  options: { paneVisible?: Ref<boolean> } = {},
) {
  const pinia = createPinia()
  setActivePinia(pinia)
  const notices = useNoticesStore(pinia)
  const paneVisible = options.paneVisible ?? ref(true)
  const wrapper = mount(DiffView, {
    props,
    global: {
      plugins: [pinia, createAppI18n(['en'])],
      provide: {
        [paneVisibleKey as symbol]: paneVisible,
      },
    },
  })
  return { wrapper, notices, paneVisible }
}

describe('DiffView', () => {
  it('never invokes Shiki in maxRows preview mode while keeping row classes, signs, and hidden count', async () => {
    const diff = makeDiff(25)
    const { wrapper } = mountDiffView({ diff, maxRows: 8, path: 'src/a.ts' })
    await flushPromises()

    expect(mocks.calls).toHaveLength(0)
    expect(wrapper.findAll('.row')).toHaveLength(8)
    expect(wrapper.find('.row.hunk').exists()).toBe(true)
    expect(wrapper.find('.row.added .sign').text()).toBe('+')
    expect(wrapper.find('.row.removed .sign').text()).toBe('-')
    expect(wrapper.find('.token').exists()).toBe(false)
    expect(wrapper.get('.more-note').text()).toBe('+17 more')
    wrapper.unmount()
  })

  it('bounds preview highlighting to PREVIEW_LINES, expands on click, and resets showAll on change', async () => {
    mocks.autoResolve = true
    const total = PREVIEW_LINES + 15
    const diff = makeDiff(total, 'first')
    const { wrapper } = mountDiffView({ diff, path: 'src/a.ts' })
    await flushPromises()

    expect(wrapper.getComponent(CopyArea).props('text')).toBe(diff)
    expect(mocks.calls).toHaveLength(1)
    expect(mocks.calls[0]?.rows).toHaveLength(PREVIEW_LINES)
    expect(mocks.calls[0]?.path).toBe('src/a.ts')
    expect(wrapper.findAll('.row')).toHaveLength(PREVIEW_LINES)
    expect(wrapper.find('.more').exists()).toBe(true)
    expect(wrapper.find('.row.added .token').exists()).toBe(true)

    await wrapper.get('.more').trigger('click')
    await flushPromises()
    expect(mocks.calls).toHaveLength(2)
    expect(mocks.calls[0]?.signal?.aborted).toBe(true)
    expect(mocks.calls[1]?.rows).toHaveLength(total)
    expect(wrapper.findAll('.row')).toHaveLength(total)
    expect(wrapper.find('.more').exists()).toBe(false)

    const nextDiff = makeDiff(total, 'second')
    await wrapper.setProps({ diff: nextDiff })
    await flushPromises()
    expect(mocks.calls).toHaveLength(3)
    expect(mocks.calls[1]?.signal?.aborted).toBe(true)
    expect(mocks.calls[2]?.rows).toHaveLength(PREVIEW_LINES)
    expect(wrapper.findAll('.row')).toHaveLength(PREVIEW_LINES)
    expect(wrapper.find('.more').exists()).toBe(true)

    await wrapper.get('.more').trigger('click')
    await flushPromises()
    expect(wrapper.findAll('.row')).toHaveLength(total)

    await wrapper.setProps({ path: 'src/b.ts' })
    await flushPromises()
    expect(mocks.calls[mocks.calls.length - 1]?.rows).toHaveLength(PREVIEW_LINES)
    expect(mocks.calls[mocks.calls.length - 1]?.path).toBe('src/b.ts')
    expect(wrapper.findAll('.row')).toHaveLength(PREVIEW_LINES)
    wrapper.unmount()
  })

  it('skips highlighting when inactive or hidden, and aborts and releases tokens on collapse', async () => {
    const total = PREVIEW_LINES + 10
    const diff = makeDiff(total)

    const inactive = mountDiffView({ diff, path: 'src/a.ts', active: false })
    await flushPromises()
    expect(mocks.calls).toHaveLength(0)
    inactive.wrapper.unmount()

    const paneVisible = ref(false)
    const hiddenPane = mountDiffView({ diff, path: 'src/a.ts', active: true }, { paneVisible })
    await flushPromises()
    expect(mocks.calls).toHaveLength(0)

    paneVisible.value = true
    await flushPromises()
    expect(mocks.calls).toHaveLength(1)
    const firstCall = mocks.calls[0]!
    expect(firstCall.signal?.aborted).toBe(false)

    await hiddenPane.wrapper.setProps({ active: false })
    expect(firstCall.signal?.aborted).toBe(true)
    firstCall.resolve(fakeTokens(firstCall.rows, 'stale'))
    await flushPromises()
    expect(hiddenPane.wrapper.find('.token').exists()).toBe(false)

    mocks.autoResolve = true
    await hiddenPane.wrapper.setProps({ active: true })
    await flushPromises()
    expect(hiddenPane.wrapper.find('.row.added .token').exists()).toBe(true)

    await hiddenPane.wrapper.get('.more').trigger('click')
    await flushPromises()
    expect(hiddenPane.wrapper.findAll('.row')).toHaveLength(total)

    await hiddenPane.wrapper.setProps({ active: false })
    await flushPromises()
    expect(hiddenPane.wrapper.find('.token').exists()).toBe(false)
    expect(hiddenPane.wrapper.findAll('.row')).toHaveLength(PREVIEW_LINES)

    await hiddenPane.wrapper.setProps({ active: true })
    await flushPromises()
    expect(hiddenPane.wrapper.findAll('.row')).toHaveLength(PREVIEW_LINES)
    expect(hiddenPane.wrapper.find('.more').exists()).toBe(true)
    hiddenPane.wrapper.unmount()
  })

  it('aborts in-flight highlighting on change and unmount without landing stale results or errors', async () => {
    const diff1 = makeDiff(4, 'one')
    const diff2 = makeDiff(4, 'two')
    const { wrapper, notices } = mountDiffView({ diff: diff1, path: 'src/one.ts' })
    expect(mocks.calls).toHaveLength(1)
    const first = mocks.calls[0]!

    await wrapper.setProps({ diff: diff2, path: 'src/two.ts' })
    expect(first.signal?.aborted).toBe(true)
    expect(mocks.calls).toHaveLength(2)
    const second = mocks.calls[1]!

    second.resolve(fakeTokens(second.rows, 'fresh'))
    await flushPromises()
    expect(wrapper.get('.row.added .token').text()).toContain('fresh:')

    first.resolve(fakeTokens(first.rows, 'stale'))
    await flushPromises()
    expect(wrapper.get('.row.added .token').text()).toContain('fresh:')
    expect(notices.notices).toHaveLength(0)

    await wrapper.setProps({ path: 'src/three.ts' })
    const third = mocks.calls[2]!
    wrapper.unmount()
    expect(third.signal?.aborted).toBe(true)
    third.reject(new Error('late error after unmount'))
    await flushPromises()
    expect(notices.notices).toHaveLength(0)
  })

  it('reports real highlighting failures via notices while keeping plain text visible', async () => {
    const diff = makeDiff(4, 'err')
    const { wrapper, notices } = mountDiffView({ diff, path: 'src/a.ts' })
    expect(mocks.calls).toHaveLength(1)
    mocks.calls[0]!.reject(new Error('grammar failed'))
    await flushPromises()

    expect(notices.notices).toHaveLength(1)
    expect(notices.notices[0]?.level).toBe('error')
    expect(notices.notices[0]?.text).toContain('grammar failed')
    expect(wrapper.find('.token').exists()).toBe(false)
    expect(wrapper.get('.row.added .text').text()).toBe('const err1 = 1;')
    wrapper.unmount()
  })
})
