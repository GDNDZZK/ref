// Where the tiles of the split view go.
//
//   fitCols = floor((W - 2*pad + gap) / (minWidth + gap))                    at least 1
//   fitRows = floor((H - 2*pad + gap) / (minHeight + gap))                   at least 1
//   cols = min(ceil(sqrt(n)), fitCols)
//          min(fitCols, ceil(n / fitRows))                                   if those take more than fitRows rows
//   rows = ceil(n / cols)
//   tile height = max(minHeight, (H - 2*pad - (rows - 1)*gap) / rows)       the grid scrolls if taller than H
//
// So the grid scrolls only when the tiles cannot all fit at the minimum size. The rows alternate
// direction (a serpentine), so that tiles of one task tree stay one run; the tiles of a partly
// filled last row share its width, in their row's direction.

import { metrics } from '../theme/generated/theme.ts'

export interface TileSpec {
  minWidth: number
  minHeight: number
  gap: number
  padding: number
}

export const TILE_SPEC: TileSpec = {
  minWidth: metrics.tileMinWidth,
  minHeight: metrics.tileMinHeight,
  gap: metrics.tileGap,
  padding: metrics.tilePadding,
}

const NARROW_TILE_WIDTH_PX = 520
const NARROW_TILE_PADDING_PX = 10
const NARROW_TILE_GAP_PX = 10

export function tileSpecForWidth(width: number, base: TileSpec = TILE_SPEC): TileSpec {
  if (width > 0 && width < NARROW_TILE_WIDTH_PX) {
    return {
      ...base,
      gap: Math.min(base.gap, NARROW_TILE_GAP_PX),
      padding: Math.min(base.padding, NARROW_TILE_PADDING_PX),
    }
  }
  return base
}
export interface Rect {
  x: number
  y: number
  width: number
  height: number
}

// About square. When that would scroll, just enough columns for one page, else all that fit.
function columnCount(count: number, width: number, height: number, spec: TileSpec): number {
  const { minWidth, minHeight, gap, padding } = spec
  const fitColumns = Math.max(1, Math.floor((width - 2 * padding + gap) / (minWidth + gap)))
  const fitRows = Math.max(1, Math.floor((height - 2 * padding + gap) / (minHeight + gap)))
  const squareColumns = Math.min(Math.ceil(Math.sqrt(count)), fitColumns)
  if (Math.ceil(count / squareColumns) <= fitRows) return squareColumns
  return Math.min(fitColumns, Math.ceil(count / fitRows))
}

export function tileRects(count: number, width: number, height: number, spec: TileSpec): Rect[] {
  if (count === 0) return []
  const { minHeight, gap, padding } = spec
  const columns = columnCount(count, width, height, spec)
  const rows = Math.ceil(count / columns)
  const tileHeight = Math.max(minHeight, (height - 2 * padding - (rows - 1) * gap) / rows)

  const rects: Rect[] = []
  for (let row = 0; row < rows; row++) {
    const inRow = Math.min(columns, count - row * columns)
    const tileWidth = (width - 2 * padding - (inRow - 1) * gap) / inRow
    for (let index = 0; index < inRow; index++) {
      // Every other row runs right to left: its first tile sits at the right.
      const column = row % 2 === 0 ? index : inRow - 1 - index
      rects.push({
        x: padding + column * (tileWidth + gap),
        y: padding + row * (tileHeight + gap),
        width: tileWidth,
        height: tileHeight,
      })
    }
  }
  return rects
}

// Total height of the grid: what the content area scrolls over.
export function gridHeight(rects: readonly Rect[], padding: number): number {
  const bottom = Math.max(0, ...rects.map((rect) => rect.y + rect.height))
  return rects.length === 0 ? 0 : bottom + padding
}

const OFF_AXIS_WEIGHT = 3

// The tile nearest to `from` in the direction (dx, dy), each -1, 0 or 1, by distance between centers.
// Distance off the direction's axis counts more, so moving right prefers the tile in the same row.
export function neighbor(rects: readonly Rect[], from: number, dx: number, dy: number): number | undefined {
  const origin = rects[from]
  if (!origin) return undefined
  const center = (rect: Rect) => ({ x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 })
  const start = center(origin)

  let best: { index: number; distance: number } | undefined
  rects.forEach((rect, index) => {
    if (index === from) return
    const offset = { x: center(rect).x - start.x, y: center(rect).y - start.y }
    const inDirection = offset.x * dx + offset.y * dy > 0
    if (!inDirection) return
    const along = dx !== 0 ? Math.abs(offset.x) : Math.abs(offset.y)
    const across = dx !== 0 ? Math.abs(offset.y) : Math.abs(offset.x)
    const distance = along + OFF_AXIS_WEIGHT * across
    if (!best || distance < best.distance) best = { index, distance }
  })
  return best?.index
}

export interface Band {
  top: number
  bottom: number
  left: number
  right: number
}

// How far the content of a tile header has to keep in from its `side` edge so that the floating
// window buttons in `corner` (same coordinates) do not cover it. `gap` is the room left beside them.
export function cornerClearance(header: Band, corner: Band, side: 'left' | 'right', gap: number): number {
  if (header.bottom <= corner.top || header.top >= corner.bottom) return 0
  const overlap = side === 'right' ? header.right - corner.left : corner.right - header.left
  return overlap > 0 ? overlap + gap : 0
}
