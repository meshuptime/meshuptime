import { useQuery } from '@tanstack/react-query'
import { ProblemNotice } from '@/components/problem-notice'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { formatDuration, formatRelative } from '@/lib/format'
import { healthQuery, systemQuery } from './queries'

function Row({ label, value }: { label: string; value: React.ReactNode }) {
  return (
    <div className="flex justify-between gap-4 py-1.5 text-sm">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="text-right font-mono">{value}</dd>
    </div>
  )
}

export function SystemPage() {
  const sys = useQuery(systemQuery())
  const health = useQuery(healthQuery())
  const s = sys.data
  const h = health.data
  return (
    <div className="grid gap-4 lg:grid-cols-2">
      <Card>
        <CardHeader>
          <CardTitle>This node</CardTitle>
        </CardHeader>
        <CardContent>
          {sys.isError ? (
            <ProblemNotice error={sys.error} />
          ) : !s ? (
            <Skeleton className="h-40 w-full" />
          ) : (
            <dl className="divide-y">
              <Row label="Name" value={s.node_name} />
              <Row label="Node id" value={s.node_id} />
              <Row label="Region" value={s.region} />
              <Row label="Mesh mode" value={s.mesh_mode} />
              <Row label="Version" value={s.app_version} />
              <Row label="Git SHA" value={s.git_sha} />
              <Row label="Schema version" value={s.schema_version} />
              <Row label="Corrosion version" value={s.corrosion_version} />
              <Row label="Started" value={formatRelative(s.started_at)} />
              <Row label="Uptime" value={formatDuration(s.uptime_seconds)} />
            </dl>
          )}
        </CardContent>
      </Card>
      <Card>
        <CardHeader>
          <CardTitle>Health</CardTitle>
        </CardHeader>
        <CardContent>
          {health.isError ? (
            <ProblemNotice error={health.error} />
          ) : !h ? (
            <Skeleton className="h-40 w-full" />
          ) : (
            <dl className="divide-y">
              <Row label="Status" value={<Badge variant={h.status === 'ok' ? 'secondary' : 'destructive'}>{h.status}</Badge>} />
              <Row label="Ready" value={String(h.readiness.ready)} />
              <Row label="Local read" value={h.readiness.local_read_ok ? 'ok' : 'failing'} />
              <Row label="Local write" value={h.readiness.local_write_ok ? 'ok' : 'failing'} />
              <Row label="Schema" value={h.readiness.schema_ok ? 'ok' : 'mismatch'} />
              <Row label="Warm-up" value={h.readiness.warmup} />
              <Row label="Shutting down" value={String(h.readiness.shutting_down)} />
              <Row label="Monitoring" value={h.monitoring.status === 'not_running' ? 'not running' : h.monitoring.status} />
              <Row label="Mesh peers" value={`${h.mesh.peers} (${h.mesh.alive} alive, ${h.mesh.suspect} suspect, ${h.mesh.down} down)`} />
              {h.replication && (
                <>
                  <Row label="Replication members" value={h.replication.members ?? '—'} />
                  <Row label="Replication gaps" value={h.replication.gaps ?? '—'} />
                  <Row label="Replication lag p99" value={h.replication.p99_lag_seconds == null ? '—' : `${h.replication.p99_lag_seconds} s`} />
                  <Row label="Replication queue" value={h.replication.queue_size ?? '—'} />
                </>
              )}
            </dl>
          )}
        </CardContent>
      </Card>
      <p className="text-sm lg:col-span-2">
        <a className="text-primary underline underline-offset-4" href="/docs">
          API documentation
        </a>
      </p>
    </div>
  )
}
