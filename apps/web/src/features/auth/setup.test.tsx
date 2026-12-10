import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { configureApi, resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp, session } from '../../../test/app'
import { server } from '../../../test/msw'
import { expectNoSecretInMutations } from '../../../test/secrets'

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

const BOOTSTRAP = 'bootstrap-secret-0123456789abcdefghijklmnop'
const ENROLL = 'mue_enrollment_secret_value'

function config(setup_required: boolean, passkeys = true) {
  server.use(
    http.get('/api/v1/auth/config', () =>
      HttpResponse.json({ passkeys: { enabled: passkeys, rp_id: 'localhost' }, setup_required, session_cookie: 'mu_session' }),
    ),
  )
}

const problem = (
  status: number,
  code: string,
  extra: Record<string, unknown> = {},
  headers: Record<string, string> = {},
) =>
  HttpResponse.json(
    { code, title: code, status, ...extra },
    { status, headers: { 'content-type': 'application/problem+json', ...headers } },
  )

interface Seen {
  auth: string | null
  csrf: string | null
  url: string
  body: unknown
}
let setups: Seen[]
let enrollStarts: unknown[]
function api(setup?: () => Response) {
  setups = []
  enrollStarts = []
  server.use(
    http.post('/api/v1/setup', async ({ request }) => {
      setups.push({
        auth: request.headers.get('authorization'),
        csrf: request.headers.get('x-csrf-token'),
        url: request.url,
        body: await request.json(),
      })
      return (
        setup?.() ??
        HttpResponse.json(
          { user: { id: 'u1', username: 'root' }, enrollment: { token: ENROLL, expires_at: '2030-01-01T00:00:00Z' } },
          { status: 201 },
        )
      )
    }),
    http.post('/api/v1/auth/enrollment/start', async ({ request }) => {
      enrollStarts.push(await request.json())
      return HttpResponse.json({ ceremony_id: 'e1', options: { publicKey: { challenge: 'y' } }, user: {} })
    }),
    http.post('/api/v1/auth/enrollment/finish', () => HttpResponse.json(session, { status: 201 })),
  )
}

async function fill(token = BOOTSTRAP, username = 'root') {
  await userEvent.type(await screen.findByLabelText('Bootstrap token'), token)
  await userEvent.type(screen.getByLabelText('Username'), username)
}
const submit = () => userEvent.click(screen.getByRole('button', { name: /create administrator|try again/i }))

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  vi.clearAllMocks()
  wa.browserSupportsWebAuthnAutofill.mockResolvedValue(false)
  wa.startRegistration.mockResolvedValue({ id: 'new' })
  vi.spyOn(toast, 'error').mockImplementation(() => '')
})

describe('setup redirects', () => {
  it('/login goes to /setup when setup is required, with no First run alert', async () => {
    config(true)
    const { router } = await renderApp('/login')
    await waitFor(() => expect(router.state.location.pathname).toBe('/setup'))
    expect(screen.queryByText('First run')).not.toBeInTheDocument()
    expect(screen.queryByText(/create-admin/)).not.toBeInTheDocument()
  })

  it('/setup goes to /login when setup is not required', async () => {
    config(false)
    const { router } = await renderApp('/setup')
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'))
  })

  it('/login stays on /login and shows no First run alert when setup is done', async () => {
    config(false)
    const { router } = await renderApp('/login')
    expect(await screen.findByRole('button', { name: /sign in with a passkey/i })).toBeInTheDocument()
    expect(router.state.location.pathname).toBe('/login')
    expect(screen.queryByText('First run')).not.toBeInTheDocument()
  })
})

