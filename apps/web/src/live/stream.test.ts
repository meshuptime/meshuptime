import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { LiveTopic } from './status'
import {
  BACKOFF_MAX_MS,
  backoffDelay,
  CONNECT_TIMEOUT_MS,
  MAX_RETRY_AFTER_MS,
  openEventStream,
  STABLE_MS,
  STALL_MS,
  type StreamStatus,
} from './stream'

const enc = new TextEncoder()

// The real timer, captured before any faking: `flush` waits one real macrotask, which drains the promise chains.
const realSetTimeout = globalThis.setTimeout
beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] }))
afterEach(() => vi.useRealTimers())

const flush = () => new Promise<void>((r) => realSetTimeout(r, 0))
const advance = async (ms: number) => {
  await vi.advanceTimersByTimeAsync(ms)
  await flush()
}

interface Call {
  url: URL
  headers: Headers
  signal: AbortSignal
  /** 200, `text/event-stream` unless `contentType` says otherwise. */
  open(contentType?: string): Promise<void>
  respond(status: number, headers?: Record<string, string>): Promise<void>
  fail(): Promise<void>
  write(text: string): Promise<void>
  event(kind: string, id?: string): Promise<void>
  /** The server closes the body without `end`. */
  eof(): Promise<void>
  readonly cancelled: boolean
}

/** A fetch whose every call the test answers by hand. */
function fakeFetch() {
  const calls: Call[] = []
  const fetch = (input: string, init: RequestInit = {}) =>
    new Promise<Response>((resolve, reject) => {
      let ctrl!: ReadableStreamDefaultController<Uint8Array>
      let cancelled = false
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          ctrl = c
        },
        cancel() {
          cancelled = true
        },
      })
      const signal = init.signal!
      signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
      calls.push({
        url: new URL(input, location.origin),
        headers: new Headers(init.headers),
        signal,
        open: async (contentType = 'text/event-stream') => {
          resolve(new Response(body, { status: 200, headers: { 'Content-Type': contentType } }))
          await flush()
        },
        respond: async (status, headers = {}) => {
          resolve(
            new Response(JSON.stringify({ code: 'x', title: 'x', status }), {
              status,
              headers: { 'Content-Type': 'application/problem+json', ...headers },
            }),
          )
          await flush()
        },
        fail: async () => {
          reject(new TypeError('Failed to fetch'))
          await flush()
        },
        write: async (text) => {
          ctrl.enqueue(enc.encode(text))
          await flush()
        },
        event: async (kind, id) => {
          ctrl.enqueue(enc.encode(`${id ? `id: ${id}\n` : ''}event: ${kind}\ndata: {}\n\n`))
          await flush()
        },
        eof: async () => {
          ctrl.close()
          await flush()
        },
        get cancelled() {
          return cancelled
        },
      })
    })
  return { calls, fetch }
}

function start(opts: { topics?: LiveTopic[]; random?: () => number } = {}) {
  const f = fakeFetch()
  const onEvent = vi.fn<(kind: string) => void>()
  const statuses: StreamStatus[] = []
  const stream = openEventStream({
    topics: opts.topics ?? ['health', 'incidents'],
    fetch: f.fetch,
    random: opts.random ?? (() => 0),
    onEvent,
    onStatus: (s) => statuses.push(s),
  })
  return { ...f, onEvent, statuses, stream, close: () => stream.close(), last: () => statuses.at(-1) }
}

describe('connecting', () => {
  it('asks for the given topics as an event stream, then reports it open', async () => {
    const s = start({ topics: ['health', 'incidents', 'mesh'] })
    await flush()
    expect(s.calls).toHaveLength(1)
    const c = s.calls[0]
    expect(c.url.pathname).toBe('/api/v1/events')
    expect(c.url.searchParams.get('topics')).toBe('health,incidents,mesh')
    expect(c.headers.get('Accept')).toBe('text/event-stream')
    expect(c.headers.has('Last-Event-ID')).toBe(false)
    expect(s.last()).toEqual({ kind: 'connecting' })
    await c.open()
    expect(s.last()).toEqual({ kind: 'open', resumed: false })
  })

  it('a 200 that is not an event stream is not live: it backs off', async () => {
    const s = start()
    await flush()
    await s.calls[0].open('text/html')
    expect(s.statuses.some((x) => x.kind === 'open')).toBe(false)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 500 })
    expect(s.calls[0].cancelled).toBe(true)
  })
})

