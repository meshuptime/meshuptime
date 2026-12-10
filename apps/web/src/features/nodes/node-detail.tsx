import { useQuery } from '@tanstack/react-query'
import { ServerIcon } from 'lucide-react'
import type { ReactNode } from 'react'
import { ApiError } from '@/api/errors'
import { CollectionFailure, CollectionState, StaleCollectionNotice } from '@/components/collection-state'
import { ConsoleBackLink, ConsolePageHeader } from '@/components/console-page-header'
import { LivenessBadge } from '@/components/liveness-badge'
import { LocalTime } from '@/components/local-time'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'
import { nodeQuery } from './queries'

function Row({ label, value, mono }: { label: string; value: ReactNode; mono?: boolean }) {
  return (
    <div className="grid gap-x-4 gap-y-1 px-4 py-3 text-sm sm:grid-cols-[9rem_minmax(0,1fr)]">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className={cn('wrap-anywhere', mono && 'font-mono text-xs leading-5')}>{value}</dd>
    </div>
  )
}

function DetailSection({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return (
    <section aria-labelledby={id} className="min-w-0 rounded-lg border bg-card">
      <h2 id={id} className="border-b bg-muted/45 px-4 py-3 text-sm font-semibold">{title}</h2>
      <dl className="divide-y">{children}</dl>
    </section>
  )
}

export function NodeDetail({ id }: { id: string }) {
  const query = useQuery(nodeQuery(id))
  const node = query.data
  const labels = Object.entries(node?.labels ?? {})
  const missing = query.error instanceof ApiError && query.error.status === 404
  const retry = { reload: () => void query.refetch(), fetching: query.isFetching }

  return (
    <>
      <ConsolePageHeader
        title={node?.name ?? 'Node details'}
        back={<ConsoleBackLink to="/nodes">Back to nodes</ConsoleBackLink>}
        meta={node && (
          <>
            <LivenessBadge liveness={node.liveness} />
            {node.local && <Badge variant="outline" className="text-muted-foreground">local</Badge>}
          </>
        )}
      />
      {query.isPending ? (
        <div role="status">
          <span className="sr-only">Loading node details</span>
          <Skeleton aria-hidden className="h-40 w-full motion-reduce:animate-none" />
        </div>
      ) : !node ? (
        missing ? (
          <CollectionState
            title="Node not found"
            description="This node isn’t registered in the serving node’s replica."
            icon={ServerIcon}
          />
        ) : <CollectionFailure title="Couldn’t load node details" error={query.error} {...retry} />
      ) : (
        <div className="@container space-y-3">
          {query.isError && <StaleCollectionNotice updatedAt={query.dataUpdatedAt} {...retry} />}
          <div className="grid items-start gap-4 @4xl:grid-cols-2">
            <DetailSection id="node-identity" title="Identity">
              <Row label="Node ID" value={node.id} mono />
              <Row label="Region" value={node.region || '—'} />
              <Row label="Deployment" value={node.deployment_id || '—'} mono />
              <Row label="Location" value={node.geo ? `${node.geo.lat}, ${node.geo.lon}` : '—'} />
              <Row label="Labels" value={labels.length ? labels.map(([k, v]) => <div key={k}>{`${k}=${v}`}</div>) : '—'} mono />
              {node.corrosion_actor_id && <Row label="Corrosion actor" value={node.corrosion_actor_id} mono />}
            </DetailSection>
            <DetailSection id="node-runtime" title="Runtime">
              <Row label="Roles" value={node.roles.join(', ') || '—'} />
              <Row label="Capabilities" value={node.capabilities.join(', ') || '—'} />
              <Row label="Capacity" value={node.capacity} />
              <Row label="App version" value={node.app_version} mono />
              <Row label="Schema version" value={node.schema_version} mono />
              <Row label="Registered" value={<LocalTime iso={node.registered_at} />} />
              <Row label="Updated" value={<LocalTime iso={node.updated_at} />} />
            </DetailSection>
          </div>
        </div>
      )}
    </>
  )
}
