import { apiFetch } from '@/api/client'
import { parseRetryAfter } from '@/api/errors'
import { SseParser } from './sse'
import type { LiveTopic } from './status'

/**
 * What the connection is doing. `open` is the only state in which the stream is delivering; `resumed` says the
 * request carried `Last-Event-ID`, so the node replays what was missed (or answers `resync`).
 */
export type StreamStatus =
  | { kind: 'connecting' }
  | { kind: 'open'; resumed: boolean }
  /** Disconnected; the next attempt starts in `retryInMs`. `busy` is a 429 `too-many-streams`. */
  | { kind: 'waiting'; reason: 'ended' | 'failed' | 'busy'; retryInMs: number }
  /** Disconnected on purpose (a hidden tab) until `resume`. */
  | { kind: 'paused' }
  /**
   * Given up for this credential and topic set, and nothing retries: revoked (event), 403, 401, or a 400 (an unknown
   * topic or a malformed query, which the same request would get again).
   */
  | { kind: 'stopped'; reason: 'revoked' | 'forbidden' | 'unauthenticated' | 'rejected' }

export interface StreamOptions {
  topics: readonly LiveTopic[]
  /** Each event's kind, data and control alike (`resync` included). Never its data: events only invalidate. */
  onEvent(kind: string): void
  onStatus(status: StreamStatus): void
  /** Defaults to the API client's fetch: the session cookie, the 401 flow and the serving-node header. */
  fetch?: (input: string, init: RequestInit) => Promise<Response>
  random?: () => number
}

export interface EventStream {
  /** Ends it for good: aborts the request and clears any retry. Nothing is reported after it. */
  close(): void
  /** Disconnects (aborting any request or retry) until `resume`, keeping the resume point. */
  pause(): void
  /** After `pause`: reconnects now, from the last event id, with the backoff started over. */
  resume(): void
  /** While waiting to retry after a failure (not a 429): reconnects now with the backoff started over. */
  retryNow(): void
}

export const BACKOFF_BASE_MS = 1_000
export const BACKOFF_MAX_MS = 60_000
/** A stream that stayed open this long was healthy: the next drop starts the backoff over. */
export const STABLE_MS = 60_000
/** A `Retry-After` beyond this is not waited out in full; polling covers the time either way. */
export const MAX_RETRY_AFTER_MS = 5 * 60_000
/**
 * Three keep-alives (the node sends one every 15 s). A stream silent this long has stalled without closing (sleep and
 * wake, a network change, a proxy that dropped it without a FIN, or one that buffers): drop it and reconnect.
 */
export const STALL_MS = 45_000
/** A request with no response headers this long (a node that accepted the connection and hangs) is retried. */
export const CONNECT_TIMEOUT_MS = 15_000

/**
 * "Equal jitter": between half and all of an exponential ceiling that is capped at a minute, so a retry is never
 * immediate and many tabs reconnecting after the same node restart spread out.
 */
export function backoffDelay(attempt: number, random: () => number = Math.random): number {
  const ceiling = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** Math.min(attempt, 16))
  return Math.round(ceiling / 2 + (random() * ceiling) / 2)
}

type Outcome = 'end' | 'eof' | 'error' | 'revoked'
type Phase = StreamStatus['kind'] | 'closed'

/**
 * Reads `GET /api/v1/events` with a streaming fetch (not EventSource, which cannot see the status or `Retry-After`
 * of a refused stream) and keeps it connected: reconnect with a jittered backoff after `end`, a closed body, a stall
 * or a network error, wait out `Retry-After` on 429, and stop for good on `revoked`, 403, 401 or 400.
 */
