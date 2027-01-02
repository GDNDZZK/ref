import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import type { ExportImage, ImageAction } from '../composables/imageExport.ts'
import { createAppI18n } from '../i18n/index.ts'
import type { CodeBlock as CodeBlockModel } from '../model/blocks.ts'
import { useSettingsStore } from '../stores/settings.ts'
import { colors } from '../theme/generated/theme.ts'
import BlockView from './BlockView.vue'
import CodeBlock from './CodeBlock.vue'
import DiagramCard from './DiagramCard.vue'
import RichContent from './RichContent.vue'
import SvgBlock from './SvgBlock.vue'

const exportImageSpy = vi.hoisted(() => vi.fn())

vi.mock('../composables/imageExport.ts', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../composables/imageExport.ts')>()
  return {
    ...actual,
    exportImage: (image: ExportImage, action: ImageAction, signal: AbortSignal) =>
      exportImageSpy(image, action, signal),
  }
})

const TRIAL_MAX_MS = 2000

const VALID_SVG = [
  '<!-- original comment -->',
  '<svg viewBox="0 0 160 80">',
  '  <rect x="4" y="4" width="152" height="72" rx="6" fill="#325aaf"/>',
  '  <text x="80" y="46" fill="#ffffff" text-anchor="middle">Hello</text>',
  '</svg>',
].join('\n')
const SECOND_SVG = '<svg viewBox="0 0 120 60"><circle cx="60" cy="30" r="24" fill="#2e9d5b"/></svg>'
const STREAM_PARTIAL =
  '<svg viewBox="0 0 160 80"><rect x="4" y="4" width="60" height="40" fill="#325aaf"/><rect x="70"'
const STREAM_PARTIAL_2 =
  '<svg viewBox="0 0 160 80"><rect x="4" y="4" width="60" height="40" fill="#325aaf"/><circle cx="110" cy="40" r="18" fill="#2e9d5b"/>'
const STREAM_PARTIAL_3 =
  '<svg viewBox="0 0 160 80"><rect x="4" y="4" width="60" height="40" fill="#325aaf"/><circle cx="110" cy="40" r="18" fill="#2e9d5b"/><rect x="130" y="10" width="20" height="20" fill="#e0a400"/>'
const STREAM_UNSAFE =
  '<svg viewBox="0 0 160 80"><rect x="4" y="4" width="60" height="40" fill="#325aaf"/><script>x</script>'

const mounted: VueWrapper[] = []
let createdUrls: string[] = []
let revokedUrls: string[] = []
let urlCounter = 0

function stubMatchMedia(dark = false): void {
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: dark && query.includes('prefers-color-scheme: dark'),
    addEventListener: () => {},
  }))
}

function makeBlock(overrides: Partial<CodeBlockModel> = {}): CodeBlockModel {
  return {
    kind: 'code',
    key: 'm1:0',
    messageId: 'm1',
    streaming: false,
    stale: false,
    language: 'svg',
    text: VALID_SVG,
    fenceClosed: true,
    ...overrides,
  }
}

function mountSvgBlock(block: CodeBlockModel): VueWrapper {
  const wrapper = mount(SvgBlock, {
    props: { block },
    attachTo: document.body,
    global: {
      plugins: [createPinia(), createAppI18n(['en'])],
    },
  })
  mounted.push(wrapper)
  return wrapper
}

beforeEach(() => {
  localStorage.clear()
  exportImageSpy.mockReset()
  exportImageSpy.mockResolvedValue(undefined)
  setActivePinia(createPinia())
  stubMatchMedia(false)
  createdUrls = []
  revokedUrls = []
  urlCounter = 0
  vi.spyOn(URL, 'createObjectURL').mockImplementation((object: Blob | MediaSource) => {
    expect(object).toBeInstanceOf(Blob)
    expect((object as Blob).type).toBe('image/svg+xml;charset=utf-8')
    urlCounter += 1
    const url = `blob:svg-test-${urlCounter}`
    createdUrls.push(url)
    return url
  })
  vi.spyOn(URL, 'revokeObjectURL').mockImplementation((url: string) => {
    revokedUrls.push(url)
  })
})

afterEach(() => {
  mounted.splice(0).forEach((wrapper) => wrapper.unmount())
  vi.useRealTimers()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  document.body.innerHTML = ''
})

