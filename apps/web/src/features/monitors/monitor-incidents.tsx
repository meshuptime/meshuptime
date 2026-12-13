import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { can, sessionQuery } from '@/auth/session'
import { ProblemNotice } from '@/components/problem-notice'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { ImpactBadge, LifecycleBadge } from '@/features/incidents/badges'
import {
  monitorActiveMaintenanceQuery,
  monitorIncidentSummaryQuery,
  monitorLatestIncidentsQuery,
  type IncidentResponse,
} from '@/features/incidents/queries'
import { MaintenanceStatus } from '@/features/incidents/maintenance-status'
import { IncidentSummaryCounts } from '@/features/incidents/summary-counts'

/** An untitled (automatic) incident is named after its monitor, as the API says; this page already has the monitor. */
const label = (i: IncidentResponse, monitorId: string, monitorName: string) =>
  i.title ?? (i.monitor_id === monitorId ? monitorName : i.id.slice(0, 8))

function Row({ i, monitorId, monitorName }: { i: IncidentResponse; monitorId: string; monitorName: string }) {
  return (
    <li className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 py-2 text-sm">
      <Link to="/incidents/$id" params={{ id: i.id }} className="min-w-0 font-medium wrap-anywhere hover:underline">
        {label(i, monitorId, monitorName)}
      </Link>
      <span className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        {i.kind === 'maintenance' ? (
          <MaintenanceStatus i={i} />
        ) : (
          <>
            <LifecycleBadge lifecycle={i.lifecycle} />
            <ImpactBadge impact={i.impact} />
          </>
        )}
      </span>
    </li>
  )
}

interface ListQuery {
  data?: { items: IncidentResponse[] }
  isPending: boolean
  isError: boolean
  error: unknown
}

function Section({
  title,
  query,
  empty,
  monitorId,
  monitorName,
}: {
  title: string
  query: ListQuery
  empty: string
  monitorId: string
  monitorName: string
}) {
  const items = query.data?.items
  return (
    <div>
      <p className="text-muted-foreground text-xs">{title}</p>
      {query.isError && <ProblemNotice error={query.error} />}
      {query.isPending && <Skeleton aria-label={`Loading ${title.toLowerCase()}`} className="mt-1 h-10 w-full" />}
      <ul aria-label={title} className="divide-y">
        {items?.map((i) => <Row key={i.id} i={i} monitorId={monitorId} monitorName={monitorName} />)}
        {items?.length === 0 && <li className="text-muted-foreground py-1.5 text-sm">{empty}</li>}
      </ul>
    </div>
  )
}

/**
 * This monitor's incident counts, latest five and scheduled or in-progress maintenance, all as the API returns them, plus links to the
 * filtered lists. Renders nothing, and asks for nothing, without `incidents:read`. A failed refresh keeps the last
 * data on screen under a notice.
 */
export function MonitorIncidents({ id, name }: { id: string; name: string }) {
  const { data: session } = useQuery(sessionQuery)
  const enabled = !!session && can(session, 'incidents:read')
  const summary = useQuery({ ...monitorIncidentSummaryQuery(id), enabled })
  const latest = useQuery({ ...monitorLatestIncidentsQuery(id), enabled })
  const maintenance = useQuery({ ...monitorActiveMaintenanceQuery(id), enabled })
  if (!enabled) return null
  return (
    <Card>
      <CardHeader>
        <CardTitle>Incidents</CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        <div>
          <p className="text-muted-foreground mb-2 text-xs">This node's view</p>
          {summary.isError && <ProblemNotice error={summary.error} />}
          {summary.isPending && <Skeleton aria-label="Loading counts" className="h-16 w-full" />}
          {summary.data && <IncidentSummaryCounts summary={summary.data} />}
        </div>
        <Section title="Latest incidents" query={latest} empty="No incidents." monitorId={id} monitorName={name} />
        <Section
          title="Scheduled and in-progress maintenance"
          query={maintenance}
          empty="No scheduled or active maintenance."
          monitorId={id}
          monitorName={name}
        />
        <ul className="space-y-1 text-sm">
          <li>
            <Link to="/incidents" search={{ monitor: id, state: 'all' }} className="underline">
              Incidents for this monitor
            </Link>
          </li>
          <li>
            <Link to="/incidents" search={{ monitor: id, kind: 'maintenance', state: 'all' }} className="underline">
              Maintenance for this monitor
            </Link>
          </li>
        </ul>
      </CardContent>
    </Card>
  )
}
