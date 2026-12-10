import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { getRouteApi, Link } from '@tanstack/react-router'
import { useId, useState } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { ConsolePageHeader } from '@/components/console-page-header'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { LocalTime } from '@/components/local-time'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { ImpactBadge, PhaseBadge, ProgressBadge } from './badges'
import { OpenIncidentDialog } from './open-incident-dialog'
import { incidentsQuery, monitorLabel, monitorNamesQuery, type IncidentResponse } from './queries'
import { KINDS, validateIncidentSearch } from './search'

const route = getRouteApi('/_app/incidents/')

function TitleCell({ incident }: { incident: IncidentResponse }) {
  const { data: names } = useQuery(monitorNamesQuery())
  const search = route.useSearch({ select: validateIncidentSearch })
  const id = useId()
  const label =
    incident.title ?? (incident.monitor_id ? monitorLabel(names, incident.monitor_id) : incident.id.slice(0, 8))
  return (
    <div>
      <Link
        to="/incidents/$id"
        params={{ id: incident.id }}
        search={search}
        aria-labelledby={id}
        aria-describedby={`${id}-meta`}
        className="group/link block rounded-sm py-1 underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring max-md:min-h-11"
      >
        <span id={id} className="block font-medium wrap-anywhere group-hover/link:underline">{label}</span>
        <span id={`${id}-meta`} className="flex flex-wrap items-center gap-x-1.5 text-xs text-muted-foreground capitalize">
          {incident.kind === 'maintenance' ? <PhaseBadge phase={incident.phase} /> : (
            <>
              <span>{incident.lifecycle}</span>
              <span aria-hidden>·</span>
              <span>{incident.kind === 'auto' ? 'Automatic' : 'Manual'}</span>
            </>
          )}
        </span>
      </Link>
      {incident.kind === 'maintenance' && incident.window && (
        <p className="text-xs text-muted-foreground">
          <LocalTime iso={incident.window.starts_at} /> to <LocalTime iso={incident.window.ends_at} />
        </p>
      )}
    </div>
  )
}

const columns: CursorColumn<IncidentResponse>[] = [
  { id: 'title', header: 'Incident', cell: ({ row }) => <TitleCell incident={row.original} /> },
  { id: 'impact', header: 'Impact', cell: ({ row }) => row.original.impact ? <ImpactBadge impact={row.original.impact} /> : <span className="text-xs text-muted-foreground">Not listed</span> },
  {
    id: 'opened',
    header: 'Opened',
    cell: ({ row }) => <span className="text-xs text-muted-foreground tabular-nums"><LocalTime iso={row.original.opened_at} relative /></span>,
  },
  { id: 'progress', header: 'Progress', cell: ({ row }) => <ProgressBadge progress={row.original.progress} /> },
  {
    id: 'ack',
    header: 'Acknowledged',
    cell: ({ row }) => <LocalTime iso={row.original.acknowledged?.at} relative />,
  },
  { id: 'resolved', header: 'Resolved', cell: ({ row }) => <LocalTime iso={row.original.resolved_at} relative /> },
]

const columnLayout = {
  title: 'whitespace-normal',
  impact: 'w-20 px-2 @[36rem]:w-24 @[36rem]:px-3',
  opened: 'w-20 px-2 whitespace-normal @[36rem]:w-27 @[36rem]:px-3',
  progress: 'hidden @[36rem]:table-cell @[36rem]:w-28',
  ack: 'hidden whitespace-normal @[52rem]:table-cell @[52rem]:w-29',
  resolved: 'hidden whitespace-normal @[52rem]:table-cell @[52rem]:w-27',
}

export function IncidentsPage() {
  const search = route.useSearch({ select: validateIncidentSearch })
  const navigate = route.useNavigate()
  const { data: session } = useQuery(sessionQuery)
  const names = useQuery(monitorNamesQuery())
  const state = search.state ?? 'open'
  const query = useInfiniteQuery(incidentsQuery({ state, kind: search.kind, monitor: search.monitor }))
  const [opening, setOpening] = useState(false)
  const canWrite = !!session && can(session, 'incidents:write')
  // The form needs the monitor list; without it (e.g. no monitors:read) it could never be submitted.
  const canOpen = canWrite && names.isSuccess
  const filtered = state !== 'open' || search.kind !== undefined || search.monitor !== undefined

  return (
    <div className="space-y-4">
      <ConsolePageHeader
        title="Incidents"
        description="Track active disruptions and review resolved incidents."
        actions={canOpen && (
          <Button className="max-md:min-h-11" onClick={() => setOpening(true)}>Open incident</Button>
        )}
      />
      <div className="grid grid-cols-2 gap-3 sm:flex sm:flex-wrap sm:items-end">
        <div className="space-y-1.5">
          <Label htmlFor="f-state">State</Label>
          <NativeSelect
            id="f-state"
            className="max-md:min-h-11 sm:w-36"
            value={state}
            onChange={(e) => void navigate({ search: (p) => ({ ...p, state: validateIncidentSearch({ state: e.target.value }).state }) })}
          >
            <option value="open">Open</option>
            <option value="resolved">Resolved</option>
            <option value="all">All</option>
          </NativeSelect>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="f-kind">Kind</Label>
          <NativeSelect
            id="f-kind"
            className="max-md:min-h-11 sm:w-36"
            value={search.kind ?? ''}
            onChange={(e) => void navigate({ search: (p) => ({ ...p, kind: validateIncidentSearch({ kind: e.target.value }).kind }) })}
          >
            <option value="">Any kind</option>
            {KINDS.map((k) => (
              <option key={k} value={k}>
                {k}
              </option>
            ))}
          </NativeSelect>
        </div>
        <div className="col-span-2 space-y-1.5">
          <Label htmlFor="f-monitor">Monitor</Label>
          <NativeSelect
            id="f-monitor"
            className="max-md:min-h-11 sm:w-48"
            value={search.monitor ?? ''}
            onChange={(e) =>
              void navigate({ search: (p) => ({ ...p, monitor: validateIncidentSearch({ monitor: e.target.value }).monitor }) })
            }
          >
            <option value="">Any monitor</option>
            {[...(names.data ?? [])].map(([id, name]) => (
              <option key={id} value={id}>
                {name ?? id.slice(0, 8)}
              </option>
            ))}
            {/* The URL's monitor stays visible, by short id, when it is stale, deleted or the names did not load. */}
            {search.monitor && !names.data?.has(search.monitor) && (
              <option value={search.monitor}>{monitorLabel(names.data, search.monitor)}</option>
            )}
          </NativeSelect>
        </div>
      </div>
      <CursorTable label="Incidents" columns={columns} columnLayout={columnLayout} query={query} empty={filtered ? 'No incidents match these filters.' : 'No incidents.'} />
      {canOpen && <OpenIncidentDialog open={opening} onOpenChange={setOpening} listSearch={search} />}
    </div>
  )
}
