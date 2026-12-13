import { useQuery } from '@tanstack/react-query'
import { AlertTriangleIcon } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { ApiError } from '@/api/errors'
import { can, sessionQuery } from '@/auth/session'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ConsolePageHeader } from '@/components/console-page-header'
import { LivenessBadge } from '@/components/liveness-badge'
import { ProblemNotice } from '@/components/problem-notice'
import { Stat, StatGrid } from '@/components/stat'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { formatLag, formatRelative } from '@/lib/format'
import { nodeLabeler } from '@/lib/node-labels'
import { EnrollmentDialog } from './enrollment-dialog'
import { meshQuery, useRevokeNode } from './queries'
import { StandaloneNotice } from './standalone-notice'

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Card role="region" aria-label={title}>
      <CardHeader>
        <CardTitle>{title}</CardTitle>
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  )
}

function IdList({ ids, label }: { ids: string[]; label: ReturnType<typeof nodeLabeler> }) {
  if (ids.length === 0) return <p className="text-muted-foreground text-sm">None</p>
  return (
    <ul className="space-y-1 text-sm">
      {ids.map((id) => (
        <li key={id} className="font-mono wrap-anywhere">
          {id}
          {label(id) && <span className="text-muted-foreground font-sans"> ({label(id)})</span>}
        </li>
      ))}
    </ul>
  )
}

