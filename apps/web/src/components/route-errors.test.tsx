import { screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { ApiError } from '@/api/errors'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../test/app'
import { mockSession, problem } from '../../test/monitors'
import { server } from '../../test/msw'
import { ProblemNotice } from './problem-notice'
import { render } from '@testing-library/react'

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

describe('route error and not-found pages', () => {
  it('a 502 on first load shows a calm "Can\'t reach the node" with a working retry', async () => {
    let up = false
    server.use(
      http.get('/api/v1/auth/session', () =>
        up
          ? HttpResponse.json({
              principal: { kind: 'user', user: { id: 'u1', display_name: 'ada', role: 'admin', status: 'active', created_at: '2026-01-01T00:00:00Z' } },
              via: 'session',
              permissions: ['nodes:read'],
              csrf_token: 'c1',
            })
          : new HttpResponse(null, { status: 502 }),
      ),
      http.get('/api/v1/nodes', () => HttpResponse.json({ items: [] })),
    )
    await renderApp('/nodes')
    expect(await screen.findByText(/Can't reach the node/)).toBeInTheDocument()
    up = true
    await userEvent.setup().click(screen.getByRole('button', { name: 'Retry now' }))
    expect(await screen.findByText('No nodes registered')).toBeInTheDocument()
  })

  it('an unknown path shows a styled not-found page inside the shell', async () => {
    mockSession(['monitors:read'])
    await renderApp('/nothing-here')
    expect(await screen.findByText('Page not found')).toBeInTheDocument()
  })

  it('the shell heading is never empty on a route the role has no nav item for', async () => {
    mockSession(['monitors:read'])
    server.use(http.get('/api/v1/nodes', () => problem(403, 'forbidden', 'Forbidden', { detail: 'missing nodes:read' })))
    await renderApp('/nodes')
    const h1 = await screen.findByRole('heading', { level: 1 })
    expect(h1.textContent).not.toBe('')
  })
})

describe('ProblemNotice', () => {
  it('shows the Retry-After hint when the server sent one', () => {
    render(<ProblemNotice error={new ApiError({ status: 429, code: 'rate-limited', title: 'Too many requests', retryAfterSeconds: 7 })} />)
    expect(screen.getByText('Try again in 7 s')).toBeInTheDocument()
  })

  it('omits the hint without Retry-After', () => {
    render(<ProblemNotice error={new ApiError({ status: 503, code: 'storage-unavailable', title: 'Local storage unavailable' })} />)
    expect(screen.queryByText(/Try again in/)).toBeNull()
  })
})
