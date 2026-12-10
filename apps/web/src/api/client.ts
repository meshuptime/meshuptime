import createClient, { type Middleware } from 'openapi-fetch'
import { ApiError, parseRetryAfter, toApiError } from './errors'
import { nodeStore } from './node-store'
import type { paths } from './schema'
import { sessionStore } from './session-store'

export interface ApiHooks {
  onUnauthenticated(): void
  reauthenticate(): Promise<void>
  refreshSession(): Promise<void>
}

const noopHooks: ApiHooks = {
  onUnauthenticated() {},
  async reauthenticate() {},
  async refreshSession() {},
}

let hooks: ApiHooks = noopHooks

export function configureApi(next: ApiHooks): void {
  hooks = next
}

/** Test-only: restores default hooks and clears debounce and single-flight state. */
export function resetApiForTests(): void {
  hooks = noopHooks
  lastUnauthenticatedAt = -Infinity
  reauthInFlight = null
  refreshInFlight = null
}

const UNSAFE_METHODS = new Set(['POST', 'PUT', 'PATCH', 'DELETE'])
const BURST_MS = 2000
const DEFAULT_RETRY_AFTER_SECONDS = 1
const MAX_RETRY_AFTER_SECONDS = 10
let lastUnauthenticatedAt = -Infinity
let reauthInFlight: Promise<void> | null = null
let refreshInFlight: Promise<void> | null = null

/** Concurrent callers share one in-flight run (WebAuthn allows one pending ceremony). */
function singleFlight(slot: 'reauth' | 'refresh', run: () => Promise<void>): Promise<void> {
  const current = slot === 'reauth' ? reauthInFlight : refreshInFlight
  if (current) return current
  const p = run().finally(() => {
    if (slot === 'reauth') reauthInFlight = null
    else refreshInFlight = null
  })
  if (slot === 'reauth') reauthInFlight = p
  else refreshInFlight = p
  return p
}

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))

async function problemCode(response: Response): Promise<string | undefined> {
  try {
    const body: unknown = await response.clone().json()
    const code = (body as { code?: unknown } | null)?.code
    return typeof code === 'string' ? code : undefined
  } catch {
    return undefined
  }
}

/** Trailing debounce: every 401 refreshes the timestamp, so a long burst notifies once. */
function notifyUnauthenticated(): void {
  const now = Date.now()
  const quiet = now - lastUnauthenticatedAt >= BURST_MS
  lastUnauthenticatedAt = now
  if (quiet) hooks.onUnauthenticated()
}

export async function apiFetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
  // Keep an unsent original so every attempt can resend the body.
  const original = new Request(input, init)
  const unsafe = UNSAFE_METHODS.has(original.method)
  const path = new URL(original.url).pathname
  let csrfRetried = false
  let reauthRetried = false
  let unknownRetried = false

  for (;;) {
    const attempt = original.clone()
    if (unsafe && sessionStore.csrfToken) {
      attempt.headers.set('X-CSRF-Token', sessionStore.csrfToken)
    }
    const response = await fetch(attempt)

    const node = response.headers.get('X-Meshuptime-Node')
    if (node) nodeStore.set(node)

    if (response.ok) return response
    const { status } = response
    if (status !== 401 && status !== 403 && status !== 503) return response
    const code = await problemCode(response)

    if (status === 403 && code === 'csrf-failed' && !csrfRetried) {
      csrfRetried = true
      try {
        await singleFlight('refresh', () => hooks.refreshSession())
      } catch {
        return response
      }
      continue
    }
    if (status === 403 && code === 'reauthentication-required' && !reauthRetried) {
      reauthRetried = true
      try {
        await singleFlight('reauth', () => hooks.reauthenticate())
      } catch (e) {
        throw e instanceof ApiError
          ? e
          : new ApiError({
              status: 403,
              code: 'reauthentication-cancelled',
              title: 'Re-authentication was cancelled or failed',
              detail: e instanceof Error ? e.message : undefined,
            })
      }
      continue
    }
    if (
      status === 503 &&
      code === 'write-outcome-unknown' &&
      !unknownRetried &&
      original.headers.has('Idempotency-Key')
    ) {
      unknownRetried = true
      const seconds = Math.min(
        parseRetryAfter(response) ?? DEFAULT_RETRY_AFTER_SECONDS,
        MAX_RETRY_AFTER_SECONDS,
      )
      await sleep(seconds * 1000)
      continue
    }
    // /setup is authenticated by the bootstrap token alone: a 401 there is a wrong token (shown on its field), never a lost session.
    if (status === 401 && code === 'unauthorized' && !path.startsWith('/api/v1/auth/') && path !== '/api/v1/setup') {
      notifyUnauthenticated()
    }
    return response
  }
}

const idempotency: Middleware = {
  onRequest({ request }) {
    if (UNSAFE_METHODS.has(request.method) && !request.headers.has('Idempotency-Key')) {
      request.headers.set('Idempotency-Key', crypto.randomUUID())
    }
    return request
  },
}

export const api = createClient<paths>({ baseUrl: '', fetch: apiFetch })
api.use(idempotency)

export async function unwrap<T>(
  p: Promise<{ data?: T; error?: unknown; response: Response }>,
): Promise<T> {
  const { data, error, response } = await p
  if (!response.ok) throw toApiError(response, error)
  return data as T
}

export { ApiError }
