import { useQuery, type UseQueryResult } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { TriangleAlertIcon } from 'lucide-react'
import type { ReactNode } from 'react'
import type { components } from '@/api/schema'
import { can, sessionQuery, type Scope } from '@/auth/session'
import { ConsolePageHeader } from '@/components/console-page-header'
import { LivenessBadge } from '@/components/liveness-badge'
import { Stat, StatGrid } from '@/components/stat'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { announcementsSummaryQuery } from '@/features/announcements/queries'
import { OverallBadge } from '@/features/status-pages/overall'
import { statusPagesSummaryQuery } from '@/features/status-pages/queries'
import { OVERALLS } from '@/features/status-pages/search'
import { healthQuery } from '@/features/system/queries'
import { formatDuration, formatLag, formatRelative } from '@/lib/format'
import { nodeLabeler } from '@/lib/node-labels'
import { cn } from '@/lib/utils'
import { EmptyState, OverviewLink, overviewLink, Panel, QueryBody } from './overview-panel'
import { meshQuery, recentAuditQuery } from './queries'
import { IncidentsPanel, MonitorsPanel } from './triage'

type HealthResult = components['schemas']['HealthResponse']
type MeshResult = components['schemas']['MeshResponse']

function PanelRow({ split, children }: { split: boolean; children: ReactNode }) {
  return (
    <div className={cn(
      'grid rounded-lg border bg-card text-card-foreground',
      split && 'divide-y @3xl:grid-cols-[minmax(0,7fr)_minmax(0,5fr)] @3xl:divide-x @3xl:divide-y-0',
    )}>
      {children}
    </div>
  )
}

function SystemPanel({ query }: { query: UseQueryResult<HealthResult> }) {
  const h = query.data
  return (
    <Panel title="System" level={3} grouped action={<OverviewLink to="/system">View system</OverviewLink>}>
      <QueryBody query={query} label="System health">
        {h && (
          <div className="space-y-3">
            <dl className="divide-y">
              <div className="flex justify-between gap-3 py-2 text-sm">
                <dt className="text-muted-foreground">Health</dt>
                <dd><Badge variant={h.status === 'ok' ? 'secondary' : 'destructive'}>{h.status === 'ok' ? 'OK' : 'Degraded'}</Badge></dd>
              </div>
              <div className="flex justify-between gap-3 py-2 text-sm">
                <dt className="text-muted-foreground">Readiness</dt>
                <dd>{h.readiness.ready ? 'Ready' : 'Not ready'}</dd>
              </div>
              <div className="flex justify-between gap-3 py-2 text-sm">
                <dt className="text-muted-foreground">Node uptime</dt>
                <dd className="tabular-nums">{formatDuration(h.process.uptime_seconds)}</dd>
              </div>
            </dl>
            {h.monitoring.status === 'not_running' && (
              <p className="text-sm text-muted-foreground">
                This node doesn't run checks. Monitor health comes from the nodes that do.
              </p>
            )}
          </div>
        )}
      </QueryBody>
    </Panel>
  )
}

function MeshPanel({ query, health }: { query: UseQueryResult<MeshResult>; health?: UseQueryResult<HealthResult> }) {
  const mesh = query.data
  const repl = mesh?.transport ?? (health?.isError ? undefined : health?.data?.replication)
  // Don't let the abbreviated list hide a failing peer behind healthy members.
  const peerPriority = (peer: MeshResult['peers'][number]) => {
    if (peer.liveness === 'down') return 0
    if (peer.liveness === 'suspect') return 1
    if (peer.liveness === 'unknown') return 2
    return peer.id === mesh?.local_node_id ? 3 : 4
  }
  const label = nodeLabeler(mesh?.peers ?? [])
  const peers = mesh?.peers.toSorted((a, b) => peerPriority(a) - peerPriority(b)).slice(0, 5)
  return (
    <Panel title="Mesh" level={3} grouped action={<OverviewLink to="/mesh">View mesh</OverviewLink>}>
      <QueryBody query={query} label="Mesh data">
        {mesh && (
          <div className="space-y-4">
            {peers?.length ? (
              <ul className="divide-y divide-foreground/10">
                {peers.map((p) => (
                  <li key={p.id} className="flex items-center justify-between gap-3 py-2 text-sm">
                    <span className="flex min-w-0 flex-wrap items-baseline gap-x-2 wrap-anywhere">
                      <span className="font-medium" title={p.id}>{label(p.id)}</span>
                      {p.region && <span className="text-xs text-muted-foreground">{p.region}</span>}
                    </span>
                    <LivenessBadge liveness={p.liveness} />
                  </li>
                ))}
              </ul>
            ) : <p className="text-sm text-muted-foreground">No mesh members reported.</p>}
            {mesh.peers.length > 5 && <p className="text-xs text-muted-foreground">Showing 5 of {mesh.peers.length} reported members.</p>}
            {repl ? (
              <StatGrid className="border-t border-foreground/10 pt-3">
                <Stat label="Replication lag p99" value={formatLag(repl.p99_lag_seconds)} id="repl-lag" />
                <Stat label="Gaps" value={repl.gaps ?? '—'} id="repl-gaps" />
                <Stat label="Queue" value={repl.queue_size ?? '—'} id="repl-queue" />
              </StatGrid>
            ) : <p className="text-xs text-muted-foreground">No replication metrics reported.</p>}
          </div>
        )}
      </QueryBody>
    </Panel>
  )
}

