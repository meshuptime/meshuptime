export interface Page<T> {
  items: T[]
  next_cursor?: string | null
}

/** Yields each page in turn, following `next_cursor` until it is absent. */
export async function* pages<T>(
  fetchPage: (cursor?: string) => Promise<Page<T>>,
): AsyncGenerator<T[], void, undefined> {
  let cursor: string | undefined
  for (;;) {
    const page = await fetchPage(cursor)
    yield page.items
    if (!page.next_cursor) return
    cursor = page.next_cursor
  }
}

/** Collects every item, up to `cap`. `capped` is true when more existed beyond the cap. */
export async function collectAll<T>(
  fetchPage: (cursor?: string) => Promise<Page<T>>,
  cap = 5000,
): Promise<{ items: T[]; capped: boolean }> {
  const items: T[] = []
  let cursor: string | undefined
  for (;;) {
    const page = await fetchPage(cursor)
    items.push(...page.items)
    // An empty page with a cursor would loop forever: treat it as the end.
    if (page.items.length === 0) return { items, capped: false }
    const more = Boolean(page.next_cursor)
    if (items.length >= cap) {
      return { items: items.slice(0, cap), capped: more || items.length > cap }
    }
    if (!more) return { items, capped: false }
    cursor = page.next_cursor as string
  }
}
