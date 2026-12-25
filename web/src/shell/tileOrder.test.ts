import { describe, expect, it } from 'vitest'
import { info } from '../model/testMessages.ts'
import type { SessionInfo } from '../proto/generated'
import { orderTiles } from './tileOrder.ts'

const session = (id: string, createdAt: number, parent: string | null = null) =>
  info({ id, name: id, created_at: createdAt, parent })

const ids = (tiles: readonly SessionInfo[], known: readonly SessionInfo[]) =>
  orderTiles(tiles, known).map((session) => session.id)

describe('orderTiles', () => {
  it('groups by root task and walks each tree from the top down', () => {
    // root-a has no tile (it is the current session), root-b is closed: both still group their
    // descendants; the parent nobody knows stands as orphan's root.
    const live = [
      session('root-a', 1),
      session('c1', 10, 'root-a'),
      session('gc1', 12, 'c1'),
      session('c2', 11, 'root-a'),
      session('orphan', 5, 'gone'),
      session('b1', 7, 'root-b'),
      session('u', 6),
    ]
    const history = [session('root-b', 0)]
    // Groups by their oldest tile: orphan (5), u (6), b1 (7), then root-a's (10), where gc1 follows
    // its parent c1 although c2 is older than gc1.
    expect(ids(live.slice(1), [...history, ...live])).toEqual(['orphan', 'u', 'b1', 'c1', 'gc1', 'c2'])
  })

  it('follows closed ancestors through the history', () => {
    const live = [
      session('top', 0),
      session('d1', 10, 'top'),
      session('d2', 8, 'mid'),
      session('d3', 4, 'top'),
      session('u', 6),
    ]
    const history = [session('mid', 1, 'top')]
    const tiles = live.slice(1)
    // d2 belongs to top's group through the closed mid, whose age (1) puts it before the older
    // tile d3 (4); the whole group comes before the older u.
    expect(ids(tiles, [...history, ...live])).toEqual(['d2', 'd3', 'd1', 'u'])
    // Without the history, mid is as far as the chain goes and d2 forms a group of its own.
    expect(ids(tiles, live)).toEqual(['d3', 'd1', 'u', 'd2'])
  })

  it('keeps the tiles a parent spawned together where it has no tile', () => {
    // Neither root nor a has a tile; a1 is older and a2 younger than b's tiles.
    const live = [
      session('root', 0),
      session('a', 1, 'root'),
      session('b', 2, 'root'),
      session('a1', 10, 'a'),
      session('b1', 11, 'b'),
      session('b2', 12, 'b'),
      session('a2', 13, 'a'),
    ]
    expect(ids(live.slice(2), live)).toEqual(['a1', 'a2', 'b', 'b1', 'b2'])
  })

  it('breaks ties by id', () => {
    const live = [session('y', 1), session('x', 1), session('z', 1, 'x'), session('w', 1, 'x')]
    // x and y tie on their oldest tile: x goes first by id; so do w and z under x.
    expect(ids(live, live)).toEqual(['x', 'w', 'z', 'y'])
  })

  it('keeps every tile once when parents cycle', () => {
    const live = [session('a', 1, 'b'), session('b', 2, 'a'), session('s', 3, 's')]
    expect(ids(live, live).sort()).toEqual(['a', 'b', 's'])
  })
})