describe('events', () => {
  it("passes on each event's kind, never its data, and skips keep-alives", async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    await s.calls[0].write(': keep-alive\n\n')
    await s.calls[0].write('id: b-1\nevent: monitor.health\ndata: {"monitor_id":"m1","state":"down"}\n\n')
    await s.calls[0].write('event: resync\ndata: {}\n\n')
    await s.calls[0].event('incident.changed', 'b-2')
    await s.calls[0].event('health.reload', 'b-3')
    expect(s.onEvent.mock.calls).toEqual([['monitor.health'], ['resync'], ['incident.changed'], ['health.reload']])
  })
})

describe('end', () => {
  it('reconnects after a jittered backoff, resuming from the last id', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    await s.calls[0].event('incident.changed', 'b-7')
    await s.calls[0].event('resync') // control events carry no id: the last id stays
    await s.calls[0].event('end')
    expect(s.onEvent.mock.calls).toEqual([['incident.changed'], ['resync']])
    expect(s.calls[0].cancelled).toBe(true)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'ended', retryInMs: 500 })
    await advance(499)
    expect(s.calls).toHaveLength(1)
    await advance(1)
    expect(s.calls).toHaveLength(2)
    expect(s.calls[1].headers.get('Last-Event-ID')).toBe('b-7')
    await s.calls[1].open()
    expect(s.last()).toEqual({ kind: 'open', resumed: true })
  })

  it('a body that ends without `end` reconnects too', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    await s.calls[0].eof()
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'ended', retryInMs: 500 })
    await advance(500)
    expect(s.calls).toHaveLength(2)
  })
})

describe('backoff', () => {
  it('is jittered between half and all of an exponential ceiling, capped at about a minute', () => {
    expect(backoffDelay(0, () => 0)).toBe(500)
    expect(backoffDelay(0, () => 1)).toBe(1000)
    expect(backoffDelay(3, () => 0.5)).toBe(6000) // ceiling 8 s
    expect(backoffDelay(30, () => 1)).toBe(BACKOFF_MAX_MS)
    expect(backoffDelay(30, () => 0)).toBe(BACKOFF_MAX_MS / 2)
    expect(BACKOFF_MAX_MS).toBe(60_000)
  })

  it('network errors back off exponentially up to the cap, and never stop retrying', async () => {
    const s = start({ random: () => 1 })
    const delays: number[] = []
    for (let i = 0; i < 9; i++) {
      await flush()
      await s.calls[i].fail()
      const w = s.last()
      expect(w).toMatchObject({ kind: 'waiting', reason: 'failed' })
      delays.push((w as { retryInMs: number }).retryInMs)
      await advance(delays[i])
    }
    expect(delays).toEqual([1000, 2000, 4000, 8000, 16000, 32000, 60000, 60000, 60000])
    expect(s.calls).toHaveLength(10)
  })

  it('5xx and other statuses back off the same way', async () => {
    const s = start({ random: () => 1 })
    await flush()
    await s.calls[0].respond(503)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 1000 })
    await advance(1000)
    await s.calls[1].respond(502)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 2000 })
  })

  it('starts over once a stream has stayed up a while, but not after a short-lived one', async () => {
    const s = start({ random: () => 1 })
    await flush()
    await s.calls[0].fail()
    await advance(1000)
    await s.calls[1].fail()
    await advance(2000)
    // Opens and ends at once: still backing off.
    await s.calls[2].open()
    await s.calls[2].event('end')
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'ended', retryInMs: 4000 })
    await advance(4000)
    // Stays up (keep-alives every 15 s): the next drop starts from the base delay again.
    await s.calls[3].open()
    for (let t = 0; t < STABLE_MS; t += 15_000) {
      await advance(15_000)
      await s.calls[3].write(': keep-alive\n\n')
    }
    await s.calls[3].event('end')
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'ended', retryInMs: 1000 })
  })
})

