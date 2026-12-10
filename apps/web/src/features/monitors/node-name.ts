import { useQuery } from '@tanstack/react-query'
import { can, sessionQuery } from '@/auth/session'
import { nodesQuery } from '@/features/nodes/queries'

/** Resolves node ids to names when the nodes list is readable; otherwise the short id. */
export function useNodeName(): (id: string) => string {
  const { data: session } = useQuery(sessionQuery)
  const { data } = useQuery({ ...nodesQuery(), retry: false, enabled: !!session && can(session, 'nodes:read') })
  const names = new Map(data?.items.map((n) => [n.id, n.name]))
  return (id) => names.get(id) ?? id.slice(0, 8)
}
