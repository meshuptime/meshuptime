import { infiniteQueryOptions, queryOptions, useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import { ApiError, toApiError } from '@/api/errors'
import { POLL_MS } from '@/features/system/queries'
import { pollInterval } from '@/live/status'
import { collectAll } from '@/lib/paging'
import type { MonitorHealth as MonitorHealthResponse } from './health'
import type { CheckType, MonitorResponse, MonitorWrite } from './schema'

export const PAGE_SIZE = 50

export interface MonitorFilters {
  type?: CheckType
  enabled?: boolean
}

export const monitorsQuery = (filters: MonitorFilters) =>
  infiniteQueryOptions({
    queryKey: ['monitors', 'list', filters.type ?? null, filters.enabled ?? null],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET('/api/v1/monitors', {
          params: { query: { limit: PAGE_SIZE, cursor: pageParam, type: filters.type, enabled: filters.enabled } },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

export interface MonitorWithEtag {
  monitor: MonitorResponse
  /** The quoted ETag to send as `If-Match`. */
  etag: string
}

export const monitorQuery = (id: string) =>
  queryOptions({
    queryKey: ['monitors', 'detail', id],
    retry: false,
    queryFn: async (): Promise<MonitorWithEtag> => {
      const { data, error, response } = await api.GET('/api/v1/monitors/{id}', { params: { path: { id } } })
      if (!response.ok || !data) throw toApiError(response, error)
      return { monitor: data, etag: response.headers.get('ETag') ?? `"${data.revision.id}"` }
    },
  })

/** `data` is `{ monitor, etag }`; the etag comes from the response header. */
export const useMonitor = (id: string) => useQuery(monitorQuery(id))

export const scheduleQuery = (id: string) =>
  queryOptions({
    queryKey: ['monitors', 'schedule', id],
    queryFn: () => unwrap(api.GET('/api/v1/monitors/{id}/schedule', { params: { path: { id } } })),
    refetchInterval: POLL_MS,
  })

/** Health for every monitor (mesh-wide verdict as this node computes it), keyed by monitor id. */
export const monitorsHealthQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['monitors', 'health'],
    enabled,
    refetchInterval: pollInterval('health'),
    queryFn: async (): Promise<Map<string, MonitorHealthResponse>> => {
      const { items } = await collectAll((cursor) =>
        unwrap(api.GET('/api/v1/monitors/health', { params: { query: { limit: 200, cursor } } })),
      )
      return new Map(items.map((h) => [h.monitor_id, h]))
    },
  })

/** Polls at 10 s even while the stream is live: per-probe verdicts and times are not in `monitor.health`. */
export const monitorHealthQuery = (id: string, enabled = true) =>
  queryOptions({
    queryKey: ['monitors', 'health', id],
    enabled,
    refetchInterval: POLL_MS,
    // A failed poll is simply retried on the next interval; the card keeps its last data meanwhile.
    retry: false,
    queryFn: () => unwrap(api.GET('/api/v1/monitors/{id}/health', { params: { path: { id } } })),
  })

export const UPTIME_POLL_MS = 60_000
export const OBSERVATIONS_PAGE = 50

/** The uptime windows the card offers, in hours. */
export const UPTIME_WINDOWS = [
  { label: '24h', hours: 24 },
  { label: '7d', hours: 168 },
  { label: '30d', hours: 720 },
] as const

/** 409 `not-applicable`: this node does not run checks, so it has no uptime or observations. */
export const isNotApplicable = (err: unknown): boolean => err instanceof ApiError && err.code === 'not-applicable'

/** This node's uptime over the last `hours`. */
export const uptimeQuery = (id: string, hours: number) =>
  queryOptions({
    queryKey: ['monitors', 'uptime', id, hours],
    retry: false, // 409 not-applicable is final; other failures are retried by the poll
    queryFn: () => unwrap(api.GET('/api/v1/monitors/{id}/uptime', { params: { path: { id }, query: { hours } } })),
    // Stop polling once the node says it doesn't run checks: that answer won't change by itself.
    refetchInterval: (q) => (isNotApplicable(q.state.error) ? false : UPTIME_POLL_MS),
  })

const fetchObservations = (id: string, before?: number) =>
  unwrap(
    api.GET('/api/v1/monitors/{id}/observations', {
      params: { path: { id }, query: { limit: OBSERVATIONS_PAGE, before } },
    }),
  )

/**
 * This node's observations, newest first, paged by `before` / `next_before` (unix ms). While only page 1 is
 * loaded it polls every 10 s; once more pages are loaded it stops and `observationsHeadQuery` polls page 1
 * alone, so a poll costs one request however many pages are loaded.
 */
export const observationsQuery = (id: string) =>
  infiniteQueryOptions({
    queryKey: ['monitors', 'observations', id],
    initialPageParam: undefined as number | undefined,
    retry: false,
    queryFn: ({ pageParam }) => fetchObservations(id, pageParam),
    getNextPageParam: (last) => last.next_before ?? undefined,
    // Derived from the cache, so a remount with several cached pages cannot resume all-pages polling.
    refetchInterval: (q) => (isNotApplicable(q.state.error) || (q.state.data?.pages.length ?? 0) > 1 ? false : POLL_MS),
  })

/** The newest page alone, polled; the card merges it by observation id over the older pages it loaded. */
export const observationsHeadQuery = (id: string, enabled: boolean) =>
  queryOptions({
    queryKey: ['monitors', 'observations-head', id],
    enabled,
    retry: false,
    staleTime: POLL_MS, // the card seeds it with the loaded page 1, so enabling it does not refetch at once
    queryFn: () => fetchObservations(id),
    refetchInterval: (q) => (isNotApplicable(q.state.error) ? false : POLL_MS),
  })

export const revisionsQuery = (id: string) =>
  infiniteQueryOptions({
    queryKey: ['monitors', 'revisions', id],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET('/api/v1/monitors/{id}/revisions', {
          params: { path: { id }, query: { limit: PAGE_SIZE, cursor: pageParam } },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

/** Every revision, for resolving conflict choices to their configuration. */
export const allRevisionsQuery = (id: string, enabled: boolean) =>
  queryOptions({
    queryKey: ['monitors', 'revisions-all', id],
    enabled,
    queryFn: () =>
      collectAll((cursor) =>
        unwrap(api.GET('/api/v1/monitors/{id}/revisions', { params: { path: { id }, query: { limit: 200, cursor } } })),
      ),
  })

/** The incidents views resolve monitor ids through this name map: refresh it whenever a monitor changes. */
const MONITOR_NAMES_KEY = ['incidents', 'monitor-names']

/**
 * The one place that refreshes every monitor-derived query: lists, details, health, uptime, observations, revisions
 * and `/monitors/summary` (all under the `monitors` prefix), plus the name map. Mutations and live events call this.
 */
export const refreshMonitorViews = (qc: QueryClient) =>
  Promise.all([qc.invalidateQueries({ queryKey: ['monitors'] }), qc.invalidateQueries({ queryKey: MONITOR_NAMES_KEY })])

/**
 * What a live `monitor.health` or `monitor.removed` event can change: health (the list's map and each monitor's),
 * the summary, and the lists and details (a monitor appeared or was deleted). Not observations, uptime or revisions,
 * which health does not touch. The name map pages through every monitor, so it is only marked stale: it refetches
 * when next used, not on every health change.
 */
export const refreshMonitorHealthViews = (qc: QueryClient) =>
  Promise.all([
    qc.invalidateQueries({ queryKey: ['monitors', 'health'] }),
    qc.invalidateQueries({ queryKey: ['monitors', 'summary'] }),
    qc.invalidateQueries({ queryKey: ['monitors', 'list'] }),
    qc.invalidateQueries({ queryKey: ['monitors', 'detail'] }),
    qc.invalidateQueries({ queryKey: MONITOR_NAMES_KEY, refetchType: 'none' }),
  ])

export function useCreateMonitor() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (body: MonitorWrite) => {
      const { data, error, response } = await api.POST('/api/v1/monitors', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the form
    onSuccess: () => refreshMonitorViews(qc),
  })
}

/** PUT with `If-Match`. A stale ETag fails with `ApiError` code `precondition-failed` (412). */
export function useSaveMonitor() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag, body }: { id: string; etag: string; body: MonitorWrite }) => {
      const { data, error, response } = await api.PUT('/api/v1/monitors/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
        body,
      })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the page
    onSuccess: () => refreshMonitorViews(qc),
  })
}

export function useDeleteMonitor() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag }: { id: string; etag: string }) => {
      const { error, response } = await api.DELETE('/api/v1/monitors/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
      })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: () => {}, // shown inline by the page
    onSuccess: (_d, { id }) => {
      qc.removeQueries({ queryKey: ['monitors', 'detail', id] })
      return refreshMonitorViews(qc)
    },
  })
}

/** Issues a heartbeat ping token. The result is a one-time secret: callers copy it out and `reset()`. */
export function useIssueHeartbeatToken() {
  return useMutation({
    mutationFn: async (id: string) => {
      const { data, error, response } = await api.POST('/api/v1/monitors/{id}/heartbeat-token', { params: { path: { id } } })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the page
    gcTime: 0,
  })
}
