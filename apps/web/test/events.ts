import { http, HttpResponse } from 'msw'
import { server } from './msw'

const enc = new TextEncoder()

/** One `GET /api/v1/events` connection, driven by the test. */
export interface StreamConnection {
  readonly url: URL
  readonly topics: string | null
  readonly lastEventId: string | null
  /** The client went away: it aborted the request or cancelled the body. */
  readonly gone: boolean
  /** One event of `kind` (data `{}` unless given) with an optional id. */
  send(kind: string, opts?: { id?: string; data?: unknown }): void
  /** The server's keep-alive comment. */
  keepAlive(): void
  /** The server (or a proxy) closes the response without an `end` event. */
  close(): void
}

/** Answers the event stream with connections the test drives; `conns` lists them in order. */
export function mockEventStream() {
  const conns: StreamConnection[] = []
  server.use(
    http.get('/api/v1/events', ({ request }) => {
      let ctrl!: ReadableStreamDefaultController<Uint8Array>
      let gone = false
      request.signal.addEventListener('abort', () => {
        gone = true
      })
      const write = (text: string) => {
        if (!gone) ctrl.enqueue(enc.encode(text))
      }
      const url = new URL(request.url)
      conns.push({
        url,
        topics: url.searchParams.get('topics'),
        lastEventId: request.headers.get('Last-Event-ID'),
        get gone() {
          return gone
        },
        send(kind, opts = {}) {
          write(`${opts.id ? `id: ${opts.id}\n` : ''}event: ${kind}\ndata: ${JSON.stringify(opts.data ?? {})}\n\n`)
        },
        keepAlive() {
          write(': keep-alive\n\n')
        },
        close() {
          if (!gone) ctrl.close()
        },
      })
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          ctrl = c
          // MSW hands the response to fetch once the body has a first chunk; a real server sends headers at once.
          c.enqueue(enc.encode(': connected\n\n'))
        },
        cancel() {
          gone = true
        },
      })
      return new HttpResponse(body, { headers: { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' } })
    }),
  )
  return { conns }
}

/** The event stream answers `status` (a problem) with optional headers. */
export function mockEventStreamStatus(status: number, code: string, headers: Record<string, string> = {}) {
  let calls = 0
  server.use(
    http.get('/api/v1/events', () => {
      calls++
      return HttpResponse.json(
        { type: 'about:blank', code, title: code, status },
        { status, headers: { 'Content-Type': 'application/problem+json', ...headers } },
      )
    }),
  )
  return { calls: () => calls }
}
