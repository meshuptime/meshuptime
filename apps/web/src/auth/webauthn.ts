import {
  startAuthentication,
  startRegistration,
  WebAuthnAbortService,
} from '@simplewebauthn/browser'
import { api, ApiError, unwrap } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import type { components } from '@/api/schema'

export type Session = components['schemas']['SessionResponse']

// The generated options type is an opaque object; SimpleWebAuthn validates the real shape.
type Options = Parameters<typeof startAuthentication>[0]['optionsJSON']
type Creation = Parameters<typeof startRegistration>[0]['optionsJSON']
type Json = Record<string, never>

const publicKey = <T>(options: unknown): T => (options as { publicKey: T }).publicKey

function remember(session: Session): Session {
  if (session.csrf_token) sessionStore.set(session.csrf_token)
  return session
}

function abortError(): DOMException {
  return new DOMException('Sign-in was aborted', 'AbortError')
}

async function loginOnce(autofill: boolean, signal?: AbortSignal): Promise<Session> {
  if (signal?.aborted) throw abortError()
  const start = await unwrap(api.POST('/api/v1/auth/passkey/login/start'))
  if (signal?.aborted) throw abortError()
  const credential = await startAuthentication({
    optionsJSON: publicKey<Options>(start.options),
    useBrowserAutofill: autofill,
  })
  if (signal?.aborted) throw abortError()
  const session = await unwrap(
    api.POST('/api/v1/auth/passkey/login/finish', {
      body: { ceremony_id: start.ceremony_id, credential: credential as unknown as Json },
    }),
  )
  return remember(session)
}

/** Passkey sign-in. Restarts once when the server-side ceremony expired. */
export async function signInWithPasskey(opts: {
  autofill: boolean
  signal?: AbortSignal
}): Promise<Session> {
  const { autofill, signal } = opts
  // SimpleWebAuthn has no signal option: cancelling goes through its abort service.
  const cancel = () => WebAuthnAbortService.cancelCeremony()
  signal?.addEventListener('abort', cancel, { once: true })
  try {
    try {
      return await loginOnce(autofill, signal)
    } catch (e) {
      if (e instanceof ApiError && e.code === 'ceremony-expired') return await loginOnce(autofill, signal)
      throw e
    }
  } finally {
    signal?.removeEventListener('abort', cancel)
  }
}

/** First-run enrollment from an administrator-issued token; signs the user in. */
export async function enrollWithToken(token: string, passkeyName: string): Promise<Session> {
  const start = await unwrap(api.POST('/api/v1/auth/enrollment/start', { body: { token } }))
  const credential = await startRegistration({ optionsJSON: publicKey<Creation>(start.options) })
  const session = await unwrap(
    api.POST('/api/v1/auth/enrollment/finish', {
      body: {
        ceremony_id: start.ceremony_id,
        credential: credential as unknown as Json,
        passkey_name: passkeyName,
      },
    }),
  )
  return remember(session)
}

/** Adds a passkey to the signed-in account. */
export async function registerPasskey(name: string): Promise<void> {
  const start = await unwrap(api.POST('/api/v1/account/passkeys/register/start'))
  const credential = await startRegistration({ optionsJSON: publicKey<Creation>(start.options) })
  await unwrap(
    api.POST('/api/v1/account/passkeys/register/finish', {
      body: { ceremony_id: start.ceremony_id, credential: credential as unknown as Json, name },
    }),
  )
}

/** Human message for a failed passkey flow; `null` when nothing should be shown (aborts). */
export function passkeyErrorMessage(e: unknown, flow: 'sign-in' | 'register' = 'sign-in'): string | null {
  const name = (e as { name?: unknown } | null)?.name
  if (name === 'AbortError') return null
  if (name === 'NotAllowedError') {
    return flow === 'register' ? 'Passkey setup was cancelled. Try again.' : 'Sign-in was cancelled. Try again.'
  }
  if (name === 'InvalidStateError' && flow === 'register') {
    return 'This device already has a passkey for this account.'
  }
  if (e instanceof ApiError) {
    switch (e.code) {
      case 'limit-reached':
        return e.detail ?? 'Passkey limit reached.'
      case 'enrollment-invalid':
        return 'This link is invalid or has expired. Ask an administrator for a new one.'
      case 'sign-in-failed':
        return 'Sign-in failed. Try again, or ask an administrator for help.'
      case 'ceremony-expired':
        return 'That took too long. Try again.'
      case 'passkeys-not-configured':
        return "Passkeys aren't configured on this node."
    }
  }
  return 'Something went wrong. Try again.'
}
