import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { server } from '../../test/msw'
import { can } from './session'
import { enrollWithToken, passkeyErrorMessage, registerPasskey, signInWithPasskey } from './webauthn'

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

const sess = {
  principal: { kind: 'user' },
  via: 'session',
  permissions: ['monitors:read'],
  csrf_token: 'tok',
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  vi.clearAllMocks()
})

describe('signInWithPasskey', () => {
  it('runs start, ceremony, finish and stores the csrf token', async () => {
    let finishBody: unknown
    server.use(
      http.post('/api/v1/auth/passkey/login/start', () =>
        HttpResponse.json({ ceremony_id: 'c1', options: { publicKey: { challenge: 'x' } } }),
      ),
      http.post('/api/v1/auth/passkey/login/finish', async ({ request }) => {
        finishBody = await request.json()
        return HttpResponse.json(sess)
      }),
    )
    wa.startAuthentication.mockResolvedValue({ id: 'cred' })
    const s = await signInWithPasskey({ autofill: true })
    expect(wa.startAuthentication).toHaveBeenCalledWith({
      optionsJSON: { challenge: 'x' },
      useBrowserAutofill: true,
    })
    expect(finishBody).toEqual({ ceremony_id: 'c1', credential: { id: 'cred' } })
    expect(s.csrf_token).toBe('tok')
    expect(sessionStore.csrfToken).toBe('tok')
  })

  it('restarts once on ceremony-expired, then gives up', async () => {
    let starts = 0
    server.use(
      http.post('/api/v1/auth/passkey/login/start', () => {
        starts++
        return HttpResponse.json({ ceremony_id: `c${starts}`, options: { publicKey: {} } })
      }),
      http.post('/api/v1/auth/passkey/login/finish', () =>
        HttpResponse.json(
          { code: 'ceremony-expired', title: 'Expired', status: 400 },
          { status: 400, headers: { 'content-type': 'application/problem+json' } },
        ),
      ),
    )
    wa.startAuthentication.mockResolvedValue({})
    await expect(signInWithPasskey({ autofill: false })).rejects.toMatchObject({ code: 'ceremony-expired' })
    expect(starts).toBe(2)
  })

  it('cancels the browser ceremony when the signal aborts', async () => {
    server.use(
      http.post('/api/v1/auth/passkey/login/start', () =>
        HttpResponse.json({ ceremony_id: 'c1', options: { publicKey: {} } }),
      ),
    )
    const ac = new AbortController()
    wa.startAuthentication.mockImplementation(() => {
      ac.abort()
      return Promise.reject(new DOMException('x', 'AbortError'))
    })
    await expect(signInWithPasskey({ autofill: true, signal: ac.signal })).rejects.toMatchObject({
      name: 'AbortError',
    })
    expect(wa.cancelCeremony).toHaveBeenCalled()
  })
})

describe('enrollWithToken', () => {
  it('posts token, registers, then finishes with the passkey name', async () => {
    let startBody: unknown
    let finishBody: unknown
    server.use(
      http.post('/api/v1/auth/enrollment/start', async ({ request }) => {
        startBody = await request.json()
        return HttpResponse.json({ ceremony_id: 'e1', options: { publicKey: { challenge: 'y' } }, user: {} })
      }),
      http.post('/api/v1/auth/enrollment/finish', async ({ request }) => {
        finishBody = await request.json()
        return HttpResponse.json(sess, { status: 201 })
      }),
    )
    wa.startRegistration.mockResolvedValue({ id: 'new' })
    await enrollWithToken('mue_abc', 'Laptop')
    expect(startBody).toEqual({ token: 'mue_abc' })
    expect(wa.startRegistration).toHaveBeenCalledWith({ optionsJSON: { challenge: 'y' } })
    expect(finishBody).toEqual({ ceremony_id: 'e1', credential: { id: 'new' }, passkey_name: 'Laptop' })
    expect(sessionStore.csrfToken).toBe('tok')
  })
})

describe('registerPasskey', () => {
  it('uses the account endpoints with a name', async () => {
    let finishBody: unknown
    server.use(
      http.post('/api/v1/account/passkeys/register/start', () =>
        HttpResponse.json({ ceremony_id: 'r1', options: { publicKey: { challenge: 'z' } } }),
      ),
      http.post('/api/v1/account/passkeys/register/finish', async ({ request }) => {
        finishBody = await request.json()
        return HttpResponse.json({}, { status: 201 })
      }),
    )
    wa.startRegistration.mockResolvedValue({ id: 'k' })
    await registerPasskey('Phone')
    expect(finishBody).toEqual({ ceremony_id: 'r1', credential: { id: 'k' }, name: 'Phone' })
  })
})

describe('passkeyErrorMessage', () => {
  it('maps errors to messages', () => {
    expect(passkeyErrorMessage(new DOMException('x', 'AbortError'))).toBeNull()
    expect(passkeyErrorMessage(new DOMException('x', 'NotAllowedError'))).toBe(
      'Sign-in was cancelled. Try again.',
    )
    expect(
      passkeyErrorMessage(new ApiError({ status: 400, code: 'enrollment-invalid', title: 't' })),
    ).toBe('This link is invalid or has expired. Ask an administrator for a new one.')
    expect(passkeyErrorMessage(new Error('boom'))).toBe('Something went wrong. Try again.')
  })
})

describe('can', () => {
  it('checks permissions', () => {
    expect(can(sess as never, 'monitors:read')).toBe(true)
    expect(can(sess as never, 'users:write')).toBe(false)
  })
})
