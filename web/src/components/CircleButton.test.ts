import { mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'
import CircleButton from './CircleButton.vue'

function mockButtonRect(el: HTMLElement, size = 34): void {
  vi.spyOn(el, 'getBoundingClientRect').mockReturnValue({
    left: 0,
    top: 0,
    right: size,
    bottom: size,
    width: size,
    height: size,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  } as DOMRect)
}

function readVar(el: HTMLElement, name: string): string {
  return el.style.getPropertyValue(name)
}

afterEach(() => {
  vi.restoreAllMocks()
})

describe('CircleButton', () => {
  it('renders label, tone class, size, default glow angle, and emits click', async () => {
    const wrapper = mount(CircleButton, {
      props: { label: 'New session', tone: 'success', size: 32, active: true },
      slots: { default: '<span class="glyph" />' },
    })
    const button = wrapper.element as HTMLElement
    expect(wrapper.attributes('aria-label')).toBe('New session')
    expect(wrapper.attributes('aria-pressed')).toBe('true')
    expect(wrapper.classes()).toContain('tone-success')
    expect(wrapper.classes()).toContain('active')
    expect(wrapper.find('.glyph').exists()).toBe(true)
    expect(readVar(button, '--circle-size')).toBe('32px')
    expect(readVar(button, '--glow-angle')).toBe('135.0deg')

    await wrapper.trigger('click')
    expect(wrapper.emitted('click')).toHaveLength(1)
  })

  it('tracks pointer offsets and continuous --glow-angle across ±180°, ignoring center deadzone', async () => {
    const wrapper = mount(CircleButton, { props: { label: 'Split view' } })
    const button = wrapper.element as HTMLElement
    mockButtonRect(button, 34)

    await wrapper.trigger('pointermove', { clientX: 34, clientY: 17 })
    expect(readVar(button, '--mx')).toBe('1.000px')
    expect(readVar(button, '--my')).toBe('0.000px')
    expect(readVar(button, '--glow-angle')).toBe('0.0deg')

    // Center deadzone (mag2 <= 0.01) leaves --glow-angle unchanged.
    await wrapper.trigger('pointermove', { clientX: 17, clientY: 17 })
    expect(readVar(button, '--mx')).toBe('0.000px')
    expect(readVar(button, '--glow-angle')).toBe('0.0deg')

    // Crossing ±180° from lower-left (168.7°) to upper-left (-168.7°) stays continuous (+191.3°).
    await wrapper.trigger('pointermove', { clientX: 0, clientY: 20.4 })
    expect(Number.parseFloat(readVar(button, '--glow-angle'))).toBeCloseTo(168.7, 1)

    await wrapper.trigger('pointermove', { clientX: 0, clientY: 13.6 })
    expect(Number.parseFloat(readVar(button, '--glow-angle'))).toBeCloseTo(191.3, 1)

    await wrapper.trigger('pointerleave')
    expect(readVar(button, '--mx')).toBe('0.000px')
    expect(readVar(button, '--my')).toBe('0.000px')
  })

  it('anchors --glow-angle around rimBiasAngle and returns to it on pointerleave', async () => {
    const wrapper = mount(CircleButton, {
      props: { label: 'Switch theme', rimBiasAngle: -45 },
    })
    const button = wrapper.element as HTMLElement
    mockButtonRect(button, 34)
    expect(readVar(button, '--glow-angle')).toBe('-45.0deg')

    // Pointer at bottom (90°) pulls -45° toward 90° by 0.28 * 135° = -7.2°.
    await wrapper.trigger('pointermove', { clientX: 17, clientY: 34 })
    expect(Number.parseFloat(readVar(button, '--glow-angle'))).toBeCloseTo(-7.2, 1)

    await wrapper.trigger('pointerleave')
    expect(readVar(button, '--glow-angle')).toBe('-45.0deg')
  })
})
