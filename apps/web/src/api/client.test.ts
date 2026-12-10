import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { server } from '../../test/msw'
import { api, configureApi, resetApiForTests, unwrap } from './client'
import { ApiError } from './errors'
import { nodeStore } from './node-store'
import { sessionStore } from './session-store'

const problem = (status: number, code: string, extra: Record<string, unknown> = {}, headers = {}) =>
  HttpResponse.json(
    { type: `urn:x:${code}`, title: code, status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json', ...headers } },
  )

const hooks = {
  onUnauthenticated: vi.fn(),
  reauthenticate: vi.fn(async () => {}),
  refreshSession: vi.fn(async () => {}),
}

// A real macrotask that fake timers do not intercept.
const macrotask = () =>
  new Promise<void>((resolve) => {
    const c = new MessageChannel()
    c.port1.onmessage = () => {
      c.port1.close()
      resolve()
    }
    c.port2.postMessage(0)
  })

const body = {} as never
const id = { params: { path: { id: 'x' } } }

beforeEach(() => {
  vi.clearAllMocks()
  hooks.reauthenticate.mockImplementation(async () => {})
  hooks.refreshSession.mockImplementation(async () => {})
  resetApiForTests()
  configureApi(hooks)
  sessionStore.set(null)
})

describe('csrf header', () => {
  it('sends X-CSRF-Token on POST/PUT/PATCH/DELETE and never on GET', async () => {
    sessionStore.set('tok-1')
    const seen: Record<string, string | null> = {}
    server.use(
      http.all('http://localhost:3000/api/*', ({ request }) => {
        seen[request.method] = request.headers.get('x-csrf-token')
        return HttpResponse.json({})
      }),
    )
    await api.POST('/api/v1/auth/logout')
    await api.PUT('/api/v1/monitors/{id}', { ...id, body })
    await api.PATCH('/api/v1/users/{id}', { ...id, body })
    await api.DELETE('/api/v1/users/{id}', id)
    await api.GET('/api/v1/system')
    expect(seen).toEqual({ POST: 'tok-1', PUT: 'tok-1', PATCH: 'tok-1', DELETE: 'tok-1', GET: null })
  })

  it('omits X-CSRF-Token when no token is known', async () => {
    let header: string | null = 'unset'
    server.use(
      http.post('http://localhost:3000/api/v1/auth/logout', ({ request }) => {
        header = request.headers.get('x-csrf-token')
        return HttpResponse.json({})
      }),
    )
    await api.POST('/api/v1/auth/logout')
    expect(header).toBeNull()
  })
})

describe('retries', () => {
  it('adds one Idempotency-Key and keeps it across a reauthentication retry', async () => {
    sessionStore.set('old')
    hooks.reauthenticate.mockImplementation(async () => sessionStore.set('new'))
    const calls: { key: string | null; csrf: string | null; text: string }[] = []
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', async ({ request }) => {
        calls.push({
          key: request.headers.get('idempotency-key'),
          csrf: request.headers.get('x-csrf-token'),
          text: await request.text(),
        })
        return calls.length === 1 ? problem(403, 'reauthentication-required') : HttpResponse.json({}, { status: 201 })
      }),
    )
    const res = await api.POST('/api/v1/monitors', { body: { name: 'a' } as never })
    expect(res.response.status).toBe(201)
    expect(calls).toHaveLength(2)
    expect(calls[0].key).toBeTruthy()
    expect(calls[1].key).toBe(calls[0].key)
    expect(calls[0].csrf).toBe('old')
    expect(calls[1].csrf).toBe('new')
    expect(calls[1].text).toBe(calls[0].text)
    expect(calls[1].text).toContain('"name":"a"')
  })

  it('csrf-failed refreshes the session and retries once', async () => {
    sessionStore.set('stale')
    hooks.refreshSession.mockImplementation(async () => sessionStore.set('fresh'))
    const csrfs: (string | null)[] = []
    server.use(
      http.post('http://localhost:3000/api/v1/auth/logout', ({ request }) => {
        csrfs.push(request.headers.get('x-csrf-token'))
        return csrfs.length === 1 ? problem(403, 'csrf-failed') : HttpResponse.json({})
      }),
    )
    const res = await api.POST('/api/v1/auth/logout')
    expect(res.response.ok).toBe(true)
    expect(hooks.refreshSession).toHaveBeenCalledTimes(1)
    expect(csrfs).toEqual(['stale', 'fresh'])
  })

  it('a second reauthentication-required is surfaced, not retried', async () => {
    let n = 0
    server.use(
      http.post('http://localhost:3000/api/v1/auth/logout', () => {
        n++
        return problem(403, 'reauthentication-required')
      }),
    )
    const err = await unwrap(api.POST('/api/v1/auth/logout')).catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ApiError)
    expect((err as ApiError).code).toBe('reauthentication-required')
    expect(hooks.reauthenticate).toHaveBeenCalledTimes(1)
    expect(n).toBe(2)
  })

  it('write-outcome-unknown retries once with the same Idempotency-Key', async () => {
    const keys: (string | null)[] = []
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', ({ request }) => {
        keys.push(request.headers.get('idempotency-key'))
        return keys.length === 1
          ? problem(503, 'write-outcome-unknown', {}, { 'Retry-After': '0' })
          : HttpResponse.json({}, { status: 201 })
      }),
    )
    const res = await api.POST('/api/v1/monitors', { body })
    expect(res.response.status).toBe(201)
    expect(keys).toHaveLength(2)
    expect(keys[1]).toBe(keys[0])
  })

  it('write-outcome-unknown is retried only once', async () => {
    let n = 0
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', () => {
        n++
        return problem(503, 'write-outcome-unknown', {}, { 'Retry-After': '0' })
      }),
    )
    const err = await unwrap(api.POST('/api/v1/monitors', { body })).catch((e: unknown) => e)
    expect((err as ApiError).code).toBe('write-outcome-unknown')
    expect(n).toBe(2)
  })
})

