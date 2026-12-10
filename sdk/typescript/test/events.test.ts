import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { subscribe, type StreamEvent } from "../src/index.js";

const enc = new TextEncoder();

/** A streaming response; `open` keeps it going until the request is aborted. */
function sse(
  chunks: Array<string | Uint8Array>,
  opts: { open?: boolean; signal?: AbortSignal | null | undefined } = {},
) {
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const c of chunks) controller.enqueue(typeof c === "string" ? enc.encode(c) : c);
      if (!opts.open) controller.close();
      else
        opts.signal?.addEventListener("abort", () => {
          try {
            controller.error(opts.signal?.reason ?? new DOMException("aborted", "AbortError"));
          } catch {
            /* already closed */
          }
        });
    },
  });
  return new Response(body, { status: 200, headers: { "content-type": "text/event-stream" } });
}

const problem = (status: number, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify({ type: "x", title: "t", status, code: "c" }), {
    status,
    headers: { "content-type": "application/problem+json", ...headers },
  });

const health = (id: string, name = "api") =>
  `id: ${id}\nevent: monitor.health\ndata: ${JSON.stringify({ monitor_id: "m1", name, state: "up" })}\n\n`;

type Call = { url: string; headers: Record<string, string>; signal: AbortSignal | null | undefined };
function mockFetch(...responses: Array<(c: Call) => Response | Promise<Response>>) {
  const calls: Call[] = [];
  const fetch = vi.fn(async (url: string | URL | Request, init?: RequestInit) => {
    const call: Call = {
      url: String(url),
      headers: { ...(init?.headers as Record<string, string>) },
      signal: init?.signal,
    };
    calls.push(call);
    const next = responses[Math.min(calls.length - 1, responses.length - 1)]!;
    return next(call);
  });
  return { fetch: fetch as unknown as typeof globalThis.fetch, calls };
}

function harness() {
  const events: StreamEvent[] = [];
  const errors: Array<{ error: Error; willRetry: boolean }> = [];
  const resyncs: number[] = [];
  const ac = new AbortController();
  return {
    events,
    errors,
    resyncs,
    ac,
    handlers: {
      onEvent: (e: StreamEvent) => void events.push(e),
      onResync: () => void resyncs.push(1),
      onError: (error: Error, willRetry: boolean) => void errors.push({ error, willRetry }),
      signal: ac.signal,
    },
  };
}

const base = { baseUrl: "http://node:8080" };
const tick = (ms = 0) => vi.advanceTimersByTimeAsync(ms);

