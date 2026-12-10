import { http, HttpResponse } from 'msw'
import { setupServer } from 'msw/node'

/**
 * By default the live event stream is refused at once (a 400 problem): the console stops it as `rejected` and stays on
 * 10 s polling, exactly as before live updates, and no test holds a stream request open past its end (an open one
 * aborted at teardown let requests leak into the next test). Tests of the stream override this with
 * `mockEventStream()` (test/events.ts).
 */
export const server = setupServer(
  http.get('/api/v1/events', () =>
    HttpResponse.json(
      { type: 'about:blank', code: 'invalid-request', title: 'Live updates are off in this test', status: 400 },
      { status: 400, headers: { 'Content-Type': 'application/problem+json' } },
    ),
  ),
)
