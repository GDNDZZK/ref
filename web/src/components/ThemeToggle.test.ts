import { mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import ThemeToggle from './ThemeToggle.vue'

const mounted: VueWrapper[] = []

function stubMatchMedia(reducedMotion = false): void {
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: reducedMotion && query.includes('prefers-reduced-motion'),
    addEventListener: () => {},
  }))
}

function mountToggle() {
  const wrapper = mount(ThemeToggle, {
    attachTo: document.body,
    global: { plugins: [createPinia(), createAppI18n(['en'])] },
  })
  mounted.push(wrapper)
  return wrapper
}

beforeEach(() => {
  localStorage.clear()
  setActivePinia(createPinia())
  stubMatchMedia(false)
})

afterEach(() => {
  mounted.splice(0).forEach((wrapper) => wrapper.unmount())
  vi.useRealTimers()
  vi.unstubAllGlobals()
  document.body.innerHTML = ''
})

describe('ThemeToggle', () => {
  it('renders sun/moon glyph parts with rays and hover stars', () => {
    const wrapper = mountToggle()
    expect(wrapper.classes()).not.toContain('dark')
    expect(wrapper.attributes('aria-label')).toBe('Switch to dark theme')
    expect(wrapper.findAll('.spoke')).toHaveLength(8)
    expect(wrapper.findAll('.ray')).toHaveLength(8)
    expect(wrapper.find('.disc').exists()).toBe(true)
    expect(wrapper.find('.bite').exists()).toBe(true)
    expect(wrapper.find('.star.star-1').exists()).toBe(true)
    expect(wrapper.find('.star.star-2').exists()).toBe(true)
  })

  it('plays timed sunset (540ms) and sunrise (580ms) morph phases when toggling', async () => {
    vi.useFakeTimers()
    const wrapper = mountToggle()

    // Light -> Dark triggers 540ms sunset morph.
    await wrapper.trigger('click')
    await nextTick()
    expect(wrapper.classes()).toContain('dark')
    expect(wrapper.classes()).toContain('morph-sunset')
    expect(wrapper.attributes('aria-label')).toBe('Switch to light theme')

    vi.advanceTimersByTime(539)
    await nextTick()
    expect(wrapper.classes()).toContain('morph-sunset')

    vi.advanceTimersByTime(1)
    await nextTick()
    expect(wrapper.classes()).not.toContain('morph-sunset')

    // Dark -> Light triggers 580ms sunrise morph.
    await wrapper.trigger('click')
    await nextTick()
    expect(wrapper.classes()).not.toContain('dark')
    expect(wrapper.classes()).toContain('morph-sunrise')
    expect(wrapper.attributes('aria-label')).toBe('Switch to dark theme')

    vi.advanceTimersByTime(579)
    await nextTick()
    expect(wrapper.classes()).toContain('morph-sunrise')

    vi.advanceTimersByTime(1)
    await nextTick()
    expect(wrapper.classes()).not.toContain('morph-sunrise')
  })

  it('clears the previous morph timer when toggled again mid-morph', async () => {
    vi.useFakeTimers()
    const wrapper = mountToggle()

    await wrapper.trigger('click')
    await nextTick()
    expect(wrapper.classes()).toContain('morph-sunset')

    vi.advanceTimersByTime(200)
    await wrapper.trigger('click')
    await nextTick()
    expect(wrapper.classes()).toContain('morph-sunrise')
    expect(wrapper.classes()).not.toContain('morph-sunset')

    // Advancing past original sunset end (340ms) must not end the 580ms sunrise early.
    vi.advanceTimersByTime(340)
    await nextTick()
    expect(wrapper.classes()).toContain('morph-sunrise')

    vi.advanceTimersByTime(240)
    await nextTick()
    expect(wrapper.classes()).not.toContain('morph-sunrise')
  })

  it('skips morph phases when prefers-reduced-motion is active', async () => {
    vi.useFakeTimers()
    stubMatchMedia(true)
    const wrapper = mountToggle()

    await wrapper.trigger('click')
    await nextTick()
    expect(wrapper.classes()).toContain('dark')
    expect(wrapper.classes()).not.toContain('morph-sunset')
    expect(wrapper.classes()).not.toContain('morph-sunrise')
  })

  it('sets theme-aligned rim bias angles for light (-45deg) and dark (140.4deg) modes', async () => {
    const wrapper = mountToggle()
    const button = wrapper.element as HTMLElement
    expect(button.style.getPropertyValue('--glow-angle')).toBe('-45.0deg')

    await wrapper.trigger('click')
    await nextTick()
    const deg = Number.parseFloat(button.style.getPropertyValue('--glow-angle'))
    expect(deg).toBeCloseTo(-219.6, 1)
    expect(((deg % 360) + 360) % 360).toBeCloseTo(140.4, 1)
  })
})
