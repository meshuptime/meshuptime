import { useQueries, useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ArrowRightIcon, ChevronDownIcon, PlusIcon } from 'lucide-react'
import { buttonVariants } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { ImpactBadge } from '@/features/incidents/badges'
import { MaintenanceStatus } from '@/features/incidents/maintenance-status'
import { monitorLabel, type IncidentResponse } from '@/features/incidents/queries'
import { IncidentSummaryCounts } from '@/features/incidents/summary-counts'
import { INCIDENT_IMPACTS } from '@/features/incidents/tones'
import { monitorQuery } from '@/features/monitors/queries'
import { HEALTH_STATES } from '@/features/monitors/health'
import { formatRelative } from '@/lib/format'
import { cn } from '@/lib/utils'
import { EmptyState, OverviewLink, overviewLink, Panel, QueryBody } from './overview-panel'
import { incidentsSummaryQuery, monitorsSummaryQuery, newestOpenIncidentsQuery } from './queries'

type HealthState = (typeof HEALTH_STATES)[number]
const HEALTH: Record<HealthState, { label: string; swatch: string; attention?: string }> = {
  operational: { label: 'Operational', swatch: 'bg-primary' },
  degraded: { label: 'Degraded', swatch: 'bg-amber-600 dark:bg-amber-400', attention: 'text-amber-800 dark:text-amber-300' },
  down: { label: 'Down', swatch: 'bg-destructive', attention: 'text-destructive' },
  unknown: { label: 'Unknown', swatch: 'bg-muted-foreground' },
  maintenance: { label: 'Maintenance', swatch: 'bg-sky-700 dark:bg-sky-400' },
  paused: { label: 'Paused', swatch: 'bg-foreground/25' },
}
const LEGEND_ORDER: HealthState[] = ['down', 'degraded', 'operational', 'unknown', 'maintenance', 'paused']
const MONITOR_COUNTS = [
  ['enabled', 'Enabled'],
  ['disabled', 'Disabled'],
  ['conflicted', 'Conflicted'],
] as const

function HealthBreakdown({ counts, stale }: { counts: Record<HealthState, number>; stale: boolean }) {
  const segments = HEALTH_STATES.filter((state) => counts[state] > 0)
  return (
    <div className="space-y-3">
      {segments.length > 0 && (
        <div
          aria-hidden
          className={cn('flex h-2 gap-0.5 overflow-hidden rounded-sm bg-muted', stale && 'saturate-0')}
        >
          {segments.map((state) => (
            <span key={state} className={cn('basis-0', HEALTH[state].swatch)} style={{ flexGrow: counts[state] }} />
          ))}
        </div>
      )}
      <dl className="grid grid-cols-2 gap-x-4 gap-y-2 @lg:grid-cols-3">
        {LEGEND_ORDER.map((state) => {
          const { label, swatch, attention } = HEALTH[state]
          return (
            <div key={state} className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-0 border-b border-foreground/10 py-2">
              <dt className="inline-flex items-center gap-1.5 text-sm text-muted-foreground">
                <span aria-hidden className={cn('size-2 shrink-0 rounded-xs', stale || counts[state] === 0 ? 'bg-border' : swatch)} />
                {label}
              </dt>
              <dd
                data-testid={`health-${state}`}
                className={cn('text-sm font-semibold tabular-nums', counts[state] > 0 && !stale && attention)}
              >
                {counts[state].toLocaleString()}
              </dd>
            </div>
          )
        })}
      </dl>
    </div>
  )
}

function HealthHeadline({ counts }: { counts: Record<HealthState, number> }) {
  if (counts.down || counts.degraded) {
    return (
      <p className="flex flex-wrap items-baseline gap-x-3 text-base font-semibold tabular-nums">
        {counts.down > 0 && <span className="text-destructive">{counts.down.toLocaleString()} down</span>}
        {counts.degraded > 0 && <span className={HEALTH.degraded.attention}>{counts.degraded.toLocaleString()} degraded</span>}
      </p>
    )
  }
  const label = counts.unknown > 0
    ? `Health unknown for ${counts.unknown.toLocaleString()} ${counts.unknown === 1 ? 'monitor' : 'monitors'}`
    : counts.operational > 0 ? 'No failures reported' : 'No active health results'
  return <p className="text-base font-semibold">{label}</p>
}

export function MonitorsPanel({ canCreate }: { canCreate: boolean }) {
  const q = useQuery(monitorsSummaryQuery())
  const s = q.data
  return (
    <Panel title="Monitor health" action={<OverviewLink to="/monitors">View monitors</OverviewLink>}>
      <QueryBody query={q} label="Monitor health" loading={
        <div className="space-y-4">
          <Skeleton className="h-8 w-32" />
          <Skeleton className="h-3 w-full" />
          <Skeleton className="h-24 w-full" />
        </div>
      }>
        {s && (s.total === 0 ? (
          <EmptyState title={q.isError ? 'No monitors in the last successful response' : 'No monitors yet'}>
            <p>{canCreate ? 'Create a monitor to start tracking a service.' : 'A monitor must be created before health data can appear here.'}</p>
            {canCreate && (
              <Link to="/monitors/new" className={buttonVariants({ className: 'min-h-11' })}>
                <PlusIcon aria-hidden />
                Create monitor
              </Link>
            )}
          </EmptyState>
        ) : (
          <div className="space-y-4">
            <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
              {q.isError ? <p className="text-base font-semibold">Last reported health</p> : <HealthHeadline counts={s.by_health} />}
              <p className="text-xs text-muted-foreground tabular-nums">
                <span data-testid="monitors-total">{s.total.toLocaleString()}</span> {s.total === 1 ? 'monitor' : 'monitors'}{' '}
                <span aria-hidden>·</span> <span>This node's view</span>
              </p>
            </div>
            <HealthBreakdown counts={s.by_health} stale={q.isError} />
            <dl className="flex flex-wrap gap-x-5 gap-y-1 text-sm text-muted-foreground">
              {MONITOR_COUNTS.map(([key, label]) => (
                <div key={key} className="flex items-baseline gap-1.5">
                  <dt>{label}</dt>
                  <dd data-testid={`monitors-${key}`} className="font-medium text-foreground tabular-nums">{s[key].toLocaleString()}</dd>
                </div>
              ))}
            </dl>
          </div>
        ))}
      </QueryBody>
    </Panel>
  )
}