describe('setup flow', () => {
  it('posts with the Bearer header and body, enrolls with the in-memory token, lands on /', async () => {
    config(true)
    api()
    const { router, qc } = await renderApp('/setup')
    await fill()
    await userEvent.type(screen.getByLabelText(/display name/i), 'Root Admin')
    await submit()
    await waitFor(() => expect(router.state.location.pathname).toBe('/'))
    expect(setups).toHaveLength(1)
    expect(setups[0]!.auth).toBe(`Bearer ${BOOTSTRAP}`)
    expect(setups[0]!.csrf).toBeNull()
    expect(setups[0]!.body).toEqual({ username: 'root', display_name: 'Root Admin' })
    expect(setups[0]!.url).not.toContain(BOOTSTRAP)
    expect(enrollStarts).toEqual([{ token: ENROLL }])
    expect(sessionStore.csrfToken).toBe('csrf-1')
    expectNoSecretInMutations(qc, BOOTSTRAP)
    expectNoSecretInMutations(qc, ENROLL)
    const cached = JSON.stringify(qc.getQueryCache().getAll().map((q) => q.state.data))
    expect(cached).not.toContain(BOOTSTRAP)
    expect(cached).not.toContain(ENROLL)
    expect(router.state.location.href).not.toContain(ENROLL)
    expect(qc.getMutationCache().getAll()).toHaveLength(0)
  })

  it('omits an empty display name and can show the bootstrap token', async () => {
    config(true)
    api()
    await renderApp('/setup')
    await fill()
    const input = screen.getByLabelText('Bootstrap token')
    expect(input).toHaveAttribute('type', 'password')
    await userEvent.click(screen.getByRole('button', { name: /show bootstrap token/i }))
    expect(input).toHaveAttribute('type', 'text')
    await submit()
    await waitFor(() => expect(setups).toHaveLength(1))
    expect(setups[0]!.body).toEqual({ username: 'root' })
  })

  it('explains where the bootstrap token comes from', async () => {
    config(true)
    await renderApp('/setup')
    expect(await screen.findByText(/bootstrap_token_file/)).toBeInTheDocument()
    expect(screen.getByText(/bootstrap token generated/)).toBeInTheDocument()
  })

  it('after a failed ceremony keeps the form and Try again re-calls /setup with the same username', async () => {
    config(true)
    api()
    wa.startRegistration.mockRejectedValueOnce(Object.assign(new Error('x'), { name: 'NotAllowedError' }))
    const { router } = await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/passkey setup was cancelled/i)).toBeInTheDocument()
    expect(screen.getByLabelText('Bootstrap token')).toHaveValue(BOOTSTRAP)
    expect(screen.getByLabelText('Username')).toHaveValue('root')
    await userEvent.click(screen.getByRole('button', { name: /try again/i }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/'))
    expect(setups).toHaveLength(2)
    expect(setups[1]!.body).toEqual({ username: 'root' })
    expect(setups[1]!.auth).toBe(`Bearer ${BOOTSTRAP}`)
    expect(enrollStarts).toHaveLength(2)
  })
})

describe('setup hardening', () => {
  it('shows no global toast for bootstrap-invalid (production mutation defaults)', async () => {
    config(true)
    api(() => problem(401, 'bootstrap-invalid'))
    const { qc } = await renderApp('/setup')
    expect(qc.getDefaultOptions().mutations?.onError).toBeTypeOf('function')
    await fill()
    await submit()
    await waitFor(() => expect(screen.getByLabelText('Bootstrap token')).toHaveAttribute('aria-invalid', 'true'))
    expect(toast.error).not.toHaveBeenCalled()
    expect(qc.getMutationCache().getAll()).toHaveLength(0)
  })

  it('shows no toast on a cancelled ceremony and keeps no mutation after the failed attempt', async () => {
    config(true)
    api()
    wa.startRegistration.mockRejectedValueOnce(Object.assign(new Error('x'), { name: 'NotAllowedError' }))
    const { qc } = await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/passkey setup was cancelled/i)).toBeInTheDocument()
    expect(toast.error).not.toHaveBeenCalled()
    expect(qc.getMutationCache().getAll()).toHaveLength(0)
    expectNoSecretInMutations(qc, BOOTSTRAP)
  })

  it('locks the username once /setup returned 201, so Try again cannot create a second admin', async () => {
    config(true)
    api()
    wa.startRegistration.mockRejectedValueOnce(Object.assign(new Error('x'), { name: 'NotAllowedError' }))
    await renderApp('/setup')
    await fill()
    expect(screen.getByLabelText('Username')).not.toHaveAttribute('readonly')
    await submit()
    await screen.findByText(/passkey setup was cancelled/i)
    expect(screen.getByLabelText('Username')).toHaveAttribute('readonly')
    await userEvent.type(screen.getByLabelText('Username'), 'other')
    expect(screen.getByLabelText('Username')).toHaveValue('root')
  })

  it('does not flash /login when an auth/config refetch lands before the enrollment finishes', async () => {
    config(true)
    api()
    let release: () => void = () => {}
    const gate = new Promise<void>((r) => (release = r))
    server.use(
      http.post('/api/v1/auth/enrollment/finish', async () => {
        await gate
        return HttpResponse.json(session, { status: 201 })
      }),
    )
    const { router, qc } = await renderApp('/setup')
    await fill()
    await submit()
    await waitFor(() => expect(enrollStarts).toHaveLength(1))
    config(false)
    await qc.refetchQueries({ queryKey: ['auth-config'] })
    await new Promise((r) => setTimeout(r, 30))
    expect(router.state.location.pathname).toBe('/setup')
    release()
    await waitFor(() => expect(router.state.location.pathname).toBe('/'))
  })

  it('keeps password managers off the token and username fields', async () => {
    config(true)
    await renderApp('/setup')
    const token = await screen.findByLabelText('Bootstrap token')
    expect(token).toHaveAttribute('autocomplete', 'one-time-code')
    expect(token).toHaveAttribute('data-1p-ignore')
    expect(token).toHaveAttribute('data-lpignore', 'true')
    expect(screen.getByLabelText('Username')).toHaveAttribute('autocomplete', 'off')
  })

  it('shows a skeleton while the config loads', async () => {
    server.use(
      http.get('/api/v1/auth/config', async () => {
        await new Promise((r) => setTimeout(r, 100))
        return HttpResponse.json({ passkeys: { enabled: true, rp_id: 'l' }, setup_required: true, session_cookie: 'x' })
      }),
    )
    const { container } = await renderApp('/setup')
    expect(container.querySelector('[data-slot="skeleton"]')).not.toBeNull()
    expect(await screen.findByLabelText('Bootstrap token')).toBeInTheDocument()
  })

  it('says passkeys are not configured and disables submit', async () => {
    config(true, false)
    api()
    await renderApp('/setup')
    expect(await screen.findByText(/passkeys aren't configured/i)).toBeInTheDocument()
    await fill()
    expect(screen.getByRole('button', { name: /create administrator/i })).toBeDisabled()
    expect(setups).toHaveLength(0)
  })

  it('uses setup-specific wording when the enrollment link is invalid at the ceremony', async () => {
    config(true)
    api()
    server.use(http.post('/api/v1/auth/enrollment/start', () => problem(400, 'enrollment-invalid')))
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/enrollment link expired before it was used/i)).toBeInTheDocument()
    expect(screen.queryByText(/ask an administrator/i)).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument()
  })

  it('a 429 during the ceremony gets the calm Retry-After notice', async () => {
    config(true)
    api()
    server.use(http.post('/api/v1/auth/enrollment/start', () => problem(429, 'rate-limited', {}, { 'Retry-After': '7' })))
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/too many attempts/i)).toBeInTheDocument()
    expect(screen.getByText(/7 seconds/)).toBeInTheDocument()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it('a 503 during the ceremony says the node is unavailable and offers Try again', async () => {
    config(true)
    api()
    server.use(http.post('/api/v1/auth/enrollment/start', () => problem(503, 'unavailable')))
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/node is unavailable/i)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument()
  })
})

