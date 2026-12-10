import { queryOptions } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import { POLL_MS } from '@/features/system/queries'
import { pollInterval } from '@/live/status'

/** Polls at 10 s even while the stream is live: replication telemetry and peer readiness change without events. */
export const meshQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['mesh'],
    queryFn: () => unwrap(api.GET('/api/v1/mesh')),
    refetchInterval: POLL_MS,
    enabled,
  })

/** This node's counts over the live monitors; the API does the counting. */
export const monitorsSummaryQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['monitors', 'summary'],
    queryFn: () => unwrap(api.GET('/api/v1/monitors/summary')),
    refetchInterval: pollInterval('health'),
    enabled,
  })

/** This node's incident and maintenance counts. */
export const incidentsSummaryQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['incidents', 'summary'],
    queryFn: () => unwrap(api.GET('/api/v1/incidents/summary')),
    refetchInterval: pollInterval('incidents'),
    enabled,
  })

const NEWEST_ORDER = 'newest' as const

/** The three newest open incidents, as the API orders them. */
export const newestOpenIncidentsQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['incidents', 'overview-newest-open', NEWEST_ORDER],
    queryFn: () =>
      unwrap(api.GET('/api/v1/incidents', { params: { query: { state: 'open', order: NEWEST_ORDER, limit: 3 } } })),
    refetchInterval: pollInterval('incidents'),
    enabled,
  })

export const recentAuditQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['audit', 'recent'],
    queryFn: () => unwrap(api.GET('/api/v1/audit-events', { params: { query: { limit: 10 } } })),
    enabled,
  })
