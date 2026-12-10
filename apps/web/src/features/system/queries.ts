import { queryOptions } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'

export const POLL_MS = 10_000

export const healthQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['system', 'health'],
    queryFn: () => unwrap(api.GET('/api/v1/system/health')),
    refetchInterval: POLL_MS,
    enabled,
  })

export const systemQuery = (enabled = true) =>
  queryOptions({
    queryKey: ['system', 'info'],
    queryFn: () => unwrap(api.GET('/api/v1/system')),
    enabled,
  })
