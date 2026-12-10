import { infiniteQueryOptions, queryOptions, useMutation, useQueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import { toApiError } from '@/api/errors'
import type { components } from '@/api/schema'

export type AdminToken = components['schemas']['AdminTokenDto']
export type TokenKind = components['schemas']['TokenKindDto']
export type NewTokenRequest = components['schemas']['NewTokenRequest']

export const TOKEN_PAGE_SIZE = 50

export const tokensQuery = (kind?: TokenKind) =>
  infiniteQueryOptions({
    queryKey: ['tokens', 'list', kind ?? 'all'],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(api.GET('/api/v1/tokens', { params: { query: { limit: TOKEN_PAGE_SIZE, cursor: pageParam, kind } } })),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

/** One token's metadata, for naming an audit actor. A missing token is an answer, not an error to retry. */
export const tokenQuery = (id: string) =>
  queryOptions({
    queryKey: ['tokens', 'detail', id],
    retry: false,
    staleTime: 5 * 60_000,
    queryFn: () => unwrap(api.GET('/api/v1/tokens/{id}', { params: { path: { id } } })),
  })

// Errors are shown inline by the callers.
const quiet = () => {}

export function useCreateClusterToken() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (body: NewTokenRequest) => {
      const { data, error, response } = await api.POST('/api/v1/tokens', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: quiet,
    gcTime: 0, // the result holds a one-time secret: callers copy it out and reset()
    onSuccess: () => qc.invalidateQueries({ queryKey: ['tokens', 'list'] }),
  })
}

export function useRevokeToken() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (id: string) => {
      const { error, response } = await api.DELETE('/api/v1/tokens/{id}', { params: { path: { id } } })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: quiet,
    onSuccess: () => qc.invalidateQueries({ queryKey: ['tokens'] }),
  })
}
