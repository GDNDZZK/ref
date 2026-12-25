import { describe, expect, it } from 'vitest'
import { cornerClearance, gridHeight, neighbor, tileRects } from './tileLayout.ts'

const spec = { minWidth: 420, minHeight: 300, gap: 12, padding: 16 }

describe('tileRects', () => {
  it('is empty without tiles', () => {
    expect(tileRects(0, 1000, 800, spec)).toEqual([])
  })

  it('fills the area with one tile', () => {
    expect(tileRects(1, 1000, 800, spec)).toEqual([{ x: 16, y: 16, width: 968, height: 768 }])
  })

  it('uses as many columns as ceil(sqrt(n)) when they fit, the second row right to left', () => {
    const rects = tileRects(4, 1000, 800, spec)
    expect(rects.map((rect) => [rect.x, rect.y])).toEqual([
      [16, 16],
      [16 + 478 + 12, 16],
      [16 + 478 + 12, 16 + 378 + 12],
      [16, 16 + 378 + 12],
    ])
    expect(rects[0]).toMatchObject({ width: 478, height: 378 })
  })

  it('runs every other row right to left, the partly filled last row included', () => {
    const rects = tileRects(5, 1700, 600, spec) // 3 columns: 0 1 2 over 4 3
    expect(rects.map((rect) => [rect.x, rect.y])).toEqual([
      [16, 16],
      [16 + 548 + 12, 16],
      [16 + 2 * (548 + 12), 16],
      [16 + 828 + 12, 16 + 300 + 12],
      [16, 16 + 300 + 12],
    ])
    expect(rects[2]).toMatchObject({ width: 548, height: 300 })
    expect(rects[3]).toMatchObject({ width: 828, height: 300 })
    // Down from the end of the first row is the first tile of the second.
    expect(neighbor(rects, 2, 0, 1)).toBe(3)
  })

  it('uses fewer columns when the tiles would get narrower than the minimum', () => {
    const rects = tileRects(4, 700, 2000, spec)
    expect(new Set(rects.map((rect) => rect.x)).size).toBe(1)
  })

  it('lets the tiles of the last row share its width', () => {
    const rects = tileRects(3, 1000, 800, spec)
    expect(rects[2]).toMatchObject({ x: 16, width: 968 })
  })

  it('keeps the minimum height and reports a taller grid', () => {
    const rects = tileRects(6, 700, 400, spec)
    expect(rects[0]!.height).toBe(300)
    expect(gridHeight(rects, 16)).toBeGreaterThan(400)
  })

  // 2180 x 644 holds exactly 5 columns and 2 rows of minimum tiles.
  it('adds columns beyond ceil(sqrt(n)) so that tiles which fit do not scroll', () => {
    const rects = tileRects(10, 2180, 644, spec)
    expect(new Set(rects.map((rect) => rect.x)).size).toBe(5)
    expect(rects[0]).toMatchObject({ width: 420, height: 300 })
    expect(gridHeight(rects, 16)).toBe(644)
  })

  it('uses every column that fits when the tiles have to scroll anyway', () => {
    const rects = tileRects(12, 2180, 644, spec)
    expect(new Set(rects.slice(0, 5).map((rect) => rect.y)).size).toBe(1)
    expect(gridHeight(rects, 16)).toBeGreaterThan(644)
  })
})

describe('neighbor', () => {
  const rects = tileRects(4, 1000, 800, spec) // 2 x 2, snaking: 0 1 over 3 2

  it('moves to the tile in that direction', () => {
    expect(neighbor(rects, 0, 1, 0)).toBe(1)
    expect(neighbor(rects, 0, 0, 1)).toBe(3)
    expect(neighbor(rects, 2, -1, 0)).toBe(3)
    expect(neighbor(rects, 2, 0, -1)).toBe(1)
  })

  it('stays when there is no tile that way', () => {
    expect(neighbor(rects, 0, -1, 0)).toBeUndefined()
    expect(neighbor(rects, 1, 1, 0)).toBeUndefined()
  })
})

describe('cornerClearance', () => {
  // Client coordinates: a 98 px wide button cluster at the top right of a 1000 px wide window.
  const corner = { top: 14, bottom: 48, left: 902, right: 986 }
  const header = (left: number, right: number, top = 16) => ({ top, bottom: top + 36, left, right })

  it('keeps the header of the tile under the right corner clear of the buttons', () => {
    expect(cornerClearance(header(500, 984), corner, 'right', 12)).toBe(984 - 902 + 12)
  })

  it('leaves a tile that ends before the buttons alone', () => {
    expect(cornerClearance(header(16, 490), corner, 'right', 12)).toBe(0)
  })

  it('leaves a header that has scrolled below the buttons alone', () => {
    expect(cornerClearance(header(500, 984, 120), corner, 'right', 12)).toBe(0)
  })

  it('does the same for the left corner', () => {
    const left = { top: 14, bottom: 48, left: 14, right: 90 }
    expect(cornerClearance(header(16, 490), left, 'left', 12)).toBe(90 - 16 + 12)
    expect(cornerClearance(header(500, 984), left, 'left', 12)).toBe(0)
  })
})