function StatusPagesPanel() {
  const q = useQuery(statusPagesSummaryQuery())
  const s = q.data
  return (
    <Panel level={3} grouped title={<Link to="/status-pages" className={overviewLink}>Status pages</Link>}>
      <QueryBody query={q} label="Status page counts">
        {s && (
          <div className="space-y-4">
            <StatGrid compact>
              <Stat label="Published" value={s.published} id="sp-card-published" />
              <Stat label="Drafts" value={s.drafts} id="sp-card-drafts" />
              <Link to="/status-pages" search={{ conflicted: true }} className={cn(overviewLink, 'min-h-11')}>
                <Stat label="Conflicted" value={s.conflicted} id="sp-card-conflicted" />
              </Link>
              <Stat label="With problems" value={s.with_problems} id="sp-card-problems" />
              <Stat label="Limit" value={s.max} id="sp-card-max" />
            </StatGrid>
            <ul className="flex flex-wrap gap-x-3 gap-y-2">
              {OVERALLS.map((o) => (
                <li key={o} className="flex items-center gap-1.5 text-sm">
                  <OverallBadge state={o} muted={s.by_overall[o] === 0 || q.isError} />
                  <span className={cn('font-semibold tabular-nums', s.by_overall[o] === 0 && 'text-muted-foreground')} data-testid={`sp-card-overall-${o}`}>
                    {s.by_overall[o]}
                  </span>
                </li>
              ))}
            </ul>
            <p className="text-xs text-muted-foreground">
              Overall states count only the pages this node has computed; a page just written appears after the next pass.
            </p>
          </div>
        )}
      </QueryBody>
    </Panel>
  )
}

const ANNOUNCEMENT_STATES = [
  { state: 'active', label: 'Active' },
  { state: 'scheduled', label: 'Scheduled' },
  { state: 'draft', label: 'Draft' },
] as const

function AnnouncementsPanel() {
  const q = useQuery(announcementsSummaryQuery())
  const s = q.data
  return (
    <Panel level={3} grouped title={<Link to="/announcements" className={overviewLink}>Announcements</Link>}>
      <QueryBody query={q} label="Announcement counts">
        {s && (
          <StatGrid compact>
            {ANNOUNCEMENT_STATES.map(({ state, label }) => (
              <Link key={state} to="/announcements" search={{ state: [state] }} className={cn(overviewLink, 'min-h-11')}>
                <Stat label={label} value={s[state]} id={`an-card-${state}`} />
              </Link>
            ))}
          </StatGrid>
        )}
      </QueryBody>
    </Panel>
  )
}

