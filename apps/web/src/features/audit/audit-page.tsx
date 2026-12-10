import { useInfiniteQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { api, unwrap } from '@/api/client'
import type { components } from '@/api/schema'
import { ConsolePageHeader } from '@/components/console-page-header'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'

type AuditEvent = components['schemas']['AuditEventDto']

const auditQuery = () => ({
  queryKey: ['audit', 'list'],
  initialPageParam: undefined as string | undefined,
  queryFn: ({ pageParam }: { pageParam: string | undefined }) =>
    unwrap(api.GET('/api/v1/audit-events', { params: { query: { limit: 50, cursor: pageParam } } })),
  getNextPageParam: (last: { next_cursor?: string | null }) => last.next_cursor ?? undefined,
})

export function AuditPage() {
  const query = useInfiniteQuery(auditQuery())

  const columns = useMemo<CursorColumn<AuditEvent>[]>(
    () => [
      {
        id: 'when',
        header: 'When',
        cell: ({ row }) => (
          <time dateTime={row.original.occurred_at} title={row.original.occurred_at}>
            {new Date(row.original.occurred_at).toLocaleString()}
          </time>
        ),
      },
      {
        id: 'actor',
        header: 'Actor',
        cell: ({ row }) => {
          const { actor, actor_label: name } = row.original
          return (
            <div>
              <span className={name ? undefined : 'font-mono text-xs'}>{name ?? actor}</span>
              {name && <div className="text-muted-foreground font-mono text-xs">{actor}</div>}
            </div>
          )
        },
      },
      { id: 'action', header: 'Action', cell: ({ row }) => <span className="font-mono">{row.original.action}</span> },
      {
        id: 'target',
        header: 'Target',
        cell: ({ row }) => {
          const { kind, id, label: name } = row.original.target
          return (
            <div>
              <span className="text-muted-foreground text-xs">{kind} </span>
              <span className={name ? undefined : 'font-mono text-xs'}>{name ?? id}</span>
              {name && <div className="text-muted-foreground font-mono text-xs">{id}</div>}
            </div>
          )
        },
      },
    ],
    [],
  )

  return (
    <div className="space-y-4">
      <ConsolePageHeader title="Audit log" description="Only account and user events are recorded here. Monitor and mesh changes are not audited." />
      <CursorTable columns={columns} query={query} empty="No audit events" />
    </div>
  )
}
