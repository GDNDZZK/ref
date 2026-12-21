import { mount } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { describe, expect, it } from 'vitest'
import { nextTick } from 'vue'
import { createAppI18n } from '../i18n/index.ts'
import { info, userMessage } from '../model/testMessages.ts'
import { useWorkspaceStore } from '../stores/workspace.ts'
import QueueStrip from './QueueStrip.vue'

describe('QueueStrip', () => {
  it('syncs peer and spawn senders with live/history sessionLabel and updates reactively', async () => {
    const pinia = createPinia()
    setActivePinia(pinia)
    const workspace = useWorkspaceStore(pinia)
    const messages = [
      userMessage('m1', 'peer note', {
        kind: 'peer',
        from_id: 'ses_peer',
        from_name: 'worker-1',
        msg_id: 'pm_1',
      }),
      userMessage('m2', 'spawn note', {
        kind: 'spawn',
        from_id: 'ses_parent',
        from_name: 'parent-1',
      }),
      userMessage('m3', 'id only', {
        kind: 'peer',
        from_id: 'ses_gone',
        from_name: '',
        msg_id: 'pm_2',
      }),
    ]
    const wrapper = mount(QueueStrip, {
      props: { messages, removing: new Set<string>() },
      global: { plugins: [pinia, createAppI18n(['en'])] },
    })

    expect(wrapper.findAll('.sender').map((el) => el.text())).toEqual([
      'from worker-1',
      'from parent-1',
      'from ses_gone',
    ])

    workspace.history = [info({ id: 'ses_peer', name: 'worker-1', title: 'History Peer', live: false })]
    await nextTick()
    expect(wrapper.findAll('.sender').map((el) => el.text())).toEqual([
      'from History Peer',
      'from parent-1',
      'from ses_gone',
    ])

    const livePeer = info({ id: 'ses_peer', name: 'worker-1', title: 'Live Peer' })
    const liveParent = info({ id: 'ses_parent', name: 'parent-1', title: 'Main Task' })
    workspace.onFrame({ kind: 'sessions', sessions: [livePeer, liveParent] })
    await nextTick()
    expect(wrapper.findAll('.sender').map((el) => el.text())).toEqual([
      'from Live Peer',
      'from Main Task',
      'from ses_gone',
    ])

    workspace.onFrame({
      kind: 'event',
      session_id: 'ses_peer',
      event: { type: 'info', info: { ...livePeer, title: 'Renamed Peer' } },
    })
    await nextTick()
    expect(wrapper.findAll('.sender').map((el) => el.text())).toEqual([
      'from Renamed Peer',
      'from Main Task',
      'from ses_gone',
    ])
    wrapper.unmount()
  })
})
