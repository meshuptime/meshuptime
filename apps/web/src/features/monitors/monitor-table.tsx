import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { getRouteApi, Link } from '@tanstack/react-router'
import { useId } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { ConsolePageHeader } from '@/components/console-page-header'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { LocalTime } from '@/components/local-time'
import { Badge } from '@/components/ui/badge'
import { buttonVariants } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { HealthBadge, HealthFetchNotice } from './health-badge'
import { monitorsHealthQuery, monitorsQuery } from './queries'
import { CHECK_TYPES, type MonitorResponse } from './schema'
import { validateMonitorSearch } from './search'

function targetOf(c: MonitorResponse['check']): string {
  if (!c) return '—'
  switch (c.type) {
    case 'http':
      return c.url
    case 'tcp':
    case 'tls':
      return `${c.host}:${c.port}`
    case 'dns':
      return `${c.name} (${c.record_type.toUpperCase()})`
    case 'heartbeat':
      return '—'
  }
}

/** Joins the shared, polled health map by id; absence is not a monitor health state. */
function HealthCell({ id }: { id: string }) {
  const { data, isPending } = useQuery(monitorsHealthQuery())
  if (isPending) return <span className="text-xs text-muted-foreground">Loading…</span>
  return <HealthBadge health={data?.get(id)} showMissingLabel />
}

function MonitorNameCell({ monitor }: { monitor: MonitorResponse }) {
  const labelId = useId()
  const name = monitor.name ?? monitor.id
  const type = monitor.check?.type
  const exception = monitor.conflicts.length > 0 ? 'Conflict' : monitor.status !== 'active' ? monitor.status : undefined
  return (
    <Link
      to="/monitors/$id"
      params={{ id: monitor.id }}
      aria-labelledby={labelId}
      aria-describedby={type || exception ? `${labelId}-meta` : undefined}
      className="group/link block rounded-sm py-1 underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring max-md:min-h-11"
    >
      <span id={labelId} title={name} className="block truncate font-medium group-hover/link:underline">{name}</span>
      {(type || exception) && (
        <span id={`${labelId}-meta`} className="flex flex-wrap items-baseline gap-x-1.5 text-xs text-muted-foreground">
          {type && <span>{type === 'heartbeat' ? 'Heartbeat' : type.toUpperCase()}</span>}
          {exception && <span className="text-destructive capitalize @[36rem]:hidden">{exception}</span>}
        </span>
      )}
    </Link>
  )
}

const columns: CursorColumn<MonitorResponse>[] = [
  {
    id: 'name',
    header: 'Name',
    cell: ({ row }) => <MonitorNameCell monitor={row.original} />,
  },
  {
    id: 'health',
    header: () => (
      <span title="Mesh-wide, as this node computes it">
        Health<span className="sr-only"> (mesh-wide, as this node computes it)</span>
      </span>
    ),
    cell: ({ row }) => <HealthCell id={row.original.id} />,
  },
  {
    id: 'target',
    header: 'Target',
    cell: ({ row }) => {
      const t = targetOf(row.original.check)
      return (
        <span title={t} className="block max-w-xs truncate font-mono text-xs">
          {t}
        </span>
      )
    },
  },
  {
    id: 'state',
    header: 'State',
    cell: ({ row }) => {
      const m = row.original
      return (
        <div className="flex flex-wrap gap-1">
          {m.status !== 'active' && <Badge variant="destructive">{m.status}</Badge>}
          {m.enabled === false && <Badge variant="secondary">disabled</Badge>}
          {m.enabled === true && <Badge variant="outline">enabled</Badge>}
          {m.conflicts.length > 0 && <Badge variant="destructive">{m.conflicts.length} conflict{m.conflicts.length === 1 ? '' : 's'}</Badge>}
        </div>
      )
    },
  },
  {
    id: 'interval',
    header: 'Interval',
    cell: ({ row }) => (row.original.interval_seconds != null ? `${row.original.interval_seconds}s` : '—'),
  },
  {
    id: 'updated',
    header: 'Config updated',
    cell: ({ row }) => <LocalTime iso={row.original.revision.created_at} relative />,
  },
]

const columnLayout = {
  health: 'w-[42%] whitespace-normal @[36rem]:w-1/4 @[52rem]:w-1/5',
  target: 'hidden @[36rem]:table-cell',
  state: 'hidden @[36rem]:table-cell @[36rem]:w-[18%]',
  interval: 'hidden @[52rem]:table-cell @[52rem]:w-18',
  updated: 'hidden whitespace-normal @[52rem]:table-cell @[52rem]:w-28',
}

const route = getRouteApi('/_app/monitors/')

export function MonitorsPage() {
  const search = route.useSearch({ select: validateMonitorSearch })
  const navigate = route.useNavigate()
  const { data: session } = useQuery(sessionQuery)
  const query = useInfiniteQuery(monitorsQuery(search))
  const health = useQuery(monitorsHealthQuery())
  const canWrite = !!session && can(session, 'monitors:write')
  const filtered = search.type !== undefined || search.enabled !== undefined

  return (
    <div className="space-y-4">
      <ConsolePageHeader
        title="Monitors"
        description="Manage checks and inspect their current health."
        actions={canWrite && (
          <Link to="/monitors/new" className={buttonVariants({ className: 'max-md:min-h-11' })}>New monitor</Link>
        )}
      />
      <div className="grid grid-cols-2 gap-3 sm:flex sm:flex-wrap sm:items-end">
        <div className="space-y-1.5">
          <Label htmlFor="f-type">Type</Label>
          <NativeSelect
            id="f-type"
            className="max-md:min-h-11 sm:w-36"
            value={search.type ?? ''}
            onChange={(e) =>
              void navigate({ search: (p) => ({ ...p, type: validateMonitorSearch({ type: e.target.value }).type }) })
            }
          >
            <option value="">All types</option>
            {CHECK_TYPES.map((t) => (
              <option key={t} value={t}>
                {t}
              </option>
            ))}
          </NativeSelect>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="f-enabled">Enabled</Label>
          <NativeSelect
            id="f-enabled"
            className="max-md:min-h-11 sm:w-36"
            value={search.enabled === undefined ? '' : String(search.enabled)}
            onChange={(e) =>
              void navigate({ search: (p) => ({ ...p, enabled: validateMonitorSearch({ enabled: e.target.value }).enabled }) })
            }
          >
            <option value="">Any</option>
            <option value="true">Enabled</option>
            <option value="false">Disabled</option>
          </NativeSelect>
        </div>
      </div>
      <HealthFetchNotice failed={health.isError} updatedAt={health.data ? health.dataUpdatedAt : undefined} />
      <CursorTable label="Monitors" columns={columns} columnLayout={columnLayout} query={query} empty={filtered ? 'No monitors match these filters.' : 'No monitors yet.'} />
    </div>
  )
}