function ActivityPanel() {
  const q = useQuery(recentAuditQuery())
  return (
    <Panel level={3} title="Recent activity" action={<OverviewLink to="/audit">View audit log</OverviewLink>}>
      <QueryBody query={q} label="Recent activity">
        {q.data?.items.length ? (
          <ul className="divide-y divide-foreground/10">
            {q.data.items.map((e) => (
              <li key={e.id} className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 py-2 text-sm">
                <span className="min-w-0 wrap-anywhere">
                  <span className="font-mono">{e.action}</span>{' '}
                  <span className="text-muted-foreground">
                    by {e.actor_label ?? e.actor} on {e.target.kind}
                    {e.target.label ? ` ${e.target.label}` : ''}
                  </span>
                </span>
                <time className="shrink-0 text-xs text-muted-foreground" dateTime={e.occurred_at} title={e.occurred_at}>
                  {formatRelative(e.occurred_at)}
                </time>
              </li>
            ))}
          </ul>
        ) : <EmptyState title={q.isError ? 'No activity in the last successful response' : 'No activity yet.'} />}
      </QueryBody>
    </Panel>
  )
}

/** Sections render only for scopes the session holds; hidden sections fire no query. */
export function OverviewPage() {
  const { data: session } = useQuery(sessionQuery)
  const has = (scope: Scope) => !!session && can(session, scope)
  const monitors = has('monitors:read')
  const incidents = has('incidents:read')
  const withMesh = has('mesh:read')
  const withSystem = has('system:read')
  const pages = has('status_pages:read')
  const announcements = has('announcements:read')
  const audit = has('audit:read')
  const mesh = useQuery(meshQuery(withMesh))
  const health = useQuery(healthQuery(withSystem))
  // A disabled query may still hold cached data; never use it without the matching scope.
  const meshIsolation = withMesh ? mesh.data?.local_isolated : undefined
  const isolated = meshIsolation ?? (withSystem ? health.data?.mesh.local_isolated : undefined)
  const isolationStale = meshIsolation !== undefined ? mesh.isError : health.isError
  const notReady = withSystem && !health.isError && health.data?.readiness.ready === false
  const hasOverview = monitors || incidents || withMesh || withSystem || pages || announcements || audit

  return (
    <div className="@container space-y-6" aria-labelledby="overview-title">
      <ConsolePageHeader id="overview-title" title="Overview" description="Monitor health, open incidents, and mesh status." />
      {session && !hasOverview && (
        <EmptyState title="No Overview data available to this account">
          <p>Use the navigation to open the sections you can access. Ask an administrator if you need monitoring access.</p>
        </EmptyState>
      )}
      {(isolated || notReady) && (
        <Alert className="border-amber-500/40 bg-amber-500/8 text-foreground">
          <TriangleAlertIcon className="text-amber-800 dark:text-amber-300" />
          <AlertTitle>
            {isolated ? (isolationStale ? 'Last reported: local node was isolated' : 'Local node is isolated') : 'Serving node is not ready'}
          </AlertTitle>
          <AlertDescription>
            {isolated
              ? 'Peer liveness can be out of date when this node cannot read local storage.'
              : 'This node is not ready to serve normal traffic. Check its readiness details in System.'}
          </AlertDescription>
        </Alert>
      )}
      {(monitors || incidents) && (
        <div className={cn('grid gap-4', monitors && incidents && '@2xl:grid-cols-[minmax(0,6fr)_minmax(0,5fr)]')}>
          {monitors && <MonitorsPanel canCreate={has('monitors:write')} />}
          {incidents && <IncidentsPanel withNames={monitors} />}
        </div>
      )}
      {(withMesh || withSystem) && (
        <section aria-labelledby="overview-infrastructure-title" className="space-y-3">
          <h2 id="overview-infrastructure-title" className="text-lg font-semibold tracking-tight">Infrastructure</h2>
          <PanelRow split={withMesh && withSystem}>
            {withMesh && <MeshPanel query={mesh} health={withSystem ? health : undefined} />}
            {withSystem && <SystemPanel query={health} />}
          </PanelRow>
        </section>
      )}
      {(pages || announcements || audit) && (
        <section aria-labelledby="overview-publishing-title" className="space-y-3">
          <h2 id="overview-publishing-title" className="text-lg font-semibold tracking-tight">
            {audit ? (pages || announcements ? 'Publishing and activity' : 'Activity') : 'Publishing'}
          </h2>
          {(pages || announcements) && (
            <PanelRow split={pages && announcements}>
              {pages && <StatusPagesPanel />}
              {announcements && <AnnouncementsPanel />}
            </PanelRow>
          )}
          {audit && <ActivityPanel />}
        </section>
      )}
    </div>
  )
}