describe('errors', () => {
  it('maps problem+json to ApiError', async () => {
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', () =>
        problem(422, 'validation-failed', {
          detail: 'bad',
          request_id: 'req-9',
          errors: [{ path: 'name', message: 'too short' }],
        }),
      ),
    )
    const err = (await unwrap(api.POST('/api/v1/monitors', { body })).catch((e: unknown) => e)) as ApiError
    expect(err).toBeInstanceOf(ApiError)
    expect(err.status).toBe(422)
    expect(err.code).toBe('validation-failed')
    expect(err.detail).toBe('bad')
    expect(err.requestId).toBe('req-9')
    expect(err.fieldErrors).toEqual([{ field: 'name', message: 'too short' }])
  })

  it('non-JSON 502 becomes code "unavailable"', async () => {
    server.use(
      http.get('http://localhost:3000/api/v1/system', () =>
        new HttpResponse('<html>bad gateway</html>', { status: 502, headers: { 'Content-Type': 'text/html' } }),
      ),
    )
    const err = (await unwrap(api.GET('/api/v1/system')).catch((e: unknown) => e)) as ApiError
    expect(err.code).toBe('unavailable')
    expect(err.status).toBe(502)
  })

  it('non-JSON other status becomes http-<status>', async () => {
    server.use(http.get('http://localhost:3000/api/v1/system', () => new HttpResponse('nope', { status: 418 })))
    const err = (await unwrap(api.GET('/api/v1/system')).catch((e: unknown) => e)) as ApiError
    expect(err.code).toBe('http-418')
  })

  it('429 rate-limited sets retryAfterSeconds from Retry-After', async () => {
    server.use(
      http.get('http://localhost:3000/api/v1/system', () => problem(429, 'rate-limited', {}, { 'Retry-After': '7' })),
    )
    const err = (await unwrap(api.GET('/api/v1/system')).catch((e: unknown) => e)) as ApiError
    expect(err.code).toBe('rate-limited')
    expect(err.retryAfterSeconds).toBe(7)
  })
})

describe('unauthenticated', () => {
  it('401 calls onUnauthenticated once per burst', async () => {
    server.use(http.get('http://localhost:3000/api/v1/system', () => problem(401, 'unauthorized')))
    await Promise.all([api.GET('/api/v1/system'), api.GET('/api/v1/system'), api.GET('/api/v1/system')])
    expect(hooks.onUnauthenticated).toHaveBeenCalledTimes(1)
  })

  it('401 sign-in-failed from /api/v1/auth/passkey/login/finish does not call onUnauthenticated', async () => {
    server.use(
      http.post('http://localhost:3000/api/v1/auth/passkey/login/finish', () => problem(401, 'sign-in-failed')),
    )
    const err = (await unwrap(api.POST('/api/v1/auth/passkey/login/finish', { body })).catch(
      (e: unknown) => e,
    )) as ApiError
    expect(err.code).toBe('sign-in-failed')
    expect(hooks.onUnauthenticated).not.toHaveBeenCalled()
  })

  it('401 unauthorized on an /api/v1/auth/ path does not call onUnauthenticated', async () => {
    server.use(http.get('http://localhost:3000/api/v1/auth/session', () => problem(401, 'unauthorized')))
    await api.GET('/api/v1/auth/session')
    expect(hooks.onUnauthenticated).not.toHaveBeenCalled()
  })
})

