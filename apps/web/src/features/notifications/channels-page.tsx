import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { useMemo, useState } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { ConsolePageHeader } from '@/components/console-page-header'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { LocalTime } from '@/components/local-time'
import { Button } from '@/components/ui/button'
import { ChannelDialog } from './channel-form'
import { DeliverableBy, EnabledBadge } from './channel-bits'
import { channelsQuery, monitorsText, targetSummary, type Channel } from './channel-queries'

export function ChannelsPage() {
  const { data: session } = useQuery(sessionQuery)
  const query = useInfiniteQuery(channelsQuery())
  const qc = useQueryClient()
  const [creating, setCreating] = useState(false)
  const canWrite = !!session && can(session, 'notifications:write')

  const columns = useMemo<CursorColumn<Channel>[]>(
    () => [
      {
        id: 'name',
        header: 'Name',
        cell: ({ row }) => (
          <Link
            to="/notifications/channels/$id"
            params={{ id: row.original.id }}
            title={row.original.name}
            className="block min-w-36 max-w-xs font-medium whitespace-normal wrap-anywhere hover:underline"
          >
            {row.original.name}
          </Link>
        ),
      },
      {
        id: 'target',
        header: 'Target',
        cell: ({ row }) => (
          <span className="block max-w-xs truncate" title={targetSummary(row.original.target)}>
            <span className="text-muted-foreground">{row.original.target.type}</span> {targetSummary(row.original.target)}
          </span>
        ),
      },
      { id: 'status', header: 'Status', cell: ({ row }) => <EnabledBadge enabled={row.original.enabled} /> },
      { id: 'events', header: 'Events', cell: ({ row }) => <span className="text-sm">{row.original.events.join(', ')}</span> },
      { id: 'monitors', header: 'Monitors', cell: ({ row }) => monitorsText(row.original) },
      { id: 'deliverable', header: 'Deliverable by', cell: ({ row }) => <DeliverableBy ids={row.original.deliverable_by} /> },
      {
        id: 'updated',
        header: 'Updated',
        cell: ({ row }) => (
          <span className="text-sm whitespace-nowrap">
            <LocalTime iso={row.original.updated_at} />
          </span>
        ),
      },
    ],
    [],
  )

  return (
    <div className="space-y-4">
      <ConsolePageHeader
        title="Channels"
        description="Where notifications go. Secrets are never stored here: channels name the secret each delivering node holds."
        actions={
          <>
            <Link to="/notifications" className="inline-flex items-center text-sm underline">View delivery log</Link>
            {canWrite && <Button onClick={() => setCreating(true)}>New channel</Button>}
          </>
        }
      />
      <CursorTable columns={columns} query={query} empty="No notification channels yet." />
      {canWrite && creating && (
        <ChannelDialog
          open
          onOpenChange={setCreating}
          onReload={() => void qc.invalidateQueries({ queryKey: ['channels'] })}
        />
      )}
    </div>
  )
}
