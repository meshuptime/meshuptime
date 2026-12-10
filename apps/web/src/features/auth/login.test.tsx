import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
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

function config(over: { enabled?: boolean; setup_required?: boolean } = {}) {
  server.use(
    http.get('/api/v1/auth/config', () =>
      HttpResponse.json({
        passkeys: { enabled: over.enabled ?? true, rp_id: 'localhost' },
        setup_required: over.setup_required ?? false,
        session_cookie: 'mu_session',
      }),
    ),
  )
}

let starts = 0
function ceremonyHandlers(finish?: () => Response) {
  starts = 0
  server.use(
    http.post('/api/v1/auth/passkey/login/start', () => {
      starts++
      return HttpResponse.json({ ceremony_id: `c${starts}`, options: { publicKey: { challenge: 'x' } } })
    }),
    http.post('/api/v1/auth/passkey/login/finish', () => finish?.() ?? HttpResponse.json(session)),
  )
}

const problem = (status: number, code: string) =>
  HttpResponse.json({ code, title: code, status }, { status, headers: { 'content-type': 'application/problem+json' } })

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  vi.clearAllMocks()
  wa.browserSupportsWebAuthnAutofill.mockResolvedValue(false)
  wa.startAuthentication.mockResolvedValue({ id: 'cred' })
})

describe('login page', () => {
  it('shows the brand tagline', async () => {
    config()
    await renderApp('/login')
    expect(await screen.findByText('Distributed by design.')).toBeInTheDocument()
  })

  it("says so when passkeys aren't configured", async () => {
    config({ enabled: false })
    await renderApp('/login')
    expect(await screen.findByText("Passkeys aren't configured on this node")).toBeInTheDocument()
  })

  it('shows the setup-complete note', async () => {
    config()
    await renderApp('/login?setup=complete')
    expect(await screen.findByText('Setup is already complete. Sign in with your passkey.')).toBeInTheDocument()
  })

  it("hides the setup-complete note when passkeys aren't configured", async () => {
    config({ enabled: false })
    await renderApp('/login?setup=complete')
    expect(await screen.findByText("Passkeys aren't configured on this node")).toBeInTheDocument()
    expect(screen.queryByText(/Setup is already complete/)).toBeNull()
  })

  it('button sign-in posts start→finish and navigates to ?redirect', async () => {
    config()
    ceremonyHandlers()
    const { router } = await renderApp('/login?redirect=%2Fmonitors%3Fq%3D1')
    await userEvent.click(await screen.findByRole('button', { name: /sign in with a passkey/i }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/monitors'))
    expect(router.state.location.search).toEqual({ q: 1 })
    expect(sessionStore.csrfToken).toBe('csrf-1')
    expect(wa.startAuthentication).toHaveBeenCalledWith({
      optionsJSON: { challenge: 'x' },
      useBrowserAutofill: false,
    })
  })

  it('redirect to //evil.example goes to /', async () => {
    config()
    ceremonyHandlers()
    const { router } = await renderApp('/login?redirect=%2F%2Fevil.example')
    await userEvent.click(await screen.findByRole('button', { name: /sign in with a passkey/i }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/'))
    expect(window.location.hostname).not.toBe('evil.example')
  })

  it('ceremony-expired restarts once', async () => {
    config()
    let finishes = 0
    ceremonyHandlers(() => (++finishes === 1 ? problem(400, 'ceremony-expired') : HttpResponse.json(session)))
    const { router } = await renderApp('/login')
    await userEvent.click(await screen.findByRole('button', { name: /sign in with a passkey/i }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/'))
    expect(starts).toBe(2)
  })

  it('NotAllowedError shows the cancelled message and re-enables the button', async () => {
    config()
    ceremonyHandlers()
    wa.startAuthentication.mockRejectedValue(new DOMException('no', 'NotAllowedError'))
    await renderApp('/login')
    const button = await screen.findByRole('button', { name: /sign in with a passkey/i })
    await userEvent.click(button)
    expect(await screen.findByText('Sign-in was cancelled. Try again.')).toBeInTheDocument()
    expect(button).toBeEnabled()
  })

  it('autofill AbortError shows nothing', async () => {
    config()
    ceremonyHandlers()
    wa.browserSupportsWebAuthnAutofill.mockResolvedValue(true)
    wa.startAuthentication.mockRejectedValue(new DOMException('aborted', 'AbortError'))
    await renderApp('/login')
    await waitFor(() => expect(wa.startAuthentication).toHaveBeenCalled())
    expect(wa.startAuthentication.mock.calls[0]![0]).toMatchObject({ useBrowserAutofill: true })
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('has an input with autocomplete="username webauthn"', async () => {
    config()
    await renderApp('/login')
    await screen.findByRole('button', { name: /sign in with a passkey/i })
    expect(document.querySelector('input[autocomplete="username webauthn"]')).not.toBeNull()
  })
})