describe('429 too-many-streams', () => {
  it('stays off the stream until Retry-After has passed', async () => {
    const s = start()
    await flush()
    await s.calls[0].respond(429, { 'Retry-After': '30' })
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'busy', retryInMs: 30_000 })
    await advance(29_999)
    expect(s.calls).toHaveLength(1)
    await advance(1)
    expect(s.calls).toHaveLength(2)
  })

  it('without Retry-After it backs off; a huge Retry-After is capped', async () => {
    const s = start()
    await flush()
    await s.calls[0].respond(429)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'busy', retryInMs: 500 })
    await advance(500)
    await s.calls[1].respond(429, { 'Retry-After': '86400' })
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'busy', retryInMs: MAX_RETRY_AFTER_MS })
  })
})

describe('stopping for good', () => {
  it('revoked: cancels the body and never reconnects', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    await s.calls[0].event('revoked')
    expect(s.last()).toEqual({ kind: 'stopped', reason: 'revoked' })
    expect(s.onEvent).not.toHaveBeenCalled()
    expect(s.calls[0].cancelled).toBe(true)
    expect(vi.getTimerCount()).toBe(0)
    await advance(10 * 60_000)
    expect(s.calls).toHaveLength(1)
  })

  it.each([
    [403, 'forbidden'],
    [401, 'unauthenticated'],
    [400, 'rejected'],
  ] as const)('%i: stops (%s) without retrying', async (status, reason) => {
    const s = start()
    await flush()
    await s.calls[0].respond(status)
    expect(s.last()).toEqual({ kind: 'stopped', reason })
    expect(vi.getTimerCount()).toBe(0)
    await advance(10 * 60_000)
    expect(s.calls).toHaveLength(1)
  })
})

describe('close', () => {
  it('while open: cancels the body, reports nothing more and leaves no timer', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    const seen = s.statuses.length
    s.close()
    await flush()
    expect(s.calls[0].signal.aborted).toBe(true)
    expect(s.calls[0].cancelled).toBe(true)
    expect(s.statuses).toHaveLength(seen)
    expect(vi.getTimerCount()).toBe(0)
    await advance(10 * 60_000)
    expect(s.calls).toHaveLength(1)
  })

  it('while waiting: clears the retry timer', async () => {
    const s = start()
    await flush()
    await s.calls[0].fail()
    expect(vi.getTimerCount()).toBe(1)
    s.close()
    expect(vi.getTimerCount()).toBe(0)
    await advance(10 * 60_000)
    expect(s.calls).toHaveLength(1)
  })

  it('while connecting: aborts the request and reports nothing more', async () => {
    const s = start()
    await flush()
    const seen = s.statuses.length
    s.close()
    await flush()
    expect(s.calls[0].signal.aborted).toBe(true)
    expect(s.statuses).toHaveLength(seen)
    expect(vi.getTimerCount()).toBe(0)
  })
})

describe('keep-alive watchdog', () => {
  it('a stream that goes quiet for three keep-alives is dropped and reconnected', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    expect(STALL_MS).toBe(45_000)
    await advance(STALL_MS - 1)
    expect(s.last()).toEqual({ kind: 'open', resumed: false })
    await advance(1)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 500 })
    expect(s.calls[0].cancelled).toBe(true)
    await advance(500)
    expect(s.calls).toHaveLength(2)
  })

  it('every chunk, keep-alive comments included, resets it', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    for (let i = 0; i < 6; i++) {
      await advance(30_000)
      await s.calls[0].write(': keep-alive\n\n')
    }
    expect(s.last()).toEqual({ kind: 'open', resumed: false })
    await advance(30_000)
    await s.calls[0].event('incident.changed', 'b-1')
    await advance(STALL_MS - 1)
    expect(s.last()).toEqual({ kind: 'open', resumed: false })
    await advance(1)
    expect(s.last()).toMatchObject({ kind: 'waiting', reason: 'failed' })
  })
})

