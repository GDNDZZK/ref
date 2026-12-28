// Text from the model, from tools and from users must show as text. `v-html` is used for the
// Markdown output, so a script or an event handler in that text must never become an element:
// a script in the page could read the stored key (docs/web.md, "Known limits").

import { flushPromises, mount } from '@vue/test-utils'
import { createPinia } from 'pinia'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'
import type { Component } from 'vue'
import { chatScrollKey } from '../composables/chatScroll.ts'
import { chatSessionKey } from '../composables/chatSessionContext.ts'
import { createAppI18n } from '../i18n/index.ts'
import { renderMarkdown, renderPreviewMarkdown } from '../markdown/markdown.ts'
import { preloadMathEngine } from '../markdown/math.ts'
import type { CompactionBlock, MarkdownBlock, ReasoningBlock, ToolBlock, UserBlock } from '../model/blocks.ts'
import CompactionBlockView from './CompactionBlock.vue'
import MarkdownBlockView from './MarkdownBlock.vue'
import ReasoningBlockView from './ReasoningBlock.vue'
import RichContent from './RichContent.vue'
import ToolBody from './ToolBody.vue'
import UserBlockView from './UserBlock.vue'

declare global {
  interface Window {
    __xss?: number
  }
}

const PAYLOADS = [
  '<script>window.__xss = 1</script>',
  '<img src=x onerror="window.__xss = 1">',
  '<a href="javascript:window.__xss=1" onclick="window.__xss=1">click</a>',
  '<iframe src="https://example.invalid/"></iframe>',
  '<svg onload="window.__xss = 1"><circle/></svg>',
  '[link](javascript:window.__xss=1)',
  '![alt](x" onerror="window.__xss=1)',
  '<div style="background:url(javascript:1)">styled</div>',
  '```html\n<script>window.__xss = 1</script>\n```',
  '$\\href{javascript:alert(1)}{x}$',
  '$\\text{<img src=x onerror=alert(1)>}$',
  '$$\\href{javascript:alert(1)}{x}$$',
  '$$\\pmb{x} + \\fcolorbox{red}{blue}{y}$$',
]

