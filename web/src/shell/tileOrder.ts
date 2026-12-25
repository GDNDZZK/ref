// The order of the split view's tiles: a task tree reads as one block, as in the TUI and the GUI.

import type { SessionInfo } from '../proto/generated'

// Creation time, then id.
type CreationKey = [createdAt: number, id: string]

interface Placed {
  root: string
  path: CreationKey[] // the known ancestors from the top of the tree down to this one
  session: SessionInfo
}

const creationKey = (session: SessionInfo): CreationKey => [session.created_at, session.id]

// `<` orders strings by UTF-16 code unit, which for the ASCII session ids is the byte order of the
// TUI and of QString in the GUI.
function compareIds(a: string, b: string): number {
  if (a === b) return 0
  return a < b ? -1 : 1
}

function compareCreationKeys(a: CreationKey, b: CreationKey): number {
  return a[0] - b[0] || compareIds(a[1], b[1])
}

// A path comes before the paths that extend it, so a parent comes before its children.
function comparePaths(a: readonly CreationKey[], b: readonly CreationKey[]): number {
  const shared = Math.min(a.length, b.length)
  for (let i = 0; i < shared; i++) {
    const order = compareCreationKeys(a[i]!, b[i]!)
    if (order !== 0) return order
  }
  return a.length - b.length
}

// The `parent` ids of `session` from its direct parent up to the root task. The walk ends at a session
// without a parent, at an id nobody knows (which stands as the root) or where the chain forms a cycle.
function ancestorIds(session: SessionInfo, known: ReadonlyMap<string, SessionInfo>): string[] {
  const visited = new Set([session.id])
  const ids: string[] = []
  let next = session.parent || undefined
  while (next) {
    if (visited.has(next)) break
    visited.add(next)
    ids.push(next)
    next = known.get(next)?.parent || undefined
  }
  return ids
}

// Puts split tiles in reading order so that a task tree reads as one block. Tiles are grouped by root
// task (following `parent` through the `known` live and history sessions, whether or not the ancestors
// have a tile), the groups go by their oldest tile, and inside a group the tree is walked
// depth-first through every known session, so that the tiles spawned under a session without a tile
// (closed, current, or open in another window) stay together; siblings go by creation time, then id.
// Sorting by each tile's path (its known ancestors from the top down, then itself) gives that order.
export function orderTiles(tiles: readonly SessionInfo[], known: readonly SessionInfo[]): SessionInfo[] {
  const knownById = new Map([...known, ...tiles].map((session) => [session.id, session]))
  const oldest = new Map<string, number>() // of each root task's tiles
  const placed: Placed[] = tiles.map((session) => {
    const ancestors = ancestorIds(session, knownById)
    const root = ancestors[ancestors.length - 1] ?? session.id
    const path: CreationKey[] = [...ancestors]
      .reverse()
      .filter((id) => knownById.has(id))
      .map((id) => creationKey(knownById.get(id)!))
    path.push(creationKey(session))
    oldest.set(root, Math.min(oldest.get(root) ?? session.created_at, session.created_at))
    return { root, path, session }
  })
  // A group by its oldest tile, then by its root task.
  const groupKey = ({ root }: Placed): CreationKey => [oldest.get(root)!, root]
  return placed
    .sort((a, b) => compareCreationKeys(groupKey(a), groupKey(b)) || comparePaths(a.path, b.path))
    .map((entry) => entry.session)
}