describe('node store', () => {
  it('records X-Meshuptime-Node and notifies subscribers', async () => {
    server.use(
      http.get('http://localhost:3000/api/v1/system', () =>
        HttpResponse.json({}, { headers: { 'X-Meshuptime-Node': 'node-b' } }),
      ),
    )
    const fn = vi.fn()
    const off = nodeStore.subscribe(fn)
    await api.GET('/api/v1/system')
    expect(nodeStore.lastNodeId).toBe('node-b')
    expect(fn).toHaveBeenCalled()
    off()
    fn.mockClear()
    server.use(
      http.get('http://localhost:3000/api/v1/system', () =>
        HttpResponse.json({}, { headers: { 'X-Meshuptime-Node': 'node-c' } }),
      ),
    )
    await api.GET('/api/v1/system')
    expect(nodeStore.lastNodeId).toBe('node-c')
    expect(fn).not.toHaveBeenCalled()
  })
})

describe('hardening', () => {
  it('shares one in-flight reauthenticate() across parallel 403s, each retry keeping its own key', async () => {
    let release!: () => void
    hooks.reauthenticate.mockImplementation(
      () => new Promise<void>((r) => (release = () => (sessionStore.set('new'), r()))),
    )
    const first = new Map<string, number>()
    const all: string[] = []
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', ({ request }) => {
        const key = request.headers.get('idempotency-key')!
        all.push(key)
        const n = (first.get(key) ?? 0) + 1
        first.set(key, n)
        return n === 1 ? problem(403, 'reauthentication-required') : HttpResponse.json({}, { status: 201 })
      }),
    )
    const reqs = [1, 2, 3].map(() => api.POST('/api/v1/monitors', { body }))
    await vi.waitFor(() => expect(first.size).toBe(3))
    await vi.waitFor(() => expect(hooks.reauthenticate).toHaveBeenCalled())
    release()
    const res = await Promise.all(reqs)
    expect(res.map((r) => r.response.status)).toEqual([201, 201, 201])
    expect(hooks.reauthenticate).toHaveBeenCalledTimes(1)
    expect(first.size).toBe(3)
    expect([...first.values()]).toEqual([2, 2, 2])
  })

  it('shares one in-flight refreshSession() across parallel csrf-failed', async () => {
    const seen = new Set<string>()
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', ({ request }) => {
        const key = request.headers.get('idempotency-key')!
        if (!seen.has(key)) {
          seen.add(key)
          return problem(403, 'csrf-failed')
        }
        return HttpResponse.json({}, { status: 201 })
      }),
    )
    hooks.refreshSession.mockImplementation(() => new Promise((r) => setTimeout(r, 20)))
    const res = await Promise.all([1, 2, 3].map(() => api.POST('/api/v1/monitors', { body })))
    expect(res.every((r) => r.response.status === 201)).toBe(true)
    expect(hooks.refreshSession).toHaveBeenCalledTimes(1)
  })

  it('rethrows an ApiError from a rejecting reauthenticate() as is, through unwrap', async () => {
    const cancel = new ApiError({ status: 403, code: 'reauthentication-cancelled', title: 'cancelled' })
    hooks.reauthenticate.mockRejectedValue(cancel)
    server.use(http.post('http://localhost:3000/api/v1/monitors', () => problem(403, 'reauthentication-required')))
    const err = await unwrap(api.POST('/api/v1/monitors', { body })).catch((e: unknown) => e)
    expect(err).toBe(cancel)
  })

  it('wraps a non-ApiError reauthenticate() rejection as reauthentication-cancelled', async () => {
    hooks.reauthenticate.mockRejectedValue(new DOMException('aborted', 'NotAllowedError'))
    server.use(http.post('http://localhost:3000/api/v1/monitors', () => problem(403, 'reauthentication-required')))
    const err = (await unwrap(api.POST('/api/v1/monitors', { body })).catch((e: unknown) => e)) as ApiError
    expect(err).toBeInstanceOf(ApiError)
    expect(err.status).toBe(403)
    expect(err.code).toBe('reauthentication-cancelled')
  })

  it('returns the original csrf-failed response when refreshSession() rejects', async () => {
    hooks.refreshSession.mockRejectedValue(new Error('offline'))
    let n = 0
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', () => {
        n++
        return problem(403, 'csrf-failed')
      }),
    )
    const err = (await unwrap(api.POST('/api/v1/monitors', { body })).catch((e: unknown) => e)) as ApiError
    expect(err.code).toBe('csrf-failed')
    expect(n).toBe(1)
  })

  it('a second csrf-failed is surfaced, not retried', async () => {
    let n = 0
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', () => {
        n++
        return problem(403, 'csrf-failed')
      }),
    )
    const err = (await unwrap(api.POST('/api/v1/monitors', { body })).catch((e: unknown) => e)) as ApiError
    expect(err.code).toBe('csrf-failed')
    expect(hooks.refreshSession).toHaveBeenCalledTimes(1)
    expect(n).toBe(2)
  })

  it('adds Idempotency-Key to POST/PUT/PATCH/DELETE but not GET', async () => {
    const keys: Record<string, string | null> = {}
    server.use(
      http.all('http://localhost:3000/api/*', ({ request }) => {
        keys[request.method] = request.headers.get('idempotency-key')
        return HttpResponse.json({})
      }),
    )
    await api.POST('/api/v1/auth/logout')
    await api.PUT('/api/v1/monitors/{id}', { ...id, body })
    await api.PATCH('/api/v1/users/{id}', { ...id, body })
    await api.DELETE('/api/v1/users/{id}', id)
    await api.GET('/api/v1/system')
    expect(keys.GET).toBeNull()
    for (const m of ['POST', 'PUT', 'PATCH', 'DELETE']) expect(keys[m]).toBeTruthy()
  })

  it('does not retry write-outcome-unknown without an Idempotency-Key', async () => {
    let n = 0
    server.use(
      http.get('http://localhost:3000/api/v1/system', () => {
        n++
        return problem(503, 'write-outcome-unknown', {}, { 'Retry-After': '0' })
      }),
    )
    const err = (await unwrap(api.GET('/api/v1/system')).catch((e: unknown) => e)) as ApiError
    expect(err.code).toBe('write-outcome-unknown')
    expect(n).toBe(1)
  })

  it('uses the default 1 s delay when Retry-After is missing, and caps at 10 s', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout'] })
    try {
      for (const [header, expectedMs] of [[undefined, 1000], ['999', 10000]] as const) {
        let n = 0
        server.use(
          http.post('http://localhost:3000/api/v1/monitors', () => {
            n++
            return n === 1
              ? problem(503, 'write-outcome-unknown', {}, header ? { 'Retry-After': header } : {})
              : HttpResponse.json({}, { status: 201 })
          }),
        )
        const spy = vi.spyOn(globalThis, 'setTimeout')
        const p = api.POST('/api/v1/monitors', { body })
        while (!spy.mock.calls.some((c) => c[1] === expectedMs)) await macrotask()
        spy.mockRestore()
        expect(n).toBe(1)
        await vi.advanceTimersByTimeAsync(expectedMs - 1)
        expect(n).toBe(1)
        await vi.advanceTimersByTimeAsync(1)
        expect((await p).response.status).toBe(201)
        expect(n).toBe(2)
      }
    } finally {
      vi.useRealTimers()
    }
  })

  it('debounces 401s trailing: a 3 s burst yields one onUnauthenticated', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    try {
      server.use(http.get('http://localhost:3000/api/v1/system', () => problem(401, 'unauthorized')))
      for (let i = 0; i < 4; i++) {
        await api.GET('/api/v1/system')
        vi.advanceTimersByTime(1000)
      }
      expect(hooks.onUnauthenticated).toHaveBeenCalledTimes(1)
      vi.advanceTimersByTime(2500)
      await api.GET('/api/v1/system')
      expect(hooks.onUnauthenticated).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('configureApi does not reset the 401 debounce', async () => {
    server.use(http.get('http://localhost:3000/api/v1/system', () => problem(401, 'unauthorized')))
    await api.GET('/api/v1/system')
    configureApi(hooks)
    await api.GET('/api/v1/system')
    expect(hooks.onUnauthenticated).toHaveBeenCalledTimes(1)
  })

  it('exposes resource_id as resourceId', async () => {
    server.use(
      http.post('http://localhost:3000/api/v1/monitors', () =>
        problem(503, 'other', { resource_id: 'mon_1' }),
      ),
    )
    const err = (await unwrap(api.POST('/api/v1/monitors', { body })).catch((e: unknown) => e)) as ApiError
    expect(err.resourceId).toBe('mon_1')
  })
})