export function MeshPage() {
  const { data: session } = useQuery(sessionQuery)
  const query = useQuery(meshQuery())
  const revoke = useRevokeNode()
  const [enrolling, setEnrolling] = useState(false)
  const [target, setTarget] = useState<{ id: string; name: string } | null>(null)
  const [reason, setReason] = useState('')
  const [actionError, setActionError] = useState<unknown>(null)

  const header = <ConsolePageHeader
    title="Mesh"
    description="Inspect peer connectivity and mesh membership."
    actions={query.data && session && can(session, 'mesh:write') && (
      <Button className="max-md:min-h-11" onClick={() => setEnrolling(true)}>Add node</Button>
    )}
  />
  if (query.isPending) return <>{header}<Skeleton className="h-60 w-full" /></>
  if (query.isError && !query.data) {
    return (
      <>
        {header}
        {query.error instanceof ApiError && query.error.code === 'mesh-not-managed' ? <StandaloneNotice /> : <ProblemNotice error={query.error} />}
      </>
    )
  }

  const mesh = query.data!
  const m = mesh.membership
  const canWrite = !!session && can(session, 'mesh:write')
  const label = nodeLabeler([...(m?.authorized_members ?? []), ...(m?.reachable_peers ?? []), ...mesh.peers])

  async function doRevoke() {
    if (!target) return
    setActionError(null)
    try {
      await revoke.mutateAsync({ id: target.id, reason: reason.trim() })
    } catch (e) {
      setActionError(e)
    }
  }

  const selfRevoke = actionError instanceof ApiError && actionError.code === 'self-revocation'
  const notManaged = actionError instanceof ApiError && actionError.code === 'mesh-not-managed'

  return (
    <div className="space-y-4">
      {header}

      {query.isError && <ProblemNotice error={query.error} />}
      {mesh.local_isolated && (
        <Alert variant="destructive">
          <AlertTriangleIcon />
          <AlertTitle>This node is isolated</AlertTitle>
          <AlertDescription>This node's storage reads are failing, so peer liveness is frozen and what you see here may be out of date.</AlertDescription>
        </Alert>
      )}
      {notManaged ? (
        <StandaloneNotice />
      ) : selfRevoke ? (
        <Alert variant="destructive">
          <AlertTitle>A node can't revoke itself</AlertTitle>
          <AlertDescription>Revoke it from another node in the mesh.</AlertDescription>
        </Alert>
      ) : (
        actionError != null && <ProblemNotice error={actionError} />
      )}

      <Section title="Peers">
        <Table scrollLabel="Peer connectivity">
          <TableHeader>
            <TableRow>
              <TableHead>Name</TableHead>
              <TableHead>Region</TableHead>
              <TableHead>Liveness</TableHead>
              <TableHead>Version</TableHead>
              <TableHead>Ready</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {mesh.peers.map((p) => (
              <TableRow key={p.id}>
                <TableCell className="min-w-36 whitespace-normal wrap-anywhere" title={p.id}>
                  {label(p.id, p.name)}
                  {p.id === mesh.local_node_id && <Badge variant="outline" className="ml-2">local</Badge>}
                </TableCell>
                <TableCell>{p.region}</TableCell>
                <TableCell>
                  <LivenessBadge liveness={p.liveness} />
                </TableCell>
                <TableCell className="font-mono">{p.app_version}</TableCell>
                <TableCell>{p.ready == null ? '—' : p.ready ? 'yes' : 'no'}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Section>

      {m ? (
        <>
          <Section title="Authorized members">
            <Table scrollLabel="Member roles and actions">
              <TableHeader>
                <TableRow>
                  <TableHead>Name</TableHead>
                  <TableHead>Role</TableHead>
                  {canWrite && <TableHead className="w-24" />}
                </TableRow>
              </TableHeader>
              <TableBody>
                {m.authorized_members.map((x) => (
                  <TableRow key={x.node_id}>
                    <TableCell className="whitespace-normal wrap-anywhere" title={x.node_id}>{label(x.node_id, x.name)}</TableCell>
                    <TableCell>{x.role}</TableCell>
                    {canWrite && (
                      <TableCell>
                        <Button
                          variant="outline"
                          size="sm"
                          aria-label={`Revoke ${label(x.node_id, x.name)}`}
                          disabled={x.node_id === mesh.local_node_id}
                          title={x.node_id === mesh.local_node_id ? "This node can't revoke itself" : undefined}
                          onClick={() => {
                            setActionError(null)
                            setReason('')
                            setTarget({ id: x.node_id, name: x.name })
                          }}
                        >
                          Revoke
                        </Button>
                      </TableCell>
                    )}
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </Section>
          <Section title="Revoked">
            <IdList ids={m.revoked} label={label} />
          </Section>
          <Section title="Reachable peers">
            {m.reachable_peers.length === 0 ? (
              <p className="text-muted-foreground text-sm">None</p>
            ) : (
              <Table scrollLabel="Peer verification">
                <TableHeader>
                  <TableRow>
                    <TableHead>Name</TableHead>
                    <TableHead>Role</TableHead>
                    <TableHead>Authority</TableHead>
                    <TableHead>Verified</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {m.reachable_peers.map((p) => (
                    <TableRow key={p.node_id}>
                      <TableCell className="min-w-36 whitespace-normal wrap-anywhere" title={p.node_id}>{label(p.node_id, p.name)}</TableCell>
                      <TableCell>{p.role}</TableCell>
                      <TableCell>{p.authority ? 'yes' : 'no'}</TableCell>
                      <TableCell>{formatRelative(p.verified_at)}</TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            )}
          </Section>
          <Section title="Replication peers">
            <IdList ids={m.replication_peers} label={label} />
          </Section>
          <Section title="API replicas">
            <IdList ids={m.api_replicas} label={label} />
          </Section>
          <Section title="Workers">
            <IdList ids={m.workers} label={label} />
          </Section>
          <p className="text-muted-foreground text-sm">
            {m.authority ? 'This node is a membership authority.' : 'This node is not a membership authority.'}
            {m.database_members != null && ` Database members: ${m.database_members}.`}
          </p>
        </>
      ) : (
        <StandaloneNotice />
      )}

      {mesh.transport && (
        <Section title="Replication transport">
          <StatGrid>
            <Stat label="Members" value={mesh.transport.members ?? '—'} />
            <Stat label="Replication lag p99" value={formatLag(mesh.transport.p99_lag_seconds)} />
            <Stat label="Gaps" value={mesh.transport.gaps ?? '—'} />
            <Stat label="Queue" value={mesh.transport.queue_size ?? '—'} />
          </StatGrid>
          <p className="text-muted-foreground mt-2 text-xs">Observed {formatRelative(mesh.transport.observed_at)}</p>
        </Section>
      )}

      <EnrollmentDialog open={enrolling} onOpenChange={setEnrolling} />
      <ConfirmDialog
        open={target !== null}
        onOpenChange={(o) => !o && setTarget(null)}
        title={`Revoke ${target?.name ?? 'node'}?`}
        confirmLabel="Revoke node"
        destructive
        onConfirm={doRevoke}
        body={
          <div className="space-y-3">
            <p className="font-mono text-xs wrap-anywhere">{target?.id}</p>
            <p>The node loses access to the mesh. This cannot be undone.</p>
            <div className="space-y-1.5">
              <Label htmlFor="revoke-reason">Reason</Label>
              <Input id="revoke-reason" value={reason} onChange={(e) => setReason(e.target.value)} />
            </div>
          </div>
        }
      />
    </div>
  )
}
