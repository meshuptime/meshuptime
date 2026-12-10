import type { QueryClient } from '@tanstack/react-query'
import { queryOptions } from '@tanstack/react-query'
import { redirect } from '@tanstack/react-router'
import { api, ApiError, unwrap } from '@/api/client'
import type { components } from '@/api/schema'
import { sessionStore } from '@/api/session-store'
import type { Session } from './webauthn'

export type { Session }
export type Scope = components['schemas']['ScopeDto']

export const sessionQuery = queryOptions({
  queryKey: ['session'],
  retry: false, // a 401 must redirect immediately
  queryFn: async (): Promise<Session> => {
    const session = await unwrap(api.GET('/api/v1/auth/session'))
    if (session.csrf_token) sessionStore.set(session.csrf_token)
    return session
  },
})

export function can(session: Session, scope: Scope): boolean {
  return session.permissions.includes(scope)
}

/** `beforeLoad` for the guarded layout: no session sends the user to /login and back. */
export async function requireSession({
  context,
  location,
}: {
  context: { queryClient: QueryClient }
  location: { pathname: string; searchStr: string }
}): Promise<void> {
  try {
    await context.queryClient.ensureQueryData(sessionQuery)
  } catch (e) {
    if (e instanceof ApiError && (e.status === 401 || e.code === 'passkeys-not-configured')) {
      // Path + search only: never an absolute URL.
      throw redirect({
        to: '/login',
        search: { redirect: location.pathname + location.searchStr },
      })
    }
    throw e
  }
}