beforeEach(() => {
  vi.useFakeTimers();
  // Jitter at its maximum: each wait is the top of its range (2 s, 2 s, 4 s, 8 s ... 30 s).
  vi.spyOn(Math, "random").mockReturnValue(1);
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("subscribe: requests", () => {
  it("authenticates with a header, asks for the topics, and keeps the token out of the URL", async () => {
    const { fetch, calls } = mockFetch(() => sse([health("b-1")], { open: true }));
    const h = harness();
    const done = subscribe(
      { ...base, token: "mut_secret", fetch, topics: ["health", "mesh"] },
      h.handlers,
    );
    await tick();
    expect(calls[0]!.url).toBe("http://node:8080/api/v1/events?topics=health%2Cmesh");
    expect(calls[0]!.url).not.toContain("mut_secret");
    expect(calls[0]!.headers).toMatchObject({
      Authorization: "Bearer mut_secret",
      Accept: "text/event-stream",
    });
    expect(calls[0]!.headers["Last-Event-ID"]).toBeUndefined();
    h.ac.abort();
    await done;
  });

  it("sends a starting lastEventId and no query without topics", async () => {
    const { fetch, calls } = mockFetch(() => sse([], { open: true }));
    const h = harness();
    const done = subscribe({ baseUrl: "http://node/", fetch, lastEventId: "b-7" }, h.handlers);
    await tick();
    expect(calls[0]!.url).toBe("http://node/api/v1/events");
    expect(calls[0]!.headers["Last-Event-ID"]).toBe("b-7");
    expect(calls[0]!.headers.Authorization).toBeUndefined();
    h.ac.abort();
    await done;
  });
});

describe("subscribe: parsing", () => {
  it("delivers typed events with their ids", async () => {
    const { fetch } = mockFetch(() =>
      sse(
        [
          health("b-1"),
          'id: b-2\nevent: monitor.removed\ndata: {"monitor_id":"m1","at":"2027-01-15T08:00:00.000Z"}\n\n',
          'id: b-3\nevent: mesh.local\ndata: {"isolated":true}\n\n',
        ],
        { open: true },
      ),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    expect(h.events.map((e) => [e.type, e.id])).toEqual([
      ["monitor.health", "b-1"],
      ["monitor.removed", "b-2"],
      ["mesh.local", "b-3"],
    ]);
    const first = h.events[0]!;
    if (first.type === "monitor.health") expect(first.data.name).toBe("api");
    h.ac.abort();
    await done;
  });

  it("delivers health.reload, the event that stands for a burst of health changes", async () => {
    const { fetch } = mockFetch(() =>
      sse(["id: b-1\nevent: health.reload\ndata: {}\n\n"], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    expect(h.events).toEqual([{ type: "health.reload", id: "b-1", data: {} }]);
    h.ac.abort();
    await done;
  });

  it("ignores comments and keep-alives, and unknown event kinds", async () => {
    const { fetch } = mockFetch(() =>
      sse(
        [": keep-alive\n\n", "id: b-1\nevent: something.new\ndata: {}\n\n", health("b-2"), ": keep-alive\n\n"],
        { open: true },
      ),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    expect(h.events.map((e) => e.id)).toEqual(["b-2"]);
    expect(h.errors).toEqual([]);
    h.ac.abort();
    await done;
  });

  it("delivers changes, removals and reloads for both status board topics", async () => {
    const kinds = ["status_page.changed", "status_page.removed", "status_pages.reload",
      "announcement.changed", "announcement.removed", "announcements.reload"];
    const { fetch, calls } = mockFetch(() => sse(kinds.map((kind, i) =>
      `id: b-${i + 1}\nevent: ${kind}\ndata: {}\n\n`), { open: true }));
    const h = harness();
    const done = subscribe({ ...base, fetch, topics: ["status_pages", "announcements"] }, h.handlers);
    await tick();
    expect(new URL(calls[0]!.url).searchParams.get("topics")).toBe("status_pages,announcements");
    expect(h.events.map(e => e.type)).toEqual(kinds);
    h.ac.abort();
    await done;
  });

  it("reassembles events split mid-line and mid-way through a multi-byte character", async () => {
    const bytes = enc.encode(health("b-1", "café 🚀"));
    const cut = bytes.indexOf(0xf0) + 2; // inside the 4-byte emoji
    const { fetch } = mockFetch(() =>
      sse(
        [bytes.slice(0, 10), bytes.slice(10, cut), bytes.slice(cut, cut + 3), bytes.slice(cut + 3)],
        { open: true },
      ),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    expect(h.events).toHaveLength(1);
    expect((h.events[0] as { data: { name: string } }).data.name).toBe("café 🚀");
    h.ac.abort();
    await done;
  });

  it("reports malformed data and carries on", async () => {
    const { fetch } = mockFetch(() =>
      sse(["id: b-1\nevent: monitor.health\ndata: {nope\n\n", health("b-2")], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    expect(h.errors).toHaveLength(1);
    expect(h.errors[0]!.willRetry).toBe(true);
    expect(h.events.map((e) => e.id)).toEqual(["b-2"]);
    h.ac.abort();
    await done;
  });
});

describe("subscribe: reconnecting", () => {
  it("reconnects after the server closes the stream, resuming from the last id", async () => {
    const { fetch, calls } = mockFetch(
      () => sse([health("b-1"), health("b-2")]),
      () => sse([health("b-3")], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    expect(calls).toHaveLength(1); // waits before reconnecting
    await tick(2000);
    expect(calls).toHaveLength(2);
    expect(calls[1]!.headers["Last-Event-ID"]).toBe("b-2");
    expect(h.events.map((e) => e.id)).toEqual(["b-1", "b-2", "b-3"]);
    h.ac.abort();
    await done;
  });

  it("reconnects after an end event", async () => {
    const { fetch, calls } = mockFetch(
      () => sse([health("b-1"), "event: end\ndata: {}\n\n"], { open: true }),
      () => sse([], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(2000);
    expect(calls).toHaveLength(2);
    expect(calls[1]!.headers["Last-Event-ID"]).toBe("b-1");
    expect(h.errors).toEqual([]);
    h.ac.abort();
    await done;
  });

  it("backs off 2s, 2s, 4s ... capped at 30s at most jitter, and starts over after a good connection", async () => {
    const down = (): Response => {
      throw new TypeError("network down");
    };
    const { fetch, calls } = mockFetch(
      down, down, down, down, down, down, down, // 7 failures
      () => sse([health("b-1")]), // success, then the server closes
      down,
      () => sse([], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    const waits = [2000, 2000, 4000, 8000, 16000, 30000, 30000];
    for (const [i, wait] of waits.entries()) {
      expect(calls, `before wait ${i}`).toHaveLength(i + 1);
      await tick(wait - 1);
      expect(calls, `early ${i}`).toHaveLength(i + 1);
      await tick(1);
    }
    expect(calls).toHaveLength(8);
    expect(h.errors.every((e) => e.willRetry)).toBe(true);
    // The eighth attempt succeeded and was closed; the wait is the first one again.
    await tick(1999);
    expect(calls).toHaveLength(8);
    await tick(1);
    expect(calls).toHaveLength(9);
    h.ac.abort();
    await done;
  });

  it("waits a uniform 1-2s before the first reconnect", async () => {
    for (const [random, wait] of [[0, 1000], [0.5, 1500], [1, 2000]] as const) {
      vi.spyOn(Math, "random").mockReturnValue(random);
      const { fetch, calls } = mockFetch(
        () => {
          throw new TypeError("down");
        },
        () => sse([], { open: true }),
      );
      const h = harness();
      const done = subscribe({ ...base, fetch }, h.handlers);
      await tick(wait - 1);
      expect(calls, `random ${random}`).toHaveLength(1);
      await tick(1);
      expect(calls, `random ${random}`).toHaveLength(2);
      h.ac.abort();
      await done;
    }
  });

  it("jitters later delays down to half, but never below 1s", async () => {
    vi.spyOn(Math, "random").mockReturnValue(0);
    const { fetch, calls } = mockFetch(() => {
      throw new TypeError("down");
    });
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    for (const [i, wait] of [1000, 1000, 2000, 4000].entries()) {
      await tick(wait - 1);
      expect(calls, `wait ${i}`).toHaveLength(i + 1);
      await tick(1);
      expect(calls, `wait ${i}`).toHaveLength(i + 2);
    }
    h.ac.abort();
    await done;
  });

  it("never reconnects in a tight loop when the server closes at once", async () => {
    const { fetch, calls } = mockFetch(() => sse([]));
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(10_000);
    // Nothing arrived on these connections, so the delay keeps growing: 2s, 2s, 4s.
    expect(calls).toHaveLength(4);
    h.ac.abort();
    await done;
  });

  it("starts the backoff over after a keep-alive, not before", async () => {
    const { fetch, calls } = mockFetch(
      () => sse([]),
      () => sse([]),
      () => sse([]),
      () => sse([": keep-alive\n\n"]),
      () => sse([], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(4000); // waits of 2s and 2s
    expect(calls).toHaveLength(3);
    await tick(3999); // the empty connections did not start it over: this wait is 4s
    expect(calls).toHaveLength(3);
    await tick(1);
    expect(calls).toHaveLength(4);
    await tick(1999); // the keep-alive started it over: 2s again, not 8s
    expect(calls).toHaveLength(4);
    await tick(1);
    expect(calls).toHaveLength(5);
    h.ac.abort();
    await done;
  });

  it("treats a 200 that is not an event stream as a retryable error", async () => {
    const html = () =>
      new Response("<html>login</html>", { status: 200, headers: { "content-type": "text/html" } });
    const { fetch, calls } = mockFetch(html, html, () => sse([], { open: true }));
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(2000);
    expect(calls).toHaveLength(2);
    await tick(1999);
    expect(calls).toHaveLength(2);
    await tick(1);
    expect(calls).toHaveLength(3);
    expect(h.errors).toHaveLength(2);
    expect(h.errors[0]).toMatchObject({ willRetry: true });
    expect(h.errors[0]!.error.message).toMatch(/text\/event-stream/);
    h.ac.abort();
    await done;
  });

  it("floors the delay at 1s even for retry: 0 and a jitter of zero", async () => {
    vi.spyOn(Math, "random").mockReturnValue(0);
    const { fetch, calls } = mockFetch(() => sse(["retry: 0\n\n", health("b-1")]));
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(999);
    expect(calls).toHaveLength(1);
    await tick(1);
    expect(calls).toHaveLength(2);
    h.ac.abort();
    await done;
  });

  it("caps the delay at 30s even for a huge retry value", async () => {
    const { fetch, calls } = mockFetch(() => sse(["retry: 99999999999\n\n", health("b-1")]));
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(30_000);
    expect(calls).toHaveLength(2);
    h.ac.abort();
    await done;
  });

  it("honours the retry field as the reconnection time", async () => {
    const { fetch, calls } = mockFetch(
      () => sse(["retry: 5000\n\n", health("b-1")]),
      () => sse([], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(4999);
    expect(calls).toHaveLength(1);
    await tick(1);
    expect(calls).toHaveLength(2);
    h.ac.abort();
    await done;
  });

  it("reconnects when the stream goes silent for too long", async () => {
    const { fetch, calls } = mockFetch(
      (c) => sse([health("b-1")], { open: true, signal: c.signal }),
      () => sse([], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch, idleTimeoutMs: 45_000 }, h.handlers);
    await tick(44_999);
    expect(calls).toHaveLength(1);
    await tick(1 + 2000);
    expect(calls).toHaveLength(2);
    expect(calls[1]!.headers["Last-Event-ID"]).toBe("b-1");
    h.ac.abort();
    await done;
  });
});

describe("subscribe: control events and HTTP errors", () => {
  it("calls onResync and keeps streaming", async () => {
    const { fetch } = mockFetch(() =>
      sse(["event: resync\ndata: {}\n\n", health("b-1")], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    expect(h.resyncs).toHaveLength(1);
    expect(h.events.map((e) => e.id)).toEqual(["b-1"]);
    h.ac.abort();
    await done;
  });

  it("reconnects after resync when the server then closes (the client fell behind)", async () => {
    const { fetch, calls } = mockFetch(
      () => sse(["event: resync\ndata: {}\n\n"]),
      () => sse([], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch, lastEventId: "b-1" }, h.handlers);
    await tick(2000);
    expect(calls).toHaveLength(2);
    expect(h.resyncs).toHaveLength(1);
    h.ac.abort();
    await done;
  });

  it("stops on revoked: reports it, does not reconnect, and settles", async () => {
    const { fetch, calls } = mockFetch(() =>
      sse([health("b-1"), "event: revoked\ndata: {}\n\n"], { open: true }),
    );
    const h = harness();
    await subscribe({ ...base, fetch }, h.handlers);
    await tick(120_000);
    expect(calls).toHaveLength(1);
    expect(h.errors).toHaveLength(1);
    expect(h.errors[0]!.willRetry).toBe(false);
    expect(h.errors[0]!.error.message).toMatch(/revoked/);
  });

  it.each([401, 403, 400])("stops on HTTP %i without retrying", async (status) => {
    const { fetch, calls } = mockFetch(() => problem(status));
    const h = harness();
    await subscribe({ ...base, fetch }, h.handlers);
    await tick(120_000);
    expect(calls).toHaveLength(1);
    expect(h.errors).toHaveLength(1);
    expect(h.errors[0]!.willRetry).toBe(false);
    expect(h.errors[0]!.error).toMatchObject({ name: "ProblemError", status });
  });

  it("waits for Retry-After on 429, plus up to 25% of jitter", async () => {
    for (const [random, wait] of [[0, 7000], [1, 8750]] as const) {
      vi.spyOn(Math, "random").mockReturnValue(random);
      const { fetch, calls } = mockFetch(
        () => problem(429, { "retry-after": "7" }),
        () => sse([], { open: true }),
      );
      const h = harness();
      const done = subscribe({ ...base, fetch }, h.handlers);
      await tick(wait - 1);
      expect(calls, `random ${random}`).toHaveLength(1);
      await tick(1);
      expect(calls, `random ${random}`).toHaveLength(2);
      expect(h.errors[0]!.willRetry).toBe(true);
      h.ac.abort();
      await done;
    }
  });

  it("caps Retry-After at one hour, plus its jitter", async () => {
    for (const [random, wait] of [[0, 3_600_000], [1, 4_500_000]] as const) {
      vi.spyOn(Math, "random").mockReturnValue(random);
      const { fetch, calls } = mockFetch(
        () => problem(429, { "retry-after": "7200" }),
        () => sse([], { open: true }),
      );
      const h = harness();
      const done = subscribe({ ...base, fetch }, h.handlers);
      await tick(wait - 1);
      expect(calls, `random ${random}`).toHaveLength(1);
      await tick(1);
      expect(calls, `random ${random}`).toHaveLength(2);
      h.ac.abort();
      await done;
    }
  });

  it("backs off on 503 even without Retry-After", async () => {
    const { fetch, calls } = mockFetch(
      () => problem(503),
      () => sse([], { open: true }),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(1999);
    expect(calls).toHaveLength(1);
    await tick(1);
    expect(calls).toHaveLength(2);
    h.ac.abort();
    await done;
  });
});

describe("subscribe: abort", () => {
  it("does nothing when already aborted", async () => {
    const { fetch, calls } = mockFetch(() => sse([]));
    const h = harness();
    h.ac.abort();
    await subscribe({ ...base, fetch }, h.handlers);
    expect(calls).toHaveLength(0);
  });

  it("aborts the request, stops delivering and does not reconnect", async () => {
    const { fetch, calls } = mockFetch((c) => sse([health("b-1")], { open: true, signal: c.signal }));
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    h.ac.abort();
    await done;
    expect(calls[0]!.signal?.aborted).toBe(true);
    await tick(120_000);
    expect(calls).toHaveLength(1);
    expect(h.errors).toEqual([]);
    expect(h.events).toHaveLength(1);
  });

  it("stops while waiting to reconnect", async () => {
    const { fetch, calls } = mockFetch(() => sse([]));
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick(10);
    h.ac.abort();
    await done;
    await tick(120_000);
    expect(calls).toHaveLength(1);
  });

  it("stops while the request is still pending", async () => {
    const { fetch } = mockFetch(
      (c) =>
        new Promise<Response>((_, reject) =>
          c.signal?.addEventListener("abort", () =>
            reject(new DOMException("aborted", "AbortError")),
          ),
        ),
    );
    const h = harness();
    const done = subscribe({ ...base, fetch }, h.handlers);
    await tick();
    h.ac.abort();
    await done;
    expect(h.errors).toEqual([]);
  });

  it("stops when a handler throws, and reports it", async () => {
    const { fetch, calls } = mockFetch(() => sse([health("b-1")], { open: true }));
    const h = harness();
    await subscribe(
      { ...base, fetch },
      {
        ...h.handlers,
        onEvent: () => {
          throw new Error("boom");
        },
      },
    );
    await tick(120_000);
    expect(calls).toHaveLength(1);
    expect(h.errors[0]).toMatchObject({ willRetry: false });
    expect(h.errors[0]!.error.message).toBe("boom");
  });
});
