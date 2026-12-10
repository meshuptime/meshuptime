import { queryOptions } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import { pollInterval } from '@/live/status'

export const nodesQuery = () =>
  queryOptions({
    queryKey: ['nodes', 'list'],
    queryFn: () => unwrap(api.GET('/api/v1/nodes')),
    refetchInterval: pollInterval('mesh'),
  })

export const nodeQuery = (id: string) =>
  queryOptions({
    queryKey: ['nodes', 'detail', id],
    queryFn: () => unwrap(api.GET('/api/v1/nodes/{id}', { params: { path: { id } } })),
    refetchInterval: pollInterval('mesh'),
  })
