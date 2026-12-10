import { infiniteQueryOptions, queryOptions, useMutation, useQueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import { toApiError } from '@/api/errors'
import type { components } from '@/api/schema'

export type UserDto = components['schemas']['UserDto']
export type EnrollmentDto = components['schemas']['EnrollmentDto']
export type Role = components['schemas']['RoleDto']
export type NewUserRequest = components['schemas']['NewUserRequest']
export type UserPatchRequest = components['schemas']['UserPatchRequest']

export const USER_PAGE_SIZE = 50
export const ROLES: Role[] = ['admin', 'editor', 'viewer']

export const usersQuery = (includeDeleted: boolean) =>
  infiniteQueryOptions({
    queryKey: ['users', 'list', includeDeleted],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET('/api/v1/users', {
          params: { query: { limit: USER_PAGE_SIZE, cursor: pageParam, include_deleted: includeDeleted || undefined } },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

export const userQuery = (id: string) =>
  queryOptions({
    queryKey: ['users', 'detail', id],
    retry: false,
    queryFn: () => unwrap(api.GET('/api/v1/users/{id}', { params: { path: { id } } })),
  })

export const passkeysQuery = (id: string) =>
  queryOptions({
    queryKey: ['users', 'passkeys', id],
    queryFn: () => unwrap(api.GET('/api/v1/users/{id}/passkeys', { params: { path: { id } } })),
  })

/** The name to show for a user: username, then display name, then id. */
export function userLabel(u: Pick<UserDto, 'id' | 'username' | 'display_name'>): string {
  return u.username || u.display_name || u.id
}

// Errors are shown inline by the callers.
const quiet = () => {}

export function useCreateUser() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (body: NewUserRequest) => {
      const { data, error, response } = await api.POST('/api/v1/users', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: quiet,
    gcTime: 0, // the result holds a one-time secret: callers copy it out and reset()
    onSuccess: () => qc.invalidateQueries({ queryKey: ['users', 'list'] }),
  })
}

export function usePatchUser(id: string) {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (body: UserPatchRequest) =>
      unwrap(api.PATCH('/api/v1/users/{id}', { params: { path: { id } }, body })),
    onError: quiet,
    onSuccess: (user) => {
      qc.setQueryData(userQuery(id).queryKey, user)
      return qc.invalidateQueries({ queryKey: ['users', 'list'] })
    },
  })
}

export function useDeleteUser(id: string) {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async () => {
      const { error, response } = await api.DELETE('/api/v1/users/{id}', { params: { path: { id } } })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: quiet,
    onSuccess: () => qc.invalidateQueries({ queryKey: ['users', 'list'] }),
  })
}

export function useIssueEnrollment(id: string) {
  return useMutation({
    // The OpenAPI spec reuses operationId `create_enrollment` for the mesh endpoint, so the generated
    // types for this path are the mesh ones. The real response is an EnrollmentDto.
    mutationFn: async () => {
      const { data, error, response } = await api.POST('/api/v1/users/{id}/enrollments', {
        params: { path: { id } },
      } as never)
      if (!response.ok) throw toApiError(response, error)
      return data as unknown as EnrollmentDto
    },
    onError: quiet,
    gcTime: 0, // the result holds a one-time secret: callers copy it out and reset()
  })
}

export function useRevokeSessions(id: string) {
  return useMutation({
    mutationFn: async () => {
      const { error, response } = await api.POST('/api/v1/users/{id}/sessions/revoke', { params: { path: { id } } })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: quiet,
  })
}

export function useRemovePasskey(id: string) {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (passkeyId: string) => {
      const { error, response } = await api.DELETE('/api/v1/users/{id}/passkeys/{passkey_id}', {
        params: { path: { id, passkey_id: passkeyId } },
      })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: quiet,
    onSuccess: () => qc.invalidateQueries({ queryKey: ['users', 'passkeys', id] }),
  })
}