export function openEventStream(opts: StreamOptions): EventStream {
  const doFetch = opts.fetch ?? apiFetch
  const random = opts.random ?? Math.random
  const url = `/api/v1/events?topics=${opts.topics.join(',')}`
  let phase: Phase = 'connecting'
  let waitingFor: 'ended' | 'failed' | 'busy' | null = null
  // Every interruption (pause, retryNow, close) and every attempt bumps it: a continuation of an older attempt sees
  // that it is no longer current and stops without reporting anything.
  let generation = 0
  let attempt = 0
  let lastEventId: string | null = null
  let timer: ReturnType<typeof setTimeout> | undefined
  let deadline: ReturnType<typeof setTimeout> | undefined
  let controller: AbortController | null = null
  // Until when a 429's `Retry-After` asks us to stay away; a resume (a tab shown again) still honours it.
  let busyUntil = 0

  const report = (s: StreamStatus) => {
    if (phase === 'closed') return
    phase = s.kind
    waitingFor = s.kind === 'waiting' ? s.reason : null
    opts.onStatus(s)
  }

  function interrupt() {
    generation++
    clearTimeout(timer)
    timer = undefined
    clearTimeout(deadline)
    deadline = undefined
    controller?.abort()
    controller = null
  }

  function wait(reason: 'ended' | 'failed' | 'busy', retryInMs: number) {
    report({ kind: 'waiting', reason, retryInMs })
    timer = setTimeout(() => {
      timer = undefined
      void connect()
    }, retryInMs)
  }

  function retry(reason: 'ended' | 'failed' | 'busy', atLeastMs = 0) {
    const retryInMs = Math.max(atLeastMs, backoffDelay(attempt++, random))
    if (reason === 'busy') busyUntil = Date.now() + retryInMs
    wait(reason, retryInMs)
  }

  async function connect() {
    const mine = ++generation
    const current = () => mine === generation
    const ac = new AbortController()
    controller = ac
    report({ kind: 'connecting' })
    const headers: Record<string, string> = { Accept: 'text/event-stream' }
    const resumed = lastEventId !== null
    if (lastEventId !== null) headers['Last-Event-ID'] = lastEventId
    let response: Response
    // No headers in time: abort, and the catch below retries. A microtask later, not inside the timer callback, for the
    // same reason as the hidden-tab pause in live-updates.tsx (undici behind MSW trips an assertion on a synchronous
    // abort within a timer callback; harmless in browsers).
    deadline = setTimeout(() => void Promise.resolve().then(() => ac.abort()), CONNECT_TIMEOUT_MS)
    try {
      response = await doFetch(url, { headers, signal: ac.signal, cache: 'no-store' })
    } catch {
      if (current()) retry('failed')
      return
    } finally {
      if (current()) {
        clearTimeout(deadline)
        deadline = undefined
      }
    }
    if (!current()) {
      void response.body?.cancel().catch(() => {})
      return
    }
    const isStream = (response.headers.get('Content-Type') ?? '').startsWith('text/event-stream')
    if (!response.ok || !isStream || !response.body) {
      void response.body?.cancel().catch(() => {})
      if (response.status === 401) return report({ kind: 'stopped', reason: 'unauthenticated' })
      if (response.status === 403) return report({ kind: 'stopped', reason: 'forbidden' })
      if (response.status === 400) return report({ kind: 'stopped', reason: 'rejected' })
      if (response.status === 429) {
        const seconds = parseRetryAfter(response)
        return retry('busy', seconds === undefined ? 0 : Math.min(seconds * 1000, MAX_RETRY_AFTER_MS))
      }
      return retry('failed')
    }

    const openedAt = Date.now()
    busyUntil = 0
    report({ kind: 'open', resumed })
    const outcome = await read(response.body, ac.signal, current)
    ac.abort() // release the connection when the loop stopped early (`end`, `revoked`, a stall)
    if (!current()) return
    if (Date.now() - openedAt >= STABLE_MS) attempt = 0
    if (outcome === 'revoked') return report({ kind: 'stopped', reason: 'revoked' })
    retry(outcome === 'error' ? 'failed' : 'ended')
  }

  async function read(body: ReadableStream<Uint8Array>, signal: AbortSignal, current: () => boolean): Promise<Outcome> {
    const reader = body.getReader()
    // Not every fetch errors the body on abort: cancel it so a pending read settles and the server sees us go.
    const cancel = () => void reader.cancel().catch(() => {})
    signal.addEventListener('abort', cancel)
    // Reset by every chunk, keep-alive comments included: silence for STALL_MS means the connection is gone.
    let stalled = false
    let watchdog: ReturnType<typeof setTimeout> | undefined
    const arm = () => {
      clearTimeout(watchdog)
      watchdog = setTimeout(() => {
        stalled = true
        cancel()
      }, STALL_MS)
    }
    arm()
    const decoder = new TextDecoder()
    const parser = new SseParser()
    try {
      for (;;) {
        const { value, done } = await reader.read()
        if (stalled) return 'error'
        if (done || !current()) return 'eof'
        arm()
        for (const m of parser.push(decoder.decode(value, { stream: true }))) {
          if (m.id !== undefined) lastEventId = m.id === '' ? null : m.id
          if (m.data === undefined) continue // no data: nothing to dispatch (WHATWG), only the id counts
          const kind = m.event || 'message'
          if (kind === 'end') return 'end'
          if (kind === 'revoked') return 'revoked'
          opts.onEvent(kind)
          if (!current()) return 'eof'
        }
      }
    } catch {
      return 'error'
    } finally {
      clearTimeout(watchdog)
      signal.removeEventListener('abort', cancel)
      cancel()
    }
  }

  void connect()

  return {
    close() {
      if (phase === 'closed') return
      interrupt()
      phase = 'closed'
    },
    pause() {
      if (phase === 'closed' || phase === 'stopped' || phase === 'paused') return
      interrupt()
      report({ kind: 'paused' })
    },
    resume() {
      if (phase !== 'paused') return
      attempt = 0
      const left = busyUntil - Date.now()
      if (left > 0) wait('busy', left)
      else void connect()
    },
    retryNow() {
      if (phase !== 'waiting' || waitingFor === 'busy') return
      interrupt()
      attempt = 0
      void connect()
    },
  }
}
