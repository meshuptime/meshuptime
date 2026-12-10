import { QueryClientProvider } from '@tanstack/react-query'
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from '@tanstack/react-router'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, apiFetch, resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { createQueryClient } from '@/router'
import { server } from '../../test/msw'
import { ReauthProvider } from './reauth'

const wa = vi.hoisted(() => ({
  startAuthentication: vi.fn(),
  startRegistration: vi.fn(),
  browserSupportsWebAuthnAutofill: vi.fn(),
  cancelCeremony: vi.fn(),
}))
vi.mock('@simplewebauthn/browser', () => ({
  startAuthentication: wa.startAuthentication,
  startRegistration: wa.startRegistration,
  browserSupportsWebAuthnAutofill: wa.browserSupportsWebAuthnAutofill,
  WebAuthnAbortService: { cancelCeremony: wa.cancelCeremony },
}))

const problem = (status: number, code: string) =>
  HttpResponse.json({ code, title: code, status }, { status, headers: { 'content-type': 'application/problem+json' } })

function mount(url = '/thing') {
  const qc = createQueryClient()
  const root = createRootRoute({
    component: () => (
      <ReauthProvider>
        <Outlet />
      </ReauthProvider>
    ),
  })
  const thing = createRoute({ getParentRoute: () => root, path: '/thing', component: () => <p>thing</p> })
  const login = createRoute({ getParentRoute: () => root, path: '/login', component: () => <p>login</p> })
  const router = createRouter({
    routeTree: root.addChildren([thing, login]),
    history: createMemoryHistory({ initialEntries: [url] }),
  })
  render(
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  )
  return { router, qc }
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  vi.clearAllMocks()
  wa.startAuthentication.mockResolvedValue({ id: 'cred' })
  server.use(
    http.post('/api/v1/auth/passkey/login/start', () =>
      HttpResponse.json({ ceremony_id: 'c1', options: { publicKey: {} } }),
    ),
    http.post('/api/v1/auth/passkey/login/finish', () =>
      HttpResponse.json({ principal: {}, via: 'session', permissions: [], csrf_token: 'fresh' }),
    ),
  )
})

describe('ReauthProvider', () => {
  it('reauthenticate resolves after passkey sign-in and the original call is retried', async () => {
    let calls = 0
    server.use(
      http.post('/api/v1/thing', () => (++calls === 1 ? problem(403, 'reauthentication-required') : HttpResponse.json({ ok: true }))),
    )
    mount()
    const pending = apiFetch('/api/v1/thing', { method: 'POST' })
    expect(await screen.findByText('Confirm with your passkey')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: /use passkey/i }))
    const res = await pending
    expect(res.status).toBe(200)
    expect(calls).toBe(2)
    expect(sessionStore.csrfToken).toBe('fresh')
    await waitFor(() => expect(screen.queryByText('Confirm with your passkey')).not.toBeInTheDocument())
  })

  it('cancel rejects with reauthentication-cancelled', async () => {
    server.use(http.post('/api/v1/thing', () => problem(403, 'reauthentication-required')))
    mount()
    const pending = apiFetch('/api/v1/thing', { method: 'POST' })
    const settled = pending.then(
      () => null,
      (e: unknown) => e,
    )
    await userEvent.click(await screen.findByRole('button', { name: /cancel/i }))
    const err = await settled
    expect(err).toBeInstanceOf(ApiError)
    expect(err).toMatchObject({ code: 'reauthentication-cancelled', status: 403 })
  })

  it('a failed passkey prompt keeps the dialog open with a message', async () => {
    server.use(http.post('/api/v1/thing', () => problem(403, 'reauthentication-required')))
    wa.startAuthentication.mockRejectedValue(new DOMException('no', 'NotAllowedError'))
    mount()
    void apiFetch('/api/v1/thing', { method: 'POST' }).catch(() => {})
    await userEvent.click(await screen.findByRole('button', { name: /use passkey/i }))
    expect(await screen.findByText('Sign-in was cancelled. Try again.')).toBeInTheDocument()
  })

  it('401 navigates to /login with the current path, and clears the session', async () => {
    server.use(http.get('/api/v1/thing', () => problem(401, 'unauthorized')))
    const { router, qc } = mount('/thing')
    qc.setQueryData(['session'], { x: 1 })
    sessionStore.set('old')
    await waitFor(() => expect(router.state.status).toBe('idle'))
    await apiFetch('/api/v1/thing')
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'))
    expect(router.state.location.search).toEqual({ redirect: '/thing' })
    expect(qc.getQueryData(['session'])).toBeUndefined()
    expect(sessionStore.csrfToken).toBeNull()
  })

  it('401 drops every cached query, not just the session', async () => {
    server.use(http.get('/api/v1/thing', () => problem(401, 'unauthorized')))
    const { router, qc } = mount('/thing')
    qc.setQueryData(['users', 'list'], { items: [{ username: 'previous-user-data' }] })
    await waitFor(() => expect(router.state.status).toBe('idle'))
    await apiFetch('/api/v1/thing')
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'))
    expect(qc.getQueryData(['users', 'list'])).toBeUndefined()
  })

  it('csrf-failed refreshes the session query', async () => {
    let csrf = 0
    let sessionGets = 0
    server.use(
      http.post('/api/v1/thing', () => (++csrf === 1 ? problem(403, 'csrf-failed') : HttpResponse.json({}))),
      http.get('/api/v1/auth/session', () => {
        sessionGets++
        return HttpResponse.json({ principal: {}, via: 'session', permissions: [], csrf_token: 'renewed' })
      }),
    )
    mount()
    const res = await apiFetch('/api/v1/thing', { method: 'POST' })
    expect(res.status).toBe(200)
    expect(sessionGets).toBe(1)
    expect(sessionStore.csrfToken).toBe('renewed')
  })
})
