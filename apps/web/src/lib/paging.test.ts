import { describe, expect, it } from 'vitest'
import { collectAll } from './paging'

function fake(pages: number[], size = 150) {
  const calls: (string | undefined)[] = []
  return {
    calls,
    fetchPage: async (cursor?: string) => {
      calls.push(cursor)
      const i = cursor ? Number(cursor) : 0
      return {
        items: Array.from({ length: size }, (_, k) => i * size + k),
        next_cursor: i + 1 < pages.length ? String(i + 1) : null,
      }
    },
  }
}

describe('collectAll', () => {
  it('stops on an empty page that still has a next_cursor', async () => {
    let calls = 0
    const r = await collectAll(async () => {
      calls++
      return { items: calls === 1 ? [1, 2] : [], next_cursor: 'again' }
    })
    expect(r).toEqual({ items: [1, 2], capped: false })
    expect(calls).toBe(2)
  })

  it('follows next_cursor across 3 pages and sums 450 items', async () => {
    const f = fake([1, 2, 3])
    const r = await collectAll(f.fetchPage)
    expect(r.items).toHaveLength(450)
    expect(r.capped).toBe(false)
    expect(f.calls).toEqual([undefined, '1', '2'])
  })

  it('stops at cap and sets capped', async () => {
    const f = fake([1, 2, 3])
    const r = await collectAll(f.fetchPage, 300)
    expect(r.items).toHaveLength(300)
    expect(r.capped).toBe(true)
  })
})