describe('SvgBlock', () => {
  it('stays plain source without Blob URLs or errors when the fence is not closed', async (): Promise<void> => {
    const wrapper = mountSvgBlock(makeBlock({ fenceClosed: false, streaming: false }))

    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.get('pre.source').element.textContent).toBe(VALID_SVG)
    expect(wrapper.find('.error-banner').exists()).toBe(false)
    expect(wrapper.find('button.view-toggle').exists()).toBe(false)
    expect(createdUrls).toEqual([])
    expect(revokedUrls).toEqual([])
  })

  it('renders a closed SVG via Blob URL, gates lightbox on load, toggles source and backdrop, copies raw text, and revokes on unmount', async (): Promise<void> => {
    const wrapper = mountSvgBlock(makeBlock())

    expect(createdUrls).toEqual(['blob:svg-test-1'])
    const img = wrapper.get('.svg-block img.diagram')
    expect(img.attributes('src')).toBe('blob:svg-test-1')
    expect(img.attributes('draggable')).toBe('false')
    expect(wrapper.get('.diagram-container').classes()).toContain('svg-backdrop-light')
    expect(wrapper.get('button.backdrop-toggle').text()).toBe('Dark background')

    // Lightbox does not open before the SVG image finishes loading.
    await wrapper.get('button.diagram-button').trigger('click')
    await nextTick()
    expect(document.body.querySelector('.scrim')).toBeNull()

    // Toggle backdrop without regenerating the Blob URL.
    await wrapper.get('button.backdrop-toggle').trigger('click')
    await nextTick()
    expect(wrapper.get('.diagram-container').classes()).toContain('svg-backdrop-dark')
    expect(wrapper.get('button.backdrop-toggle').text()).toBe('Light background')
    expect(createdUrls).toHaveLength(1)

    // Load enables lightbox and passes the chosen dark backdrop.
    await img.trigger('load')
    await wrapper.get('button.diagram-button').trigger('click')
    await nextTick()
    const lightboxPicture = document.body.querySelector('.scrim img.picture') as HTMLImageElement | null
    expect(lightboxPicture).not.toBeNull()
    expect(lightboxPicture?.getAttribute('src')).toBe('blob:svg-test-1')
    expect(lightboxPicture?.classList.contains('svg-backdrop-dark')).toBe(true)
    ;(document.body.querySelector('.scrim button.close') as HTMLButtonElement).click()
    await nextTick()
    expect(document.body.querySelector('.scrim')).toBeNull()

    // Toggling to source keeps the Blob URL and copies the exact original text.
    await wrapper.get('button.view-toggle').trigger('click')
    expect(wrapper.get('pre.source').element.textContent).toBe(VALID_SVG)
    expect(revokedUrls).toEqual([])

    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined)
    vi.stubGlobal('navigator', { clipboard: { writeText } })
    await wrapper.get('.actions button:last-child').trigger('click')
    expect(writeText).toHaveBeenCalledWith(VALID_SVG)

    // Toggling back reuses the same Blob URL and preserves the manual backdrop choice.
    await wrapper.get('button.view-toggle').trigger('click')
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-1')
    expect(wrapper.get('.diagram-container').classes()).toContain('svg-backdrop-dark')
    expect(createdUrls).toHaveLength(1)

    wrapper.unmount()
    expect(revokedUrls).toEqual(['blob:svg-test-1'])
  })

  it('falls back to source on invalid closed SVG and on card or lightbox decode failure while ignoring stale errors', async (): Promise<void> => {
    const invalid = mountSvgBlock(makeBlock({ text: '<svg viewBox="0 0 10 10"><script>1</script></svg>' }))
    expect(invalid.find('img.diagram').exists()).toBe(false)
    expect(invalid.get('.error-banner').text()).toBe('Failed to preview SVG')
    expect(createdUrls).toEqual([])
    invalid.unmount()

    const wrapper = mountSvgBlock(makeBlock())
    expect(createdUrls).toEqual(['blob:svg-test-1'])

    // Replace SVG content with a second valid SVG; old URL revokes on nextTick.
    await wrapper.setProps({ block: makeBlock({ text: SECOND_SVG }) })
    await nextTick()
    expect(createdUrls).toEqual(['blob:svg-test-1', 'blob:svg-test-2'])
    expect(revokedUrls).toEqual(['blob:svg-test-1'])
    // Stale decode errors from a replaced URL do not corrupt the active diagram.
    wrapper.findComponent(DiagramCard).vm.$emit('decodeFailed', 'blob:svg-test-1')
    await nextTick()
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-2')
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    // A decode failure on the current image inside the lightbox closes it and falls back to source.
    await wrapper.get('img.diagram').trigger('load')
    await wrapper.get('button.diagram-button').trigger('click')
    await nextTick()
    const picture = document.body.querySelector('.scrim img.picture') as HTMLImageElement
    picture.dispatchEvent(new Event('error'))
    await nextTick()
    await nextTick()
    expect(document.body.querySelector('.scrim')).toBeNull()
    expect(wrapper.find('img.diagram').exists()).toBe(false)
    expect(wrapper.get('.error-banner').text()).toBe('Failed to preview SVG')
    expect(revokedUrls).toEqual(['blob:svg-test-1', 'blob:svg-test-2'])

    wrapper.unmount()
    expect(revokedUrls).toHaveLength(createdUrls.length)
  })

  it('progressively previews while streaming, preserves last valid frame, finalizes on close, and falls back when truncated', async (): Promise<void> => {
    vi.useFakeTimers()
    const wrapper = mountSvgBlock(
      makeBlock({
        streaming: true,
        fenceClosed: false,
        text: '<svg viewBox="0 0 160 80"><defs><style>.a{fill:#fff}',
      }),
    )

    // Still inside <defs>/<style>: skips trial render without error.
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(createdUrls).toEqual([])
    expect(wrapper.find('pre.source').exists()).toBe(true)
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    // First complete visible element arrives while trailing tag is partial.
    await wrapper.setProps({
      block: makeBlock({ streaming: true, fenceClosed: false, text: STREAM_PARTIAL }),
    })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(createdUrls).toEqual(['blob:svg-test-1'])
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-1')
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    // Mid-stream unsafe tag is rejected silently, keeping lastValid visible.
    await wrapper.setProps({
      block: makeBlock({ streaming: true, fenceClosed: false, text: STREAM_UNSAFE }),
    })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-1')
    expect(wrapper.find('.error-banner').exists()).toBe(false)

    // Stream ends with closed fence -> formal preview replaces trial and revokes trial URL.
    await wrapper.setProps({ block: makeBlock({ streaming: false, fenceClosed: true, text: VALID_SVG }) })
    await nextTick()
    expect(createdUrls).toEqual(['blob:svg-test-1', 'blob:svg-test-2'])
    expect(revokedUrls).toEqual(['blob:svg-test-1'])
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-2')
    wrapper.unmount()
    expect(revokedUrls).toEqual(['blob:svg-test-1', 'blob:svg-test-2'])

    // Truncated stream (ends with fenceClosed: false) clears temporary preview and shows plain source.
    const truncated = mountSvgBlock(
      makeBlock({
        key: 'm2:0',
        streaming: true,
        fenceClosed: false,
        text: '<svg viewBox="0 0 100 100"><rect width="40" height="40" fill="#325aaf"/>',
      }),
    )
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(truncated.find('img.diagram').exists()).toBe(true)

    await truncated.setProps({
      block: makeBlock({
        key: 'm2:0',
        streaming: false,
        fenceClosed: false,
        text: '<svg viewBox="0 0 100 100"><rect width="40" height="40" fill="#325aaf"/>',
      }),
    })
    await nextTick()
    expect(truncated.find('img.diagram').exists()).toBe(false)
    expect(truncated.find('pre.source').exists()).toBe(true)
    expect(truncated.find('.error-banner').exists()).toBe(false)
    truncated.unmount()
    expect(revokedUrls).toHaveLength(createdUrls.length)
  })

  it('keeps the last decoded streaming frame when a newer streaming candidate fails to decode and revokes only once', async (): Promise<void> => {
    vi.useFakeTimers()
    const wrapper = mountSvgBlock(
      makeBlock({
        key: 'm3:0',
        streaming: true,
        fenceClosed: false,
        text: STREAM_PARTIAL,
      }),
    )

    // First trial frame renders and finishes loading -> becomes lastValid.
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(createdUrls).toEqual(['blob:svg-test-1'])
    await wrapper.get('img.diagram').trigger('load')
    await nextTick()
    expect(revokedUrls).toEqual([])

    // Second trial frame arrives; previous loaded URL stays retained until the new frame decodes.
    await wrapper.setProps({
      block: makeBlock({ key: 'm3:0', streaming: true, fenceClosed: false, text: STREAM_PARTIAL_2 }),
    })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(createdUrls).toEqual(['blob:svg-test-1', 'blob:svg-test-2'])
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-2')
    expect(revokedUrls).toEqual([])

    // Second trial frame fails to decode -> falls back to lastValid and revokes only the failed URL.
    await wrapper.get('img.diagram').trigger('error')
    await nextTick()
    await nextTick()
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-1')
    expect(wrapper.find('.error-banner').exists()).toBe(false)
    expect(revokedUrls).toEqual(['blob:svg-test-2'])

    // Third trial frame loads successfully -> previous lastValid URL is now revoked.
    await wrapper.setProps({
      block: makeBlock({ key: 'm3:0', streaming: true, fenceClosed: false, text: STREAM_PARTIAL_3 }),
    })
    vi.advanceTimersByTime(TRIAL_MAX_MS)
    await nextTick()
    expect(createdUrls).toEqual(['blob:svg-test-1', 'blob:svg-test-2', 'blob:svg-test-3'])
    expect(wrapper.get('img.diagram').attributes('src')).toBe('blob:svg-test-3')
    expect(revokedUrls).toEqual(['blob:svg-test-2'])

    await wrapper.get('img.diagram').trigger('load')
    await nextTick()
    expect(revokedUrls).toEqual(['blob:svg-test-2', 'blob:svg-test-1'])

    wrapper.unmount()
    expect(revokedUrls).toEqual(['blob:svg-test-2', 'blob:svg-test-1', 'blob:svg-test-3'])
  })

  it('follows theme switches until overridden and routes both BlockView and RichContent entries', async (): Promise<void> => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const i18n = createAppI18n(['en'])

    const blockWrapper = mount(BlockView, {
      props: {
        block: makeBlock({ language: 'SVG' }),
        fresh: false,
        leaving: false,
      },
      attachTo: document.body,
      global: { plugins: [pinia, i18n] },
    })
    mounted.push(blockWrapper)

    expect(blockWrapper.findComponent(SvgBlock).exists()).toBe(true)
    expect(blockWrapper.get('.diagram-container').classes()).toContain('svg-backdrop-light')

    const settings = useSettingsStore(pinia)
    settings.update((draft) => {
      draft.theme = 'dark'
    })
    await nextTick()
    expect(blockWrapper.get('.diagram-container').classes()).toContain('svg-backdrop-dark')

    const richWrapper = mount(RichContent, {
      props: {
        keyPrefix: 'rich',
        text: `\`\`\`svg\n${SECOND_SVG}\n\`\`\`\n\n\`\`\`xml\n<svg viewBox="0 0 10 10"/>\n\`\`\``,
      },
      attachTo: document.body,
      global: { plugins: [pinia, i18n] },
    })
    mounted.push(richWrapper)

    expect(richWrapper.findAllComponents(SvgBlock)).toHaveLength(1)
    expect(richWrapper.findAllComponents(CodeBlock)).toHaveLength(1)
    expect(richWrapper.find('.svg-block img.diagram').exists()).toBe(true)

    blockWrapper.unmount()
    richWrapper.unmount()
    expect(revokedUrls).toHaveLength(createdUrls.length)
  })

  it('opens 3-item diagram menu only after load, exports active backdrop, and resets on toggle', async () => {
    const wrapper = mountSvgBlock(makeBlock())
    const btn = wrapper.get('button.diagram-button').element
    const img = wrapper.get('img.diagram')

    // Before image load, right-click does not open menu.
    const beforeLoad = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
    img.element.dispatchEvent(beforeLoad)
    await nextTick()
    expect(beforeLoad.defaultPrevented).toBe(false)
    expect(document.body.querySelector('.menu')).toBeNull()

    // After load, right-clicking button padding outside <img> does not open menu.
    await img.trigger('load')
    const onPadding = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
    btn.dispatchEvent(onPadding)
    await nextTick()
    expect(onPadding.defaultPrevented).toBe(false)
    expect(document.body.querySelector('.menu')).toBeNull()

    // Right-clicking the loaded <img> opens 3-item menu with light backdrop and sanitized SVG.
    const openMenu = new MouseEvent('contextmenu', {
      clientX: 60,
      clientY: 70,
      bubbles: true,
      cancelable: true,
    })
    img.element.dispatchEvent(openMenu)
    await nextTick()
    expect(openMenu.defaultPrevented).toBe(true)
    const buttons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    expect(buttons).toHaveLength(3)
    buttons[1]!.click()
    await nextTick()
    expect(exportImageSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        kind: 'svg',
        width: 160,
        height: 80,
        background: colors.light.background,
      }),
      'png',
      expect.any(AbortSignal),
    )
    const firstExport = exportImageSpy.mock.calls[0]![0] as Exclude<ExportImage, { kind: 'bitmap' }>
    expect(firstExport.svg).not.toContain('original comment')

    // Switching backdrop closes any open menu and updates subsequent export background.
    img.element.dispatchEvent(
      new MouseEvent('contextmenu', { clientX: 60, clientY: 70, bubbles: true, cancelable: true }),
    )
    await nextTick()
    expect(document.body.querySelector('.menu')).not.toBeNull()
    await wrapper.get('button.backdrop-toggle').trigger('click')
    await nextTick()
    expect(document.body.querySelector('.menu')).toBeNull()

    exportImageSpy.mockClear()
    img.element.dispatchEvent(
      new MouseEvent('contextmenu', { clientX: 60, clientY: 70, bubbles: true, cancelable: true }),
    )
    await nextTick()
    const darkButtons = document.body.querySelectorAll<HTMLButtonElement>('.menu button[role="menuitem"]')
    darkButtons[2]!.click()
    await nextTick()
    expect(exportImageSpy).toHaveBeenCalledWith(
      expect.objectContaining({ kind: 'svg', background: colors.dark.background }),
      'svg',
      expect.any(AbortSignal),
    )
    // Component Blob URL stays intact until unmount.
    expect(revokedUrls).toEqual([])
    wrapper.unmount()
    expect(revokedUrls).toEqual(['blob:svg-test-1'])
  })
})
