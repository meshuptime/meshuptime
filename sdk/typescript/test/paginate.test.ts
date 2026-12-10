import { describe, expect, it } from "vitest";
import { paginate } from "../src/index.js";

async function collect<T>(it: AsyncIterable<T>) {
  const out: T[] = [];
  for await (const x of it) out.push(x);
  return out;
}

describe("paginate", () => {
  it("follows next_cursor until it is absent", async () => {
    const cursors: Array<string | undefined> = [];
    const pages: Record<string, { items: number[]; next_cursor?: string | null }> = {
      first: { items: [1, 2], next_cursor: "a" },
      a: { items: [3], next_cursor: "b" },
      b: { items: [4, 5] },
    };
    const items = await collect(
      paginate(async (cursor) => {
        cursors.push(cursor);
        return pages[cursor ?? "first"]!;
      }),
    );
    expect(items).toEqual([1, 2, 3, 4, 5]);
    expect(cursors).toEqual([undefined, "a", "b"]);
  });

  it("treats a null cursor as the last page and skips empty pages", async () => {
    const items = await collect(paginate(async () => ({ items: [], next_cursor: null })));
    expect(items).toEqual([]);
  });

  it("fetches lazily: stopping early requests no further page", async () => {
    let calls = 0;
    for await (const x of paginate(async () => {
      calls++;
      return { items: [calls], next_cursor: "more" };
    })) {
      if (x === 2) break;
    }
    expect(calls).toBe(2);
  });

  it("refuses a cursor that does not advance", async () => {
    await expect(
      collect(paginate(async () => ({ items: [1], next_cursor: "same" }))),
    ).rejects.toThrow(/cursor/);
  });
});