describe('pause and resume (a hidden tab)', () => {
  it('pause disconnects and keeps nothing running; resume reconnects at once from the last id', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    await s.calls[0].event('monitor.health', 'b-3')
    s.stream.pause()
    await flush()
    expect(s.last()).toEqual({ kind: 'paused' })
    expect(s.calls[0].cancelled).toBe(true)
    expect(vi.getTimerCount()).toBe(0)
    await advance(10 * 60_000)
    expect(s.calls).toHaveLength(1)
    s.stream.resume()
    await flush()
    expect(s.calls).toHaveLength(2)
    expect(s.calls[1].headers.get('Last-Event-ID')).toBe('b-3')
    await s.calls[1].open()
    expect(s.last()).toEqual({ kind: 'open', resumed: true })
  })

  it('pausing while waiting clears the retry; resuming starts the backoff over', async () => {
    const s = start({ random: () => 1 })
    await flush()
    await s.calls[0].fail()
    await advance(1000)
    await s.calls[1].fail()
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 2000 })
    s.stream.pause()
    expect(vi.getTimerCount()).toBe(0)
    s.stream.resume()
    await flush()
    expect(s.calls).toHaveLength(3)
    await s.calls[2].fail()
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 1000 })
  })

  it('pausing while connecting aborts the request, and nothing it settles to is reported', async () => {
    const s = start()
    await flush()
    s.stream.pause()
    await flush()
    expect(s.calls[0].signal.aborted).toBe(true)
    expect(s.last()).toEqual({ kind: 'paused' })
  })

  it('resume does nothing unless paused; after close, nothing does anything', async () => {
    const s = start()
    await flush()
    await s.calls[0].open()
    s.stream.resume()
    await flush()
    expect(s.calls).toHaveLength(1)
    s.close()
    const seen = s.statuses.length
    s.stream.pause()
    s.stream.resume()
    s.stream.retryNow()
    await flush()
    expect(s.calls).toHaveLength(1)
    expect(s.statuses).toHaveLength(seen)
  })

  it('a stopped stream stays stopped', async () => {
    const s = start()
    await flush()
    await s.calls[0].respond(403)
    s.stream.pause()
    s.stream.resume()
    s.stream.retryNow()
    await flush()
    expect(s.calls).toHaveLength(1)
    expect(s.last()).toEqual({ kind: 'stopped', reason: 'forbidden' })
  })
})

describe('retryNow (the browser is back online)', () => {
  it('while waiting after failures: reconnects at once with the backoff reset', async () => {
    const s = start({ random: () => 1 })
    for (let i = 0; i < 5; i++) {
      await flush()
      await s.calls[i].fail()
      if (i < 4) await advance((s.last() as { retryInMs: number }).retryInMs)
    }
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 16_000 })
    s.stream.retryNow()
    await flush()
    expect(s.calls).toHaveLength(6)
    expect(vi.getTimerCount()).toBe(1) // the new attempt's connect deadline; the old retry timer is gone
    await s.calls[5].fail()
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 1000 })
  })

  it('does nothing while open or connecting, nor during a 429 wait', async () => {
    const s = start()
    await flush()
    s.stream.retryNow()
    await flush()
    expect(s.calls).toHaveLength(1)
    await s.calls[0].respond(429, { 'Retry-After': '60' })
    s.stream.retryNow()
    await flush()
    expect(s.calls).toHaveLength(1)
    await advance(60_000)
    await s.calls[1].open()
    s.stream.retryNow()
    await flush()
    expect(s.calls).toHaveLength(2)
  })
})

describe('connect deadline', () => {
  it('a request that gets no headers within 15 s is aborted and retried with backoff', async () => {
    const s = start()
    await flush()
    expect(CONNECT_TIMEOUT_MS).toBe(15_000)
    await advance(CONNECT_TIMEOUT_MS - 1)
    expect(s.calls[0].signal.aborted).toBe(false)
    expect(s.last()).toEqual({ kind: 'connecting' })
    await advance(1)
    expect(s.calls[0].signal.aborted).toBe(true)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'failed', retryInMs: 500 })
    await advance(500)
    expect(s.calls).toHaveLength(2)
  })

  it('headers in time: the deadline is gone, the stream stays open', async () => {
    const s = start()
    await flush()
    await advance(10_000)
    await s.calls[0].open()
    await advance(30_000)
    expect(s.calls[0].signal.aborted).toBe(false)
    expect(s.last()).toEqual({ kind: 'open', resumed: false })
  })
})

describe('resuming during a 429 wait', () => {
  it('honours what is left of Retry-After', async () => {
    const s = start()
    await flush()
    await s.calls[0].respond(429, { 'Retry-After': '60' })
    await advance(10_000)
    s.stream.pause()
    await advance(10_000)
    s.stream.resume()
    await flush()
    expect(s.calls).toHaveLength(1)
    expect(s.last()).toEqual({ kind: 'waiting', reason: 'busy', retryInMs: 40_000 })
    await advance(39_999)
    expect(s.calls).toHaveLength(1)
    await advance(1)
    expect(s.calls).toHaveLength(2)
  })
})
