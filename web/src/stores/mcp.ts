// Status of the MCP servers configured for the open session's directory (sidebar footer, MCP dialog).

import { defineStore } from 'pinia'
import { computed, onScopeDispose, shallowRef, watch } from 'vue'
import type { McpServerStatus } from '../proto/generated'
import { useConnectionStore } from './connection.ts'
import { useNoticesStore } from './notices.ts'
import { useWorkspaceStore } from './workspace.ts'

const CONNECTING = 'connecting'
const RECHECK_MS = 2000

export const useMcpStore = defineStore('mcp', () => {
  const connection = useConnectionStore()
  const workspace = useWorkspaceStore()
  const notices = useNoticesStore()

  const servers = shallowRef<readonly McpServerStatus[]>([])
  let recheck: ReturnType<typeof setTimeout> | undefined

  const effectiveCwd = computed(() => workspace.effectiveCwd)

  async function refresh(): Promise<void> {
    clearTimeout(recheck)
    if (connection.readonly) return
    let api
    try {
      api = connection.getApi()
    } catch {
      return
    }
    servers.value = await api.mcpStatus(effectiveCwd.value)
    if (servers.value.some((server) => server.status === CONNECTING)) {
      recheck = setTimeout(() => void refresh().catch(notices.pushError), RECHECK_MS)
    }
  }

  // Refresh when connected, on directory/session change, on reconnect, and after config reload.
  watch(
    [() => connection.state === 'open', effectiveCwd, () => connection.reconnected, () => connection.config],
    ([isOpen]) => {
      if (!isOpen || connection.readonly) {
        clearTimeout(recheck)
        return
      }
      try {
        connection.getApi()
      } catch {
        return
      }
      void refresh().catch(notices.pushError)
    },
    { immediate: true },
  )
  function reset(): void {
    clearTimeout(recheck)
    recheck = undefined
    servers.value = []
  }

  onScopeDispose(() => clearTimeout(recheck))

  return { servers, refresh, reset }
})
