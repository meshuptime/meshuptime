import { useMutation, useQueryClient } from '@tanstack/react-query'
import { api } from '@/api/client'
import type { components } from '@/api/schema'
import { ApiError, toApiError } from '@/api/errors'
import { incidentQuery, incidentsQuery, refreshIncidentViews, type IncidentDetail } from '@/features/incidents/queries'

export type MaintenanceWrite = components['schemas']['MaintenanceWrite']

/** Every maintenance window, whatever its phase. Shares the incidents list cache key space. */
export const windowsQuery = () => incidentsQuery({ state: 'all', kind: 'maintenance' })

/** 409 `maintenance-ended`: the window ended or was cancelled before the change landed. */
export const isMaintenanceEnded = (e: unknown): boolean =>
  e instanceof ApiError && e.status === 409 && e.code === 'maintenance-ended'

type Result = { data?: IncidentDetail; error?: unknown; response: Response }

function useMaintenanceMutation<V>(run: (v: V) => Promise<Result>) {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (v: V): Promise<IncidentDetail> => {
      const { data, error, response } = await run(v)
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    // Errors are shown inline by the caller; a 409 means what is on screen is stale, so refetch every incident view.
    onError: (e) => {
      if (!(e instanceof ApiError && e.status === 409)) return
      return refreshIncidentViews(qc)
    },
    // The response is the window's new detail: keep the incident page's cache in step, then refresh the lists.
    onSuccess: (d) => {
      qc.setQueryData(incidentQuery(d.id).queryKey, d)
      return refreshIncidentViews(qc)
    },
  })
}

export const useScheduleMaintenance = () =>
  useMaintenanceMutation((body: MaintenanceWrite) => api.POST('/api/v1/maintenance', { body }))

export const useRescheduleMaintenance = (id: string) =>
  useMaintenanceMutation((body: MaintenanceWrite) =>
    api.PUT('/api/v1/maintenance/{id}', { params: { path: { id } }, body }),
  )

export const useCancelMaintenance = () =>
  useMaintenanceMutation((id: string) => api.POST('/api/v1/maintenance/{id}/cancel', { params: { path: { id } } }))
