/** A page of a keyset-paginated list: its items and the cursor of the next page, absent on the last. */
export interface Page<T> {
  items: T[];
  next_cursor?: string | null | undefined;
}

/**
 * Iterates every item of a list, fetching a page at a time (lazily, so stopping early costs no
 * further request). `fetchPage` receives the cursor to pass, `undefined` for the first page, and
 * returns the page, e.g. `async (cursor) => unwrap(await client.GET("/api/v1/monitors", { params: { query: cursor ? { cursor } : {} } }))`.
 */
export async function* paginate<T>(
  fetchPage: (cursor: string | undefined) => Promise<Page<T>>,
): AsyncGenerator<T, void, undefined> {
  let cursor: string | undefined;
  for (;;) {
    const page = await fetchPage(cursor);
    yield* page.items;
    const next = page.next_cursor ?? undefined;
    if (next === undefined) return;
    if (next === cursor) throw new Error(`the server returned the cursor "${next}" again`);
    cursor = next;
  }
}
