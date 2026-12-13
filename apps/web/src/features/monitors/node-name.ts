import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { nodesQuery } from '@/features/nodes/queries'
import { nodeLabeler } from '@/lib/node-labels'

/** Resolves node ids to names when the nodes list is readable; otherwise the short id. */
export function useNodeName(): (id: string) => string {
  const { data: session } = useQuery(sessionQuery)
  const enabled = !!session && can(session, 'nodes:read')
  const { data } = useQuery({ ...nodesQuery(), retry: false, enabled })
  const label = useMemo(() => nodeLabeler(enabled ? data?.items ?? [] : []), [data, enabled])
  return (id) => label(id) ?? id.slice(0, 8)
}
