import type { components } from './schema'

type Problem = components['schemas']['Problem']

export interface FieldError {
  field: string
  message: string
}

export class ApiError extends Error {
  readonly status: number
  readonly code: string
  readonly title: string
  readonly detail?: string
  readonly requestId?: string
  readonly resourceId?: string
  readonly fieldErrors: FieldError[]
  /** The values a 409 `slug-taken`/`domain-taken` says another resource holds, by request path. */
  readonly conflicts: { path: string; value: string }[]
  readonly retryAfterSeconds?: number

  constructor(init: {
    status: number
    code: string
    title: string
    detail?: string
    requestId?: string
    resourceId?: string
    fieldErrors?: FieldError[]
    conflicts?: { path: string; value: string }[]
    retryAfterSeconds?: number
  }) {
    super(init.detail ?? init.title)
    this.name = 'ApiError'
    this.status = init.status
    this.code = init.code
    this.title = init.title
    this.detail = init.detail
    this.requestId = init.requestId
    this.resourceId = init.resourceId
    this.fieldErrors = init.fieldErrors ?? []
    this.conflicts = init.conflicts ?? []
    this.retryAfterSeconds = init.retryAfterSeconds
  }
}

export function parseRetryAfter(response: Response): number | undefined {
  const raw = response.headers.get('Retry-After')
  if (raw === null || raw.trim() === '') return undefined
  const n = Number(raw)
  return Number.isFinite(n) && n >= 0 ? n : undefined
}

function isProblem(body: unknown): body is Partial<Problem> & { code: string } {
  return (
    typeof body === 'object' &&
    body !== null &&
    typeof (body as { code?: unknown }).code === 'string'
  )
}

/** The body is untrusted: keep only the entries whose two named members are strings, and never throw. */
function entries<A extends string, B extends string>(v: unknown, a: A, b: B): Record<A | B, string>[] {
  if (!Array.isArray(v)) return []
  return v.filter(
    (x): x is Record<A | B, string> =>
      typeof x === 'object' && x !== null && typeof (x as Record<string, unknown>)[a] === 'string' && typeof (x as Record<string, unknown>)[b] === 'string',
  )
}

export function toApiError(response: Response, body: unknown): ApiError {
  const retryAfterSeconds = parseRetryAfter(response)
  const status = response.status
  if (!isProblem(body)) {
    const unavailable = status === 502 || status === 503 || status === 504
    return new ApiError({
      status,
      code: unavailable ? 'unavailable' : `http-${status}`,
      title: response.statusText || (unavailable ? 'Service unavailable' : `HTTP ${status}`),
      retryAfterSeconds,
    })
  }
  return new ApiError({
    status,
    code: body.code,
    // The body is untrusted: keep only string members (a non-string detail would break callers that split it).
    title: typeof body.title === 'string' ? body.title : response.statusText,
    detail: typeof body.detail === 'string' ? body.detail : undefined,
    requestId: typeof body.request_id === 'string' ? body.request_id : undefined,
    resourceId: typeof body.resource_id === 'string' ? body.resource_id : undefined,
    fieldErrors: entries(body.errors, 'path', 'message').map((e) => ({ field: e.path, message: e.message })),
    conflicts: entries(body.conflicts, 'path', 'value'),
    retryAfterSeconds,
  })
}