describe('setup round 2', () => {
  const failConfig = () =>
    server.use(http.get('/api/v1/auth/config', () => problem(503, 'unavailable')))

  it('a failed background auth/config refetch keeps the filled form', async () => {
    config(true)
    const { qc } = await renderApp('/setup')
    await fill()
    failConfig()
    await qc.refetchQueries({ queryKey: ['auth-config'] })
    await new Promise((r) => setTimeout(r, 30))
    expect(qc.getQueryState(['auth-config'])?.status).toBe('error')
    expect(screen.getByLabelText('Bootstrap token')).toHaveValue(BOOTSTRAP)
    expect(screen.getByLabelText('Username')).toHaveValue('root')
    expect(screen.queryByText(/couldn't reach the node/i)).not.toBeInTheDocument()
  })

  it('a failed refetch after a ceremony failure keeps the notice and Try again', async () => {
    config(true)
    api()
    wa.startRegistration.mockRejectedValueOnce(Object.assign(new Error('x'), { name: 'NotAllowedError' }))
    const { qc } = await renderApp('/setup')
    await fill()
    await submit()
    await screen.findByText(/passkey setup was cancelled/i)
    failConfig()
    await qc.refetchQueries({ queryKey: ['auth-config'] })
    await new Promise((r) => setTimeout(r, 30))
    expect(screen.getByText(/passkey setup was cancelled/i)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument()
  })

  it('still shows the unreachable notice when the first config load fails', async () => {
    failConfig()
    await renderApp('/setup')
    expect(await screen.findByText(/couldn't reach the node/i)).toBeInTheDocument()
  })

  it('a ceremony-stage 503 passkeys-not-configured is not worded as an outage', async () => {
    config(true)
    api()
    server.use(http.post('/api/v1/auth/enrollment/start', () => problem(503, 'passkeys-not-configured')))
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/passkeys aren't configured/i)).toBeInTheDocument()
    expect(screen.queryByText(/node is unavailable/i)).not.toBeInTheDocument()
  })

  it('bootstrap-invalid on retry after a created admin goes to /login with the calm note', async () => {
    config(true)
    api()
    wa.startRegistration.mockRejectedValueOnce(Object.assign(new Error('x'), { name: 'NotAllowedError' }))
    const { router } = await renderApp('/setup')
    await fill()
    await submit()
    await screen.findByText(/passkey setup was cancelled/i)
    // The finish had committed: setup is closed and the bootstrap token revoked.
    config(false)
    server.use(http.post('/api/v1/setup', () => problem(401, 'bootstrap-invalid')))
    await userEvent.click(screen.getByRole('button', { name: /try again/i }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'))
    expect(await screen.findByText(/setup is already complete/i)).toBeInTheDocument()
  })

  it('leaves the username editable after a first-attempt username-taken and after a 422', async () => {
    config(true)
    api(() => problem(409, 'username-taken'))
    await renderApp('/setup')
    await fill()
    await submit()
    await waitFor(() => expect(screen.getByLabelText('Username')).toHaveAttribute('aria-invalid', 'true'))
    expect(screen.getByLabelText('Username')).not.toHaveAttribute('readonly')
    server.use(
      http.post('/api/v1/setup', () =>
        problem(422, 'validation-failed', { errors: [{ path: 'username', message: 'bad name' }] }),
      ),
    )
    await submit()
    expect(await screen.findByText('bad name')).toBeInTheDocument()
    expect(screen.getByLabelText('Username')).not.toHaveAttribute('readonly')
  })
})

describe('setup errors', () => {
  it('bootstrap-invalid shows on the token field and does not sign out or redirect', async () => {
    config(true)
    api(() => problem(401, 'bootstrap-invalid'))
    const onUnauthenticated = vi.fn()
    const { router } = await renderApp('/setup')
    configureApi({ onUnauthenticated, reauthenticate: async () => {}, refreshSession: async () => {} })
    await fill()
    await submit()
    const field = await screen.findByLabelText('Bootstrap token')
    await waitFor(() => expect(field).toHaveAttribute('aria-invalid', 'true'))
    expect(screen.getByText(/wrong|invalid|revoked/i)).toBeInTheDocument()
    expect(onUnauthenticated).not.toHaveBeenCalled()
    expect(router.state.location.pathname).toBe('/setup')
    expect(wa.startRegistration).not.toHaveBeenCalled()
  })

  it('a 401 with the generic code on /setup still does not trigger the global sign-out', async () => {
    config(true)
    api(() => problem(401, 'unauthorized'))
    const onUnauthenticated = vi.fn()
    await renderApp('/setup')
    configureApi({ onUnauthenticated, reauthenticate: async () => {}, refreshSession: async () => {} })
    await fill()
    await submit()
    await waitFor(() => expect(screen.getByLabelText('Bootstrap token')).toHaveAttribute('aria-invalid', 'true'))
    expect(onUnauthenticated).not.toHaveBeenCalled()
  })

  it('username-taken shows on the username field', async () => {
    config(true)
    api(() => problem(409, 'username-taken'))
    await renderApp('/setup')
    await fill()
    await submit()
    await waitFor(() => expect(screen.getByLabelText('Username')).toHaveAttribute('aria-invalid', 'true'))
    expect(screen.getByText(/already taken|taken/i)).toBeInTheDocument()
    expect(screen.getByLabelText('Bootstrap token')).not.toHaveAttribute('aria-invalid', 'true')
  })

  it('setup-complete goes to /login with a calm note', async () => {
    config(true)
    api(() => {
      config(false) // another browser finished: the node now reports setup closed
      return problem(409, 'setup-complete')
    })
    const { router } = await renderApp('/setup')
    await fill()
    await submit()
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'))
    expect(await screen.findByText(/setup is already complete/i)).toBeInTheDocument()
    // The stale cached config (setup_required: true) must not bounce /login back to /setup.
    await new Promise((r) => setTimeout(r, 50))
    expect(router.state.location.pathname).toBe('/login')
  })

  it('422 field errors land on their fields', async () => {
    config(true)
    api(() =>
      problem(422, 'validation-failed', {
        errors: [
          { path: 'username', message: 'must be 3-64 characters' },
          { path: 'display_name', message: 'too long' },
        ],
      }),
    )
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText('must be 3-64 characters')).toBeInTheDocument()
    expect(screen.getByText('too long')).toBeInTheDocument()
    expect(screen.getByLabelText('Username')).toHaveAttribute('aria-invalid', 'true')
  })

  it('429 is a calm notice with the Retry-After seconds', async () => {
    config(true)
    api(() => problem(429, 'rate-limited', {}, { 'Retry-After': '42' }))
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/too many attempts/i)).toBeInTheDocument()
    expect(screen.getByText(/42 seconds/)).toBeInTheDocument()
  })

  it('403 shows a notice', async () => {
    config(true)
    api(() => problem(403, 'forbidden'))
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/wasn't accepted/i)).toBeInTheDocument()
  })

  it('503 shows an unavailable notice', async () => {
    config(true)
    api(() => problem(503, 'unavailable'))
    await renderApp('/setup')
    await fill()
    await submit()
    expect(await screen.findByText(/node is unavailable/i)).toBeInTheDocument()
  })
})
