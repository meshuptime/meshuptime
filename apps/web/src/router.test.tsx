import { beforeEach, describe, expect, it, vi } from 'vitest'

const toastError = vi.fn()
vi.mock('sonner', () => ({ toast: { error: (...a: unknown[]) => toastError(...a) } }))

import { http, HttpResponse } from 'msw'
import { api, resetApiForTests, unwrap } from '@/api/client'
import { createQueryClient } from '@/router'
import { server } from '../test/msw'

beforeEach(() => {
  resetApiForTests()
  toastError.mockClear()
})

describe('default mutation error toast', () => {
  it('shows "Try again in 30 s" for rate-limited with Retry-After 30', async () => {
    server.use(
      http.post('/api/v1/auth/logout', () =>
        HttpResponse.json(
          { code: 'rate-limited', title: 'Too many requests', status: 429, request_id: 'req-9' },
          { status: 429, headers: { 'Retry-After': '30', 'content-type': 'application/problem+json' } },
        ),
      ),
    )
    const qc = createQueryClient()
    await qc
      .getMutationCache()
      .build(qc, { mutationFn: () => unwrap(api.POST('/api/v1/auth/logout')) })
      .execute(undefined)
      .catch(() => {})
    expect(toastError).toHaveBeenCalledTimes(1)
    const msg = String(toastError.mock.calls[0]![0])
    expect(msg).toContain('Too many requests')
    expect(msg).toContain('Try again in 30 s')
    expect(msg).toContain('req-9')
  })
})
