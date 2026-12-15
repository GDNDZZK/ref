import { mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import SendButton from './SendButton.vue'

function mountButton(props: { busy: boolean; canSend: boolean }) {
  return mount(SendButton, { props, global: { plugins: [createAppI18n(['en'])] } })
}

function mockButtonRect(el: HTMLElement, size = 32): void {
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

describe('SendButton', () => {
  it('is inert without text and while idle', async () => {
    const wrapper = mountButton({ busy: false, canSend: false })
    await wrapper.trigger('click')
    expect(wrapper.emitted('click')).toBeUndefined()
    expect(wrapper.attributes('aria-disabled')).toBe('true')
  })

  it('sends when there is text', async () => {
    const wrapper = mountButton({ busy: false, canSend: true })
    await wrapper.trigger('click')
    expect(wrapper.emitted('click')).toHaveLength(1)
    expect(wrapper.attributes('aria-label')).toBe('Send')
  })

  it('turns into stop while busy, even without text', async () => {
    const wrapper = mountButton({ busy: true, canSend: false })
    expect(wrapper.attributes('aria-label')).toBe('Stop')
    expect(wrapper.classes()).toContain('busy')
    await wrapper.trigger('click')
    expect(wrapper.emitted('click')).toHaveLength(1)
  })

  it('renders a centered upward chevron with launch stem element and -90deg initial glow angle', () => {
    const wrapper = mountButton({ busy: false, canSend: false })
    expect(wrapper.find('.arrow-head').attributes('d')).toBe('M3.2 10.4L8 5.6l4.8 4.8')
    expect(wrapper.find('.arrow-stem').exists()).toBe(true)
    expect(wrapper.find('.stop').exists()).toBe(true)
    const button = wrapper.element as HTMLElement
    expect(readVar(button, '--glow-angle')).toBe('-90.0deg')
    expect(readVar(button, '--mx')).toBe('0.000px')
    expect(readVar(button, '--my')).toBe('0.000px')
  })

  it('tracks pointer coordinates and continuous --glow-angle when sendable, and ignores pointer when inert', async () => {
    const wrapper = mountButton({ busy: false, canSend: false })
    const button = wrapper.element as HTMLElement
    mockButtonRect(button, 32)

    await wrapper.trigger('pointermove', { clientX: 32, clientY: 16 })
    expect(readVar(button, '--mx')).toBe('0.000px')
    expect(readVar(button, '--glow-angle')).toBe('-90.0deg')

    await wrapper.setProps({ canSend: true })
    await wrapper.trigger('pointermove', { clientX: 32, clientY: 16 })
    expect(readVar(button, '--mx')).toBe('1.000px')
    expect(readVar(button, '--my')).toBe('0.000px')
    expect(readVar(button, '--glow-angle')).toBe('0.0deg')

    // Crossing ±180° from lower-left (168.7°) to upper-left (-168.7°) advances continuously to +191.3°.
    await wrapper.trigger('pointermove', { clientX: 0, clientY: 19.2 })
    expect(Number.parseFloat(readVar(button, '--glow-angle'))).toBeCloseTo(168.7, 1)

    await wrapper.trigger('pointermove', { clientX: 0, clientY: 12.8 })
    expect(Number.parseFloat(readVar(button, '--glow-angle'))).toBeCloseTo(191.3, 1)

    await wrapper.trigger('pointerleave')
    expect(readVar(button, '--mx')).toBe('0.000px')
    expect(readVar(button, '--my')).toBe('0.000px')
  })

  it('tracks pointer while busy and resets offsets when returning to idle', async () => {
    const wrapper = mountButton({ busy: true, canSend: false })
    const button = wrapper.element as HTMLElement
    mockButtonRect(button, 32)

    await wrapper.trigger('pointermove', { clientX: 16, clientY: 32 })
    expect(readVar(button, '--mx')).toBe('0.000px')
    expect(readVar(button, '--my')).toBe('1.000px')
    expect(readVar(button, '--glow-angle')).toBe('90.0deg')

    await wrapper.setProps({ busy: false, canSend: false })
    await nextTick()
    expect(readVar(button, '--mx')).toBe('0.000px')
    expect(readVar(button, '--my')).toBe('0.000px')
  })
})