function NewestOpenItem({ incident, names }: { incident: IncidentResponse; names: Map<string, string | null> }) {
  const label = incident.title ?? (incident.monitor_id ? monitorLabel(names, incident.monitor_id) : incident.id.slice(0, 8))
  const id = `overview-incident-${incident.id}`
  return (
    <li>
      <Link
        to="/incidents/$id"
        params={{ id: incident.id }}
        aria-labelledby={`${id}-title`}
        aria-describedby={`${id}-meta`}
        className="group grid min-h-12 grid-cols-[minmax(0,1fr)_auto] items-center gap-3 rounded-md px-2.5 py-2.5 text-sm transition-colors hover:bg-muted/70 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring motion-reduce:transition-none"
      >
        <span className="min-w-0">
          <span id={`${id}-title`} className="block font-medium wrap-anywhere underline-offset-4 group-hover:underline">{label}</span>
          <span id={`${id}-meta`} className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1">
            {incident.kind === 'maintenance' ? <MaintenanceStatus i={incident} /> : <ImpactBadge impact={incident.impact} />}
            <time className="text-xs text-muted-foreground" dateTime={incident.opened_at} title={incident.opened_at}>
              {formatRelative(incident.opened_at)}
            </time>
          </span>
        </span>
        <ArrowRightIcon aria-hidden className="size-4 text-muted-foreground" />
      </Link>
    </li>
  )
}

export function IncidentsPanel({ withNames }: { withNames: boolean }) {
  const q = useQuery(incidentsSummaryQuery())
  const newest = useQuery(newestOpenIncidentsQuery())
  const items = newest.data?.items ?? []
  // At most three exact lookups for untitled incidents; never fetch the monitor list.
  const ids = [...new Set(items.flatMap((i) => withNames && !i.title && i.monitor_id ? [i.monitor_id] : []))]
  const lookups = useQueries({ queries: ids.map((id) => monitorQuery(id)) })
  const names = new Map(ids.map((id, n) => [id, lookups[n]?.data?.monitor.name ?? null]))
  const summary = q.data
  const impacts = summary && INCIDENT_IMPACTS.filter((impact) => summary.open.by_impact[impact] > 0)
  const confirmedEmpty = q.isSuccess && summary?.open.total === 0
  return (
    <Panel title="Open incidents" action={<OverviewLink to="/incidents">View incidents</OverviewLink>}>
      <div className="space-y-3">
        <QueryBody query={q} label="Incident counts" loading={<Skeleton className="h-5 w-32" />}>
          {summary && (
            <details className="group/counts">
              <summary className={cn(overviewLink, 'flex min-h-11 cursor-pointer list-none flex-wrap items-center justify-between gap-x-3 gap-y-1 rounded-md bg-muted/65 px-2.5 py-2 text-sm font-semibold marker:content-none [&::-webkit-details-marker]:hidden')}>
                <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  {impacts?.map((impact) => (
                    <ImpactBadge key={impact} impact={impact} count={summary.open.by_impact[impact]} muted={q.isError} />
                  ))}
                  {!q.isError && !impacts?.length && summary.open.total > 0 && (
                    <span>{summary.open.by_kind.maintenance === summary.open.total ? 'Maintenance only' : 'No impact reported'}</span>
                  )}
                  <span className="text-xs font-medium text-muted-foreground tabular-nums">
                    <span data-testid="incidents-open">{summary.open.total.toLocaleString()}</span> open
                  </span>
                </span>
                <span className="flex items-center gap-1.5 text-xs text-muted-foreground">
                  Breakdown <ChevronDownIcon aria-hidden className="size-3.5 group-open/counts:rotate-180" />
                </span>
              </summary>
              <div className="pt-3">
                <IncidentSummaryCounts summary={summary} hideTotal stale={q.isError} />
              </div>
            </details>
          )}
        </QueryBody>
        <QueryBody query={newest} label="Open incident list" loading={
          <div className="space-y-2">
            <Skeleton className="h-12 w-full" />
            <Skeleton className="h-12 w-full" />
            <Skeleton className="h-12 w-full" />
          </div>
        }>
          {newest.data && (items.length ? (
            <ul aria-label="Latest open items" className="-mx-1 divide-y divide-foreground/10">
              {items.map((i) => <NewestOpenItem key={i.id} incident={i} names={names} />)}
            </ul>
          ) : (
            <EmptyState title={
              newest.isError
                ? 'No items in the last successful list'
                : confirmedEmpty ? 'No open incidents.' : 'No items returned by the latest list.'
            }>
              <p>{confirmedEmpty ? 'Open incidents and maintenance windows appear here.' : 'The incident count and latest list refresh separately.'}</p>
            </EmptyState>
          ))}
        </QueryBody>
      </div>
    </Panel>
  )
}
