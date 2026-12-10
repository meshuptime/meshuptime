import { ProblemError } from "./errors.js";
import type { components } from "./schema.js";
import { SseParser, type SseMessage } from "./sse.js";

type Schemas = components["schemas"];

/** The event kinds the server sends, with the schema of each one's data. */
export interface EventKinds {
  "monitor.health": Schemas["HealthEvent"];
  "monitor.removed": Schemas["MonitorRemovedEvent"];
  /** One health evaluation changed more than 128 monitors: refetch the health list. */
  "health.reload": Schemas["HealthReloadEvent"];
  "incident.changed": Schemas["IncidentChangedEvent"];
  "incidents.reload": Schemas["IncidentsReloadEvent"];
  "mesh.member": Schemas["MeshMemberEvent"];
  "mesh.local": Schemas["MeshLocalEvent"];
  "status_page.changed": Schemas["StatusPageChangedEvent"];
  "status_page.removed": Schemas["StatusPageRemovedEvent"];
  "status_pages.reload": Schemas["StatusPagesReloadEvent"];
  "announcement.changed": Schemas["AnnouncementChangedEvent"];
  "announcement.removed": Schemas["AnnouncementRemovedEvent"];
  "announcements.reload": Schemas["AnnouncementsReloadEvent"];
}

/** An event of the stream; narrow on `type` to get typed `data`. `id` is `<boot>-<seq>`. */
export type StreamEvent = {
  [K in keyof EventKinds]: { type: K; id: string; data: EventKinds[K] };
}[keyof EventKinds];

export type Topic = "health" | "incidents" | "mesh" | "status_pages" | "announcements";

export interface SubscribeOptions {
  baseUrl: string;
  token?: string | undefined;
  fetch?: typeof globalThis.fetch | undefined;
  headers?: Record<string, string> | undefined;
  /** Default: every topic the token may read. */
  topics?: readonly Topic[] | undefined;
  /** Resume after this event id (the first request sends it as `Last-Event-ID`). */
  lastEventId?: string | undefined;
  /** Reconnect when nothing, not even a keep-alive, arrives for this long. Default 60 s (the server sends one every 15 s). */
  idleTimeoutMs?: number | undefined;
}

export interface SubscribeHandlers {
  onEvent(event: StreamEvent): void;
  /** Events were missed (or the id is unknown to the node): refetch your snapshots. Streaming goes on. */
  onResync?(): void;
  /**
   * Something went wrong. `willRetry` is false when the subscription has stopped for good (the
   * credential was revoked or refused, the request was invalid, or a handler threw).
   */
  onError?(error: Error, willRetry: boolean): void;
  /** Stops the stream and any reconnecting. */
  signal: AbortSignal;
}

const BASE_DELAY_MS = 1000;
const MAX_DELAY_MS = 30_000;
/** The longest `Retry-After` honoured. */
const MAX_RETRY_AFTER_MS = 3_600_000;
const DEFAULT_IDLE_MS = 60_000;

/** Subscribing is over: stop for good. */
class Stop extends Error {}
/** This connection is over (the server said `end`): reconnect. */
class Reconnect extends Error {}

/**
 * Streams `GET /api/v1/events` with `fetch` (unlike EventSource, it can send a bearer token) and
 * reconnects as the API documents: after a network error, an `end` event or a closed stream, with
 * the last event id in `Last-Event-ID`, after a jittered delay of 1-2 s at first, doubling up to
 * 15-30 s (the server's `retry:` replaces the 1 s base, `Retry-After` is a lower bound). It stops
 * on `revoked`, on 400/401/403 and when `signal` aborts. The promise resolves once it has stopped;
 * it never rejects.
 */
