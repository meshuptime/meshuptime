import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { QueryClientProvider } from '@tanstack/react-query'
import { createBrowserHistory, RouterProvider } from '@tanstack/react-router'
import { render } from '@testing-library/react'
import { createAppRouter, createQueryClient } from '@/router'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { clearEnrollmentToken } from '@/auth/enroll-token'
import { renderApp, session } from '../../../test/app'
import { server } from '../../../test/msw'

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

let startBodies: unknown[]
function handlers(start?: () => Response) {
  startBodies = []
  server.use(
    http.post('/api/v1/auth/enrollment/start', async ({ request }) => {
      startBodies.push(await request.json())
      return (
        start?.() ??
        HttpResponse.json({ ceremony_id: 'e1', options: { publicKey: { challenge: 'y' } }, user: {} })
      )
    }),
    http.post('/api/v1/auth/enrollment/finish', () => HttpResponse.json(session, { status: 201 })),
  )
}

beforeEach(() => {
  clearEnrollmentToken()
  resetApiForTests()
  sessionStore.set(null)
  vi.clearAllMocks()
  wa.startRegistration.mockResolvedValue({ id: 'new' })
})
afterEach(() => {
  window.history.replaceState(null, '', '/')
  vi.restoreAllMocks()
})

describe('enroll page copy', () => {
  it('cancelling the registration prompt says passkey setup was cancelled', async () => {
    handlers()
    wa.startRegistration.mockRejectedValue(new DOMException('no', 'NotAllowedError'))
    await renderApp('/enroll')
    await userEvent.type(await screen.findByLabelText(/enrollment token/i), 'mue_x')
    await userEvent.click(screen.getByRole('button', { name: /create passkey/i }))
    expect(await screen.findByText('Passkey setup was cancelled. Try again.')).toBeInTheDocument()
  })

  it('InvalidStateError says this device already has a passkey', async () => {
    handlers()
    wa.startRegistration.mockRejectedValue(new DOMException('dup', 'InvalidStateError'))
    await renderApp('/enroll')
    await userEvent.type(await screen.findByLabelText(/enrollment token/i), 'mue_x')
    await userEvent.click(screen.getByRole('button', { name: /create passkey/i }))
    expect(await screen.findByText('This device already has a passkey for this account.')).toBeInTheDocument()
  })
})

describe('enroll page', () => {
  it('reads token from location.hash, then clears the hash with history.replaceState', async () => {
    handlers()
    window.history.replaceState(null, '', '/enroll#token=mue_secret')
    const spy = vi.spyOn(window.history, 'replaceState')
    await renderApp('/enroll')
    expect(spy).toHaveBeenCalledWith(null, '', '/enroll')
    expect(window.location.hash).toBe('')
    expect(startBodies).toEqual([]) // nothing sent before the user continues
    expect(screen.queryByLabelText(/enrollment token/i)).not.toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: /create passkey/i }))
    await waitFor(() => expect(startBodies).toEqual([{ token: 'mue_secret' }]))
  })

  it('without a hash shows a paste box', async () => {
    handlers()
    await renderApp('/enroll')
    const box = await screen.findByLabelText(/enrollment token/i)
    await userEvent.type(box, 'mue_pasted')
    await userEvent.click(screen.getByRole('button', { name: /create passkey/i }))
    await waitFor(() => expect(startBodies).toEqual([{ token: 'mue_pasted' }]))
  })

  it('enrollment-invalid shows the ask-an-administrator message', async () => {
    handlers(() => problem(400, 'enrollment-invalid'))
    await renderApp('/enroll')
    await userEvent.type(await screen.findByLabelText(/enrollment token/i), 'mue_bad')
    await userEvent.click(screen.getByRole('button', { name: /create passkey/i }))
    expect(
      await screen.findByText('This link is invalid or has expired. Ask an administrator for a new one.'),
    ).toBeInTheDocument()
  })

  it('success navigates to /', async () => {
    handlers()
    window.history.replaceState(null, '', '/enroll#token=mue_ok')
    const { router } = await renderApp('/enroll')
    await userEvent.click(screen.getByRole('button', { name: /create passkey/i }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/'))
    expect(sessionStore.csrfToken).toBe('csrf-1')
  })
})

describe('enroll page with real browser history', () => {
  it('keeps the token after the hash is cleared and the router reloads', async () => {
    handlers()
    window.history.replaceState(null, '', '/enroll#token=mue_secret')
    const qc = createQueryClient()
    const router = createAppRouter(qc, createBrowserHistory()) // no pre-load, like production
    render(
      <QueryClientProvider client={qc}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    )
    const button = await screen.findByRole('button', { name: /create passkey/i })
    await waitFor(() => expect(window.location.hash).toBe(''))
    expect(screen.queryByLabelText(/enrollment token/i)).not.toBeInTheDocument()
    expect(button).toBeEnabled()
    await userEvent.click(button)
    await waitFor(() => expect(startBodies).toEqual([{ token: 'mue_secret' }]))
    expect(window.history.state?.__TSR_key).toBeDefined()
  })
})