// Anything that could run or load something. The app's own icons are SVG (Icon.vue, Chevron.vue).
const DANGEROUS = 'script, iframe, object, embed, style, [onerror], [onclick], [onload]'
const SHIKI_STYLE_PROP = /^--shiki-(light|dark)(?:-[a-z-]+)?$/
const UNSAFE_STYLE_VALUE = /url\s*\(|expression\s*\(|javascript:/i
const SCRIPT_URL = /^\s*javascript:/i
const SVG_DATA_URI_PREFIX = 'data:image/svg+xml;charset=utf-8,'

function expectInert(root: Element, what: string): void {
  expect(root.querySelector(DANGEROUS), what).toBeNull()
  for (const el of root.querySelectorAll('[style]')) {
    expect(el.matches('span.token'), `${what}: unexpected style on ${el.tagName}`).toBe(true)
    const style = el.getAttribute('style') ?? ''
    expect(UNSAFE_STYLE_VALUE.test(style), `${what}: unsafe style ${style}`).toBe(false)
    for (const decl of style.split(';')) {
      const trimmed = decl.trim()
      if (!trimmed) continue
      const colon = trimmed.indexOf(':')
      expect(colon, `${what}: malformed style ${style}`).toBeGreaterThan(0)
      const prop = trimmed.slice(0, colon).trim()
      const val = trimmed.slice(colon + 1).trim()
      expect(SHIKI_STYLE_PROP.test(prop), `${what}: unexpected style property ${prop}`).toBe(true)
      expect(val.length, `${what}: empty style value for ${prop}`).toBeGreaterThan(0)
    }
  }
  const foreignSvg = [...root.querySelectorAll('svg')].filter(
    (svg) => !svg.classList.contains('chevron') && !svg.parentElement?.classList.contains('icon'),
  )
  expect(foreignSvg, what).toEqual([])
  for (const link of root.querySelectorAll('a[href], img[src]')) {
    const url = link.getAttribute('href') ?? link.getAttribute('src') ?? ''
    expect(SCRIPT_URL.test(url), `${what}: ${url}`).toBe(false)
    if (link.tagName === 'IMG' && url.startsWith(SVG_DATA_URI_PREFIX)) {
      const decoded = decodeURIComponent(url.slice(SVG_DATA_URI_PREFIX.length))
      expect(decoded, `${what}: script in svg`).not.toMatch(/<script\b/i)
      expect(decoded, `${what}: foreignObject in svg`).not.toMatch(/<foreignObject\b/i)
      expect(decoded, `${what}: event attr in svg`).not.toMatch(/\son[a-z]+\s*=/i)
      expect(decoded, `${what}: javascript url in svg`).not.toMatch(/javascript:/i)
      expect(decoded, `${what}: style attr in svg`).not.toMatch(/\sstyle\s*=/i)
    }
  }
  expect(window.__xss, what).toBeUndefined()
}

const base = { messageId: 'm', streaming: false, stale: false }

function mountWith(component: Component, props: Record<string, unknown>) {
  const chatScroll = {
    scroller: ref(null),
    hoveredMessageId: ref(''),
    holdHeader: () => {},
    releaseHeader: () => {},
  }
  return mount(component, {
    props: props as never,
    attachTo: document.body,
    global: {
      plugins: [createPinia(), createAppI18n(['en'])],
      provide: {
        [chatScrollKey as symbol]: chatScroll,
        [chatSessionKey as symbol]: { thinkingExpanded: true },
      },
      stubs: { transition: false },
    },
  })
}

afterEach(() => {
  delete window.__xss
  document.body.innerHTML = ''
  vi.unstubAllGlobals()
})

describe('rendered text', () => {
  beforeAll(async () => {
    await preloadMathEngine()
  })

  it('the check itself notices a payload that became an element', () => {
    for (const payload of PAYLOADS.slice(0, 5)) {
      const host = document.createElement('div')
      host.innerHTML = payload
      expect(() => expectInert(host, payload), payload).toThrow()
      delete window.__xss
    }
  })

  it('preview inert HTML', () => {
    const source = [
      ...PAYLOADS,
      '<span data-preview="4" onclick="alert(1)">fake</span>',
      '[file](file:///fake.png) [nested][ref]',
      '[![<img onerror=x>](./图.png)](javascript:alert(1))',
      '[normal](https://img.example/a) ![alt](https://img.example/a)',
      '[ref]: ./图.png',
    ].join('\n\n')
    const { html, images } = renderPreviewMarkdown(source, false, source)
    const host = document.createElement('div')
    host.innerHTML = html
    expectInert(host, source)
    expect(host.querySelectorAll('[data-preview]')).toHaveLength(images.length)
    expect(host.querySelector('a[href^="file:"], a[href^="./"], a [data-preview]')).toBeNull()
    expect(host.querySelectorAll('a[href="https://img.example/a"]')).toHaveLength(1)
    expect(host.querySelectorAll('img:not([src^="data:image/svg+xml"])')).toHaveLength(0)
    expect(images.find((image) => image.src === './图.png')?.outerHref).toBeUndefined()
  })

  it('renderMarkdown keeps HTML out', () => {
    for (const payload of PAYLOADS) {
      const host = document.createElement('div')
      host.innerHTML = renderMarkdown(payload)
      expectInert(host, payload)
    }
  })

  it('model text becomes text', () => {
    for (const payload of PAYLOADS) {
      const block: MarkdownBlock = { ...base, key: 'k', kind: 'markdown', text: payload }
      const wrapper = mountWith(MarkdownBlockView, { block })
      expectInert(wrapper.element, payload)
      wrapper.unmount()
    }
  })

  it('shows the angle brackets of a payload as characters', () => {
    const block: MarkdownBlock = { ...base, key: 'k', kind: 'markdown', text: PAYLOADS[0]! }
    const wrapper = mountWith(MarkdownBlockView, { block })
    expect(wrapper.text()).toContain('<script>window.__xss = 1</script>')
  })

  it('reasoning becomes text', () => {
    for (const payload of PAYLOADS) {
      const block: ReasoningBlock = { ...base, key: 'k', kind: 'reasoning', text: payload }
      const wrapper = mountWith(ReasoningBlockView, { block })
      expectInert(wrapper.element, payload)
      wrapper.unmount()
    }
  })

  it('a compaction summary becomes text', async () => {
    for (const payload of PAYLOADS) {
      const block: CompactionBlock = {
        ...base,
        key: 'k',
        kind: 'compaction',
        text: `Raw: ${payload}`,
        get displayText(): string {
          return payload
        },
        time: 0,
        last: false,
      }
      const wrapper = mountWith(CompactionBlockView, { block })
      await wrapper.find('button.pill').trigger('click')
      expect(wrapper.getComponent(RichContent).props('text')).toBe(payload)
      expectInert(wrapper.element, payload)
      wrapper.unmount()
    }
  })

  it('a user message, typed or from the shell, becomes text', () => {
    for (const source of ['human', 'shell'] as const) {
      for (const payload of PAYLOADS) {
        const block: UserBlock = {
          ...base,
          key: 'k',
          kind: 'user',
          text: payload,
          source,
          senderId: undefined,
          senderName: undefined,
          peerMessageId: undefined,
          opensTurn: false,
          time: 0,
          copyable: true,
          images: [],
        }
        const wrapper = mountWith(UserBlockView, { block, fresh: false })
        expectInert(wrapper.element, `${source}: ${payload}`)
        wrapper.unmount()
      }
    }
  })
  it('peer and spawn messages render safely after expanding', async () => {
    for (const source of ['peer', 'spawn'] as const) {
      for (const payload of PAYLOADS) {
        const rawText =
          source === 'peer'
            ? `[Message from session "worker" (id ses_p)]\n${payload}\n[Reply with send_message to "ses_p"]`
            : `[Session created by "main" (id ses_s)]\n${payload}\n[When you finish or get blocked, report back.]`
        const block: UserBlock = {
          ...base,
          key: `k-${source}`,
          kind: 'user',
          text: rawText,
          source,
          senderId: source === 'peer' ? 'ses_p' : 'ses_s',
          senderName: source === 'peer' ? 'worker' : 'main',
          peerMessageId: undefined,
          opensTurn: true,
          time: 0,
          copyable: true,
          images: [],
        }
        const wrapper = mountWith(UserBlockView, { block, fresh: false })
        await wrapper.get('button.fold-toggle').trigger('click')
        expectInert(wrapper.element, `${source}: ${payload}`)
        wrapper.unmount()
      }
    }
  })

  it('tool output and arguments become text', () => {
    for (const payload of PAYLOADS) {
      const block: ToolBlock = {
        ...base,
        key: 'k',
        kind: 'tool',
        callId: 'c',
        name: 'bash',
        purpose: payload,
        state: 'done',
        input: { command: payload },
        rawInput: '',
        output: payload,
        meta: { exit_code: 0 },
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        question: undefined,
        images: [],
      }
      const wrapper = mountWith(ToolBody, { block })
      expectInert(wrapper.element, payload)
      wrapper.unmount()
    }
  })

  it('peer tool quotes and labels render safely with RichContent', () => {
    for (const payload of PAYLOADS) {
      const block: ToolBlock = {
        ...base,
        key: 'k-peer',
        kind: 'tool',
        callId: 'c-peer',
        name: 'send_message',
        purpose: 'Send message',
        state: 'done',
        input: { to: payload, message: payload },
        rawInput: '',
        output: payload,
        meta: null,
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        question: undefined,
        images: [],
      }
      const wrapper = mountWith(ToolBody, { block })
      expectInert(wrapper.element, `peer tool: ${payload}`)
      wrapper.unmount()
    }
  })

  it('renders math XSS payloads safely without style attributes or dangerous URLs', () => {
    const mathPayloads = [
      '$\\href{javascript:alert(1)}{x}$',
      '$\\text{<img src=x onerror=alert(1)>}$',
      '$$\\url{javascript:alert(1)}$$',
      '$$\\htmlStyle{color:red}{x}$$',
      '$$\\pmb{x} + \\fcolorbox{red}{blue}{y}$$',
    ]
    for (const payload of mathPayloads) {
      const host = document.createElement('div')
      host.innerHTML = renderMarkdown(payload)
      expectInert(host, payload)
      for (const el of host.querySelectorAll('[href], [src]')) {
        const url = el.getAttribute('href') ?? el.getAttribute('src') ?? ''
        expect(SCRIPT_URL.test(url), `${payload}: ${url}`).toBe(false)
      }
    }
  })
  it('allows only Shiki CSS custom properties on span.token style attributes', () => {
    const valid = document.createElement('div')
    valid.innerHTML =
      '<pre class="source"><span class="token" style="--shiki-light: #0057ae; --shiki-dark: #27aeae;">x</span></pre>'
    expectInert(valid, 'valid shiki token style')

    for (const html of [
      '<div style="color: red">x</div>',
      '<span class="token" style="color: red">x</span>',
      '<span class="token" style="--shiki-light: url(javascript:1)">x</span>',
      '<span class="token" style="--shiki-dark: expression(alert(1))">x</span>',
    ]) {
      const host = document.createElement('div')
      host.innerHTML = html
      expect(() => expectInert(host, html), html).toThrow()
    }
  })

  it('highlighted tool views stay inert', async () => {
    const bashWrapper = mountWith(ToolBody, {
      block: {
        ...base,
        key: 'k-bash',
        kind: 'tool',
        callId: 'c-bash',
        name: 'bash',
        purpose: 'Run',
        state: 'done',
        input: { command: 'echo "<script>window.__xss = 1</script>"' },
        rawInput: '',
        output: '<img src=x onerror="window.__xss = 1">',
        meta: { exit_code: 0 },
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        question: undefined,
        images: [],
      } satisfies ToolBlock,
    })
    await flushPromises()
    await vi.waitFor(() => expect(bashWrapper.find('pre.command span.token[style]').exists()).toBe(true))
    expectInert(bashWrapper.element, 'highlighted bash')
    bashWrapper.unmount()

    const editWrapper = mountWith(ToolBody, {
      block: {
        ...base,
        key: 'k-edit',
        kind: 'tool',
        callId: 'c-edit',
        name: 'edit',
        purpose: 'Edit',
        state: 'done',
        input: { path: 'src/a.ts', content: '<script>window.__xss = 1</script>' },
        rawInput: '',
        output: 'Edited src/a.ts',
        meta: {
          path: 'src/a.ts',
          diff: [
            '@@ -1,1 +1,1 @@',
            '-const a = "<div onclick=alert(1)>";',
            '+const a = "<script>window.__xss = 1</script>";',
            '',
          ].join('\n'),
          added: 1,
          removed: 1,
        },
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        question: undefined,
        images: [],
      } satisfies ToolBlock,
    })
    await flushPromises()
    await vi.waitFor(() => expect(editWrapper.find('.row .token').exists()).toBe(true))
    expectInert(editWrapper.element, 'highlighted edit')
    editWrapper.unmount()

    const genericWrapper = mountWith(ToolBody, {
      block: {
        ...base,
        key: 'k-generic',
        kind: 'tool',
        callId: 'c-generic',
        name: 'custom_tool',
        purpose: 'Generic',
        state: 'done',
        input: { html: '<script>window.__xss = 1</script>', count: 1 },
        rawInput: '',
        output: '<svg onload="window.__xss = 1"><circle/></svg>',
        meta: null,
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        question: undefined,
        images: [],
      } satisfies ToolBlock,
    })
    await flushPromises()
    await vi.waitFor(() => expect(genericWrapper.find('pre.text span.token[style]').exists()).toBe(true))
    expectInert(genericWrapper.element, 'highlighted generic')
    genericWrapper.unmount()

    const readWrapper = mountWith(ToolBody, {
      block: {
        ...base,
        key: 'k-read',
        kind: 'tool',
        callId: 'c-read',
        name: 'read',
        purpose: 'Read',
        state: 'done',
        input: { path: 'src/a.ts' },
        rawInput: '',
        output: '[src/a.ts#1a2b]\n1:const a = "<script>window.__xss = 1</script>";\n',
        meta: null,
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        question: undefined,
        images: [],
      } satisfies ToolBlock,
    })
    await flushPromises()
    await vi.waitFor(() => expect(readWrapper.find('.row .token').exists()).toBe(true))
    const readTexts = readWrapper.findAll('.rows .text')
    expect(readTexts.length).toBeGreaterThan(0)
    for (const node of readTexts) expectInert(node.element, 'highlighted read')
    readWrapper.unmount()

    const grepWrapper = mountWith(ToolBody, {
      block: {
        ...base,
        key: 'k-grep',
        kind: 'tool',
        callId: 'c-grep',
        name: 'grep',
        purpose: 'Grep',
        state: 'done',
        input: { pattern: 'xss' },
        rawInput: '',
        output: [
          '[src/a.ts#1a2b]',
          '*1:const a = "<script>window.__xss = 1</script>";',
          ' 2:<img src=x onerror="window.__xss = 1">',
          '',
        ].join('\n'),
        meta: { matches: 1, files: 1 },
        time: 0,
        timeEnd: 1,
        runAt: null,
        permission: undefined,
        question: undefined,
        images: [],
      } satisfies ToolBlock,
    })
    await flushPromises()
    await vi.waitFor(() => expect(grepWrapper.find('.row .token').exists()).toBe(true))
    const grepTexts = grepWrapper.findAll('.rows .text')
    expect(grepTexts.length).toBeGreaterThan(0)
    for (const node of grepTexts) expectInert(node.element, 'highlighted grep')
    grepWrapper.unmount()
  })
})