export async function subscribe(
  options: SubscribeOptions,
  handlers: SubscribeHandlers,
): Promise<void> {
  const { signal } = handlers;
  const doFetch = options.fetch ?? globalThis.fetch.bind(globalThis);
  const url = new URL(`${options.baseUrl.replace(/\/+$/, "")}/api/v1/events`);
  if (options.topics?.length) url.searchParams.set("topics", options.topics.join(","));
  const idleMs = options.idleTimeoutMs ?? DEFAULT_IDLE_MS;

  let lastId = options.lastEventId;
  let baseDelay = BASE_DELAY_MS;
  let attempt = 0;

  const report = (error: Error, willRetry: boolean) => {
    if (signal.aborted) return;
    try {
      handlers.onError?.(error, willRetry);
    } catch {
      /* an error handler that throws must not take the loop down */
    }
  };

  // The first connection is immediate; every later one waits.
  let wait = 0;
  while (!signal.aborted) {
    if (wait > 0) await sleep(wait, signal);
    if (signal.aborted) break;

    let retryAfterMs = 0;
    try {
      const inner = new AbortController();
      const abort = () => inner.abort(signal.reason);
      signal.addEventListener("abort", abort, { once: true });
      let idle: ReturnType<typeof setTimeout> | undefined;
      const armIdle = () => {
        clearTimeout(idle);
        idle = setTimeout(() => inner.abort(new Error("the event stream went silent")), idleMs);
      };
      try {
        armIdle();
        const headers: Record<string, string> = { ...options.headers, Accept: "text/event-stream" };
        if (options.token) headers.Authorization = `Bearer ${options.token}`;
        if (lastId !== undefined) headers["Last-Event-ID"] = lastId;
        const response = await doFetch(url.toString(), { headers, signal: inner.signal });
        if (!response.ok) {
          const problem = await ProblemError.fromResponse(response);
          if (isRetryableStatus(response.status)) {
            retryAfterMs = parseRetryAfter(response.headers.get("retry-after"));
            report(problem, true);
          } else {
            report(problem, false);
            return;
          }
        } else if (!response.body) {
          report(new Error("the event stream has no body"), true);
        } else if (!response.headers.get("content-type")?.toLowerCase().startsWith("text/event-stream")) {
          await response.body?.cancel().catch(() => {});
          report(new Error("the response is not text/event-stream (a proxy or login page?)"), true);
        } else {
          await read(response.body, inner, armIdle);
        }
      } finally {
        clearTimeout(idle);
        signal.removeEventListener("abort", abort);
      }
    } catch (error) {
      if (error instanceof Stop) return;
      if (signal.aborted) break;
      report(error instanceof Error ? error : new Error(String(error)), true);
    }
    if (signal.aborted) break;
    wait = nextWait(baseDelay, attempt, retryAfterMs);
    attempt++;
  }

  /** Reads one connection's body until it closes; throws {@link Stop} when subscribing is over. */
  async function read(
    body: ReadableStream<Uint8Array>,
    inner: AbortController,
    armIdle: () => void,
  ): Promise<void> {
    const reader = body.getReader();
    const cancel = () => void reader.cancel().catch(() => {});
    inner.signal.addEventListener("abort", cancel, { once: true });
    const decoder = new TextDecoder();
    const parser = new SseParser({
      onComment: () => {
        attempt = 0; // a keep-alive proves it too
      },
      onRetry: (ms) => {
        baseDelay = ms;
      },
      onMessage: (message) => {
        attempt = 0; // a complete event proves the connection works
        if (message.id !== "") lastId = message.id;
        dispatch(message);
      },
    });
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done || signal.aborted) return;
        armIdle();
        parser.push(decoder.decode(value, { stream: true }));
      }
    } catch (error) {
      if (!(error instanceof Reconnect)) throw error;
    } finally {
      inner.signal.removeEventListener("abort", cancel);
      cancel();
    }
  }

  function dispatch(message: SseMessage): void {
    if (signal.aborted) throw new Stop();
    switch (message.event) {
      case "resync":
        return guard(() => handlers.onResync?.());
      case "end":
        throw new Reconnect(); // the stream's lifetime is up: do not wait for the server to close it
      case "revoked":
        report(new Error("the event stream's credential was revoked or no longer covers its topics"), false);
        throw new Stop();
    }
    if (!(message.event in KINDS)) return; // a kind this SDK does not know: skipped
    let data: unknown;
    try {
      data = JSON.parse(message.data);
    } catch {
      report(new Error(`a "${message.event}" event carried data that is not JSON`), true);
      return;
    }
    guard(() => handlers.onEvent({ type: message.event, id: message.id, data } as StreamEvent));
  }

  function guard(call: () => void): void {
    try {
      call();
    } catch (error) {
      report(error instanceof Error ? error : new Error(String(error)), false);
      throw new Stop();
    }
  }
}

const KINDS: Record<keyof EventKinds, true> = {
  "monitor.health": true,
  "monitor.removed": true,
  "health.reload": true,
  "status_page.changed": true,
  "status_page.removed": true,
  "status_pages.reload": true,
  "announcement.changed": true,
  "announcement.removed": true,
  "announcements.reload": true,
  "incident.changed": true,
  "incidents.reload": true,
  "mesh.member": true,
  "mesh.local": true,
};

/** 429 and 503 are the server asking for patience; other 5xx and 408 are transient too. */
function isRetryableStatus(status: number): boolean {
  return status === 408 || status === 429 || status >= 500;
}

/**
 * The wait before reconnecting, with equal jitter: uniform between half the nominal delay and the
 * whole of it, where the nominal delay is `base * 2^attempt` up to 30 s whatever the server's
 * `retry:` says. The half is floored at 1 s before jittering, so the first reconnect waits a
 * uniform 1-2 s and no wait is under 1 s. `Retry-After` is a lower bound (honoured up to one hour)
 * with up to 25% extra, so clients refused together do not return together.
 */
function nextWait(base: number, attempt: number, retryAfterMs: number): number {
  const nominal = Math.min(base * 2 ** Math.min(attempt, 20), MAX_DELAY_MS);
  const half = Math.max(nominal / 2, BASE_DELAY_MS);
  const jittered = Math.min(Math.round(half + half * Math.random()), MAX_DELAY_MS);
  const asked = Math.min(retryAfterMs, MAX_RETRY_AFTER_MS) * (1 + 0.25 * Math.random());
  return Math.max(jittered, asked);
}

function parseRetryAfter(value: string | null): number {
  if (!value) return 0;
  const seconds = Number(value);
  if (Number.isFinite(seconds)) return Math.max(0, seconds * 1000);
  const date = Date.parse(value);
  return Number.isNaN(date) ? 0 : Math.max(0, date - Date.now());
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(done, ms);
    function done() {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    }
    signal.addEventListener("abort", done, { once: true });
  });
}
