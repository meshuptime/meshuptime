import { useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { api } from '@/api/client'
import { toApiError } from '@/api/errors'
import type { components } from '@/api/schema'

export { meshQuery } from '@/features/overview/queries'

export type MeshRole = components['schemas']['MeshRoleDto']
export type EnrollmentRequest = components['schemas']['MeshEnrollmentRequest']

/**
 * The one place that refreshes the mesh read and every node query (list, detail, the node-name join). The revoke
 * mutation and live `mesh` events call this.
 */
export const refreshMeshViews = (qc: QueryClient) =>
  Promise.all([qc.invalidateQueries({ queryKey: ['mesh'] }), qc.invalidateQueries({ queryKey: ['nodes'] })])

export function useCreateEnrollment() {
  return useMutation({
    mutationFn: async (body: EnrollmentRequest) => {
      const { data, error, response } = await api.POST('/api/v1/mesh/enrollments', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the dialog
    gcTime: 0, // the result holds a one-time secret: callers copy it out and reset()
  })
}

export function useRevokeNode() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, reason }: { id: string; reason: string }) => {
      const { error, response } = await api.POST('/api/v1/mesh/nodes/{id}/revoke', {
        params: { path: { id } },
        body: { reason },
      })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: () => {}, // shown inline by the page
    onSuccess: () => refreshMeshViews(qc),
  })
}
