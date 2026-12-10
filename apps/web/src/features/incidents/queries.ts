import { infiniteQueryOptions, queryOptions, useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import type { components } from '@/api/schema'
import { ApiError, toApiError } from '@/api/errors'
import { pollInterval } from '@/live/status'
import { collectAll } from '@/lib/paging'
import type { IncidentKind } from './tones'

export type IncidentResponse = components['schemas']['IncidentResponse']
export type IncidentDetail = components['schemas']['IncidentDetailResponse']
export type IncidentEvent = components['schemas']['IncidentEventResponse']
export type IncidentOpen = components['schemas']['IncidentOpen']
export type IncidentUpdateWrite = components['schemas']['IncidentUpdateWrite']
export type IncidentState = components['schemas']['IncidentStateQuery']

export const PAGE_SIZE = 50

/** Lists are asked newest first; a cursor works only with the order it came from, so `order` is in every key. */
const ORDER = 'newest' as const

export interface IncidentFilters {
  state: IncidentState
  kind?: IncidentKind
  monitor?: string
}

export const incidentsQuery = (f: IncidentFilters) =>
  infiniteQueryOptions({
    queryKey: ['incidents', 'list', ORDER, f.state, f.kind ?? null, f.monitor ?? null],
    initialPageParam: undefined as string | undefined,
    refetchInterval: pollInterval('incidents'),
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET('/api/v1/incidents', {
          params: { query: { limit: PAGE_SIZE, cursor: pageParam, order: ORDER, state: f.state, kind: f.kind, monitor: f.monitor } },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

/** The monitor-detail section: the API's counts and its newest five, scoped to one monitor and asked newest first. */
export const monitorIncidentSummaryQuery = (monitor: string) =>
  queryOptions({
    queryKey: ['incidents', 'monitor-section', monitor, 'summary'],
    refetchInterval: pollInterval('incidents'),
    queryFn: () => unwrap(api.GET('/api/v1/incidents/summary', { params: { query: { monitor } } })),
  })

export const monitorLatestIncidentsQuery = (monitor: string) =>
  queryOptions({
    queryKey: ['incidents', 'monitor-section', monitor, 'latest', ORDER],
    refetchInterval: pollInterval('incidents'),
    queryFn: () =>
      unwrap(api.GET('/api/v1/incidents', { params: { query: { monitor, state: 'all', order: ORDER, limit: 5 } } })),
  })

export const monitorActiveMaintenanceQuery = (monitor: string) =>
  queryOptions({
    queryKey: ['incidents', 'monitor-section', monitor, 'maintenance', ORDER],
    refetchInterval: pollInterval('incidents'),
    queryFn: () =>
      unwrap(
        api.GET('/api/v1/incidents', {
          params: { query: { monitor, kind: 'maintenance', phase: 'scheduled,in_progress', order: ORDER, limit: 5 } },
        }),
      ),
  })

/** A fresh incident may 404 on another node until it replicates: retry the detail a few times. */
export const NOT_FOUND_RETRIES = 3
export const NOT_FOUND_RETRY_MS = 1000

export const isNotFound = (e: unknown): boolean => e instanceof ApiError && e.status === 404

export const incidentQuery = (id: string) =>
  queryOptions({
    queryKey: ['incidents', 'detail', id],
    refetchInterval: pollInterval('incidents'),
    retry: (count, e) => isNotFound(e) && count < NOT_FOUND_RETRIES,
    retryDelay: NOT_FOUND_RETRY_MS,
    queryFn: () => unwrap(api.GET('/api/v1/incidents/{id}', { params: { path: { id } } })),
  })

/** Every monitor's name, keyed by id; incident views resolve ids through it. */
export const monitorNamesQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['incidents', 'monitor-names'],
    enabled,
    retry: false,
    staleTime: 30_000,
    queryFn: async () => {
      const { items } = await collectAll((cursor) =>
        unwrap(api.GET('/api/v1/monitors', { params: { query: { limit: 200, cursor } } })),
      )
      return new Map(items.map((m) => [m.id, m.name ?? null]))
    },
  })

/** The monitor's name, or its short id when it is not known. */
export const monitorLabel = (names: Map<string, string | null> | undefined, id: string): string =>
  names?.get(id) ?? id.slice(0, 8)

export type IncidentAction =
  | { action: 'acknowledge' }
  | { action: 'resolve' | 'reopen'; message?: string }
  | { action: 'update'; body: IncidentUpdateWrite }

/**
 * The one place that refreshes every incident-derived query: lists, details, both summaries, the monitor section and
 * the Overview's newest-open. All of them live under the `incidents` key prefix; the monitor-name lookup is a display
 * join of monitors, not incident data, so it stays out. Mutations and live events call this.
 */
export const refreshIncidentViews = (qc: QueryClient) =>
  qc.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'incidents' && q.queryKey[1] !== 'monitor-names' })

function useRefresh() {
  const qc = useQueryClient()
  return (d: IncidentDetail) => {
    qc.setQueryData(incidentQuery(d.id).queryKey, d)
    return refreshIncidentViews(qc)
  }
}

export function useIncidentAction(id: string) {
  const qc = useQueryClient()
  const refresh = useRefresh()
  return useMutation({
    mutationFn: async (a: IncidentAction): Promise<IncidentDetail> => {
      const path = { params: { path: { id } } }
      const note = (message?: string) => (message ? { message } : undefined)
      const res = await (async () => {
        switch (a.action) {
          case 'acknowledge':
            return api.POST('/api/v1/incidents/{id}/acknowledge', path)
          case 'resolve':
            return api.POST('/api/v1/incidents/{id}/resolve', { ...path, body: note(a.message) })
          case 'reopen':
            return api.POST('/api/v1/incidents/{id}/reopen', { ...path, body: note(a.message) })
          case 'update':
            return api.POST('/api/v1/incidents/{id}/updates', { ...path, body: a.body })
        }
      })()
      if (!res.response.ok || !res.data) throw toApiError(res.response, res.error)
      return res.data
    },
    // Shown inline by the page. A 409 means the incident changed under us: refresh every view of it, so the lists,
    // summaries and monitor section catch up too. Any other error refreshes just the detail on screen.
    onError: (e) => {
      if (e instanceof ApiError && e.status === 409) return refreshIncidentViews(qc)
      return qc.invalidateQueries({ queryKey: incidentQuery(id).queryKey })
    },
    onSuccess: refresh,
  })
}

export function useOpenIncident() {
  const refresh = useRefresh()
  return useMutation({
    mutationFn: async (body: IncidentOpen) => {
      const { data, error, response } = await api.POST('/api/v1/incidents', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the form
    onSuccess: refresh,
  })
}
