import { queryOptions, useMutation, useQueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import { toApiError } from '@/api/errors'
import type { components } from '@/api/schema'

export type NewTokenRequest = components['schemas']['NewTokenRequest']
export type TokenCreated = components['schemas']['TokenCreated']

export const accountPasskeysQuery = queryOptions({
  queryKey: ['account', 'passkeys'],
  queryFn: () => unwrap(api.GET('/api/v1/account/passkeys')),
})

export const accountTokensQuery = queryOptions({
  queryKey: ['account', 'tokens'],
  queryFn: () => unwrap(api.GET('/api/v1/account/tokens')),
})

// Errors are shown inline by the callers.
const quiet = () => {}

export function useRemovePasskey() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (id: string) => {
      const { error, response } = await api.DELETE('/api/v1/account/passkeys/{id}', { params: { path: { id } } })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: quiet,
    // Also on failure: a last-passkey race means the list is stale.
    onSettled: () => qc.invalidateQueries({ queryKey: accountPasskeysQuery.queryKey }),
  })
}

export function useCreateToken() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (body: NewTokenRequest) => {
      const { data, error, response } = await api.POST('/api/v1/account/tokens', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: quiet,
    gcTime: 0, // the result holds a one-time secret: callers copy it out and reset()
    onSuccess: () => qc.invalidateQueries({ queryKey: accountTokensQuery.queryKey }),
  })
}

export function useRevokeToken() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (id: string) => {
      const { error, response } = await api.DELETE('/api/v1/account/tokens/{id}', { params: { path: { id } } })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: quiet,
    onSuccess: () => qc.invalidateQueries({ queryKey: accountTokensQuery.queryKey }),
  })
}

export function useRevokeAllSessions() {
  return useMutation({
    mutationFn: async () => {
      const { error, response } = await api.POST('/api/v1/account/sessions/revoke')
      if (!response.ok) throw toApiError(response, error)
    },
    onError: quiet,
  })
}

/** Runs a token-minting mutation and clears its state, so the one-time secret is not left in React Query. */
export async function mintOnce(
  create: { mutateAsync: (req: NewTokenRequest) => Promise<TokenCreated>; reset: () => void },
  req: NewTokenRequest,
) {
  try {
    return await create.mutateAsync(req)
  } finally {
    create.reset()
  }
}
