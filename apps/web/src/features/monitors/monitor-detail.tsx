import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useState } from 'react'
import { toast } from 'sonner'
import { ApiError } from '@/api/errors'
import { can, sessionQuery } from '@/auth/session'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ConsoleBackLink, ConsolePageHeader } from '@/components/console-page-header'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { ConflictsBanner } from './conflicts-banner'
import { HealthCard } from './health-card'
import { HeartbeatTokenDialog } from './heartbeat-token-dialog'
import { MonitorForm } from './monitor-form'
import { MonitorIncidents } from './monitor-incidents'
import { ObservationsCard } from './observations'
import { UptimeCard } from './uptime-card'
import { refreshMonitorViews, useDeleteMonitor, useIssueHeartbeatToken, useMonitor, useSaveMonitor } from './queries'
import { Revisions } from './revisions'
import { ScheduleCard } from './schedule-card'
import { fromResponse, HEALTH_RULE_LABELS, isOneRunner, type MonitorResponse, type MonitorWrite, toWriteBody } from './schema'

function Row({ label, value }: { label: string; value: React.ReactNode }) {
  return (
    <div className="flex justify-between gap-4 py-1.5 text-sm">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="text-right font-mono break-all">{value}</dd>
    </div>
  )
}

function checkRows(c: NonNullable<MonitorResponse['check']>): [string, React.ReactNode][] {
  switch (c.type) {
    case 'http':
      return [
        ['URL', c.url],
        ['Method', (c.method ?? 'get').toUpperCase()],
        ['Expected status', c.expected_status?.length ? c.expected_status.join(', ') : '200–399'],
        ['Body contains', c.body_contains || '—'],
        ['Headers', c.headers && Object.keys(c.headers).length ? Object.entries(c.headers).map(([k, v]) => `${k}: ${v}`).join('\n') : '—'],
        ['Follow redirects', (c.follow_redirects ?? true) ? 'yes' : 'no'],
      ]
    case 'tcp':
      return [['Host', c.host], ['Port', c.port]]
    case 'dns':
      return [['Record name', c.name], ['Record type', c.record_type.toUpperCase()], ['Expected', c.expected?.length ? c.expected.join(', ') : 'any']]
    case 'tls':
      return [['Host', c.host], ['Port', c.port], ['Minimum days remaining', c.min_days_remaining]]
    case 'heartbeat':
      return [['Grace', `${c.grace_seconds}s`]]
  }
}

function policyText(p: MonitorResponse['policy']): string {
  if (!p) return '—'
  if (p.mode === 'round_robin') return 'one node, rotating'
  if (p.mode === 'single') return 'one node, always the same'
  if (p.mode === 'all_eligible') return 'every eligible node'
  if (p.mode === 'regions') return `${p.per_region} per region in ${p.regions.join(', ') || '(none)'}`
  return `${p.replicas} replicas`
}

function healthText(h: MonitorResponse['health'], policy: MonitorResponse['policy']): string {
  if (!h) return '—'
  const fresh = h.freshness_seconds != null ? `${h.freshness_seconds}s` : 'default'
  // One node runs each window: health follows the newest run, so the rule and min fresh do not apply.
  if (isOneRunner(policy?.mode)) {
    return `Newest run; fail after ${h.fail_after}, recover after ${h.recover_after}, freshness ${fresh}`
  }
  const rule = HEALTH_RULE_LABELS[h.rule ?? 'majority'] ?? h.rule
  const regions = h.regions?.length ? ` (${h.regions.join(', ')})` : ''
  return `${rule}${regions}; fail after ${h.fail_after}, recover after ${h.recover_after}, min ${h.min_fresh} fresh, freshness ${fresh}`
}

function DeletedNotice() {
  return (
    <>
      <MonitorDetailHeader />
      <Alert><AlertTitle>This monitor was deleted</AlertTitle></Alert>
    </>
  )
}

function MonitorDetailHeader() {
  return <ConsolePageHeader title="Monitor details" back={<ConsoleBackLink to="/monitors">Back to monitors</ConsoleBackLink>} />
}

function isDeleted(e: unknown): boolean {
  return e instanceof ApiError && e.code === 'monitor-deleted'
}

export function MonitorDetail({ id }: { id: string }) {
  const navigate = useNavigate()
  const qc = useQueryClient()
  const { data: session } = useQuery(sessionQuery)
  const query = useMonitor(id)
  const save = useSaveMonitor()
  const del = useDeleteMonitor()
  const issue = useIssueHeartbeatToken()
  const [editing, setEditing] = useState(false)
  // The ETag the open edit form was based on; a background refetch must not replace it.
  const [editEtag, setEditEtag] = useState<string | null>(null)
  const [confirming, setConfirming] = useState(false)
  const [confirmingToken, setConfirmingToken] = useState(false)
  // The one-time token lives only here; the mutation result is reset straight after.
  const [issued, setIssued] = useState<{ token: string; ping_path: string } | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)

  if (query.isPending) return <><MonitorDetailHeader /><Skeleton className="h-60 w-full" /></>
  if (query.isError && !query.data) return isDeleted(query.error) ? <DeletedNotice /> : <><MonitorDetailHeader /><ProblemNotice error={query.error} /></>
  if (isDeleted(query.error)) return <DeletedNotice />

  const { monitor, etag } = query.data!
  if (monitor.status === 'deleted' || isDeleted(actionError)) return <DeletedNotice />

  const current = fromResponse(monitor)
  const heartbeat = monitor.check?.type === 'heartbeat'
  const readOnly = monitor.read_only || monitor.status !== 'active' || !current
  const canWrite = !!session && can(session, 'monitors:write') && !readOnly

  async function put(body: MonitorWrite, ifMatch: string) {
    setActionError(null)
    try {
      await save.mutateAsync({ id, etag: ifMatch, body: toWriteBody(body) })
      setEditing(false)
      setEditEtag(null)
      toast.success('Monitor saved')
    } catch (e) {
      setActionError(e)
    }
  }

  async function reload() {
    setActionError(null)
    setEditing(false)
    setEditEtag(null)
    await refreshMonitorViews(qc)
  }

  async function remove() {
    setActionError(null)
    try {
      await del.mutateAsync({ id, etag })
      await navigate({ to: '/monitors' })
    } catch (e) {
      setActionError(e)
    }
  }

  async function issueToken() {
    setActionError(null)
    try {
      const res = await issue.mutateAsync(id)
      setIssued({ token: res.token, ping_path: res.ping_path })
      issue.reset()
    } catch (e) {
      setActionError(e)
    }
  }

  const stale = actionError instanceof ApiError && actionError.code === 'precondition-failed'
  const invalid = actionError instanceof ApiError && actionError.code === 'validation-failed' ? actionError : null
  // With the form open, field errors land on its fields; otherwise show them here.
  const formError = editing ? invalid : null
  const otherError = actionError && !stale && !formError ? actionError : null

  return (
    <div className="space-y-4">
      <ConsolePageHeader
        title={monitor.name ?? monitor.id}
        back={<ConsoleBackLink to="/monitors">Back to monitors</ConsoleBackLink>}
        meta={
          <>
            {monitor.check && <Badge variant="outline">{monitor.check.type}</Badge>}
            {monitor.status !== 'active' && <Badge variant="destructive">{monitor.status}</Badge>}
            {monitor.enabled === false && <Badge variant="secondary">disabled</Badge>}
          </>
        }
        actions={canWrite && !editing && (
          <>
            <Button variant="outline" onClick={() => {
                setEditEtag(etag)
                setEditing(true)
              }}>
              Edit
            </Button>
            {monitor.check?.type === 'heartbeat' && (
              <Button variant="outline" onClick={() => setConfirmingToken(true)}>
                Issue ping token
              </Button>
            )}
            <Button variant="destructive" onClick={() => setConfirming(true)}>
              Delete
            </Button>
          </>
        )}
      />

      {readOnly && (
        <Alert>
          <AlertTitle>This monitor is read-only on this node</AlertTitle>
          <AlertDescription>
            {monitor.unreadable_reason ?? 'Its configuration was written by a newer version, or cannot be read here.'}
          </AlertDescription>
        </Alert>
      )}

      {stale && (
        <Alert variant="destructive">
          <AlertTitle>This monitor changed elsewhere</AlertTitle>
          <AlertDescription>
            <p>Your change was not saved. Reload to see the latest configuration, then edit again.</p>
            <Button className="mt-2" size="sm" variant="outline" onClick={() => void reload()}>
              Reload
            </Button>
          </AlertDescription>
        </Alert>
      )}
      {query.isError && <ProblemNotice error={query.error} />}
      {otherError !== null && <ProblemNotice error={otherError} />}
      {invalid && !formError && invalid.fieldErrors.length > 0 && (
        <ul className="text-destructive list-disc pl-5 text-sm">
          {invalid.fieldErrors.map((f) => (
            <li key={`${f.field}:${f.message}`}>
              <span className="font-mono">{f.field}</span>: {f.message}
            </li>
          ))}
        </ul>
      )}

      <ConflictsBanner
        monitor={monitor}
        current={current}
        canWrite={canWrite}
        pending={save.isPending}
        onChoose={(spec) => void put(spec, etag)}
      />

      {monitor.status === 'active' && (
        <>
          <HealthCard id={id} />
          <UptimeCard id={id} />
          <ObservationsCard id={id} />
        </>
      )}

      <MonitorIncidents id={id} name={monitor.name ?? monitor.id} />

      <Card>
        <CardHeader>
          <CardTitle>Configuration</CardTitle>
        </CardHeader>
        <CardContent>
          {editing && current ? (
            <MonitorForm
              initial={current}
              submitLabel="Save changes"
              pending={save.isPending}
              error={formError}
              onSubmit={(body) => void put(body, editEtag ?? etag)}
              onCancel={() => {
                setEditing(false)
                setEditEtag(null)
                setActionError(null)
              }}
            />
          ) : (
            <dl className="divide-y">
              {monitor.check && checkRows(monitor.check).map(([k, v]) => <Row key={k} label={k} value={v} />)}
              {monitor.interval_seconds != null && <Row label="Interval" value={`${monitor.interval_seconds}s`} />}
              {monitor.timeout_ms != null && <Row label="Timeout" value={`${monitor.timeout_ms} ms`} />}
              {/* Heartbeat monitors are pinged, not checked: no node runs their windows. */}
              {monitor.check && !heartbeat && <Row label="Run on" value={policyText(monitor.policy)} />}
              {monitor.check && <Row label="Health policy" value={healthText(monitor.health, monitor.policy)} />}
              <Row label="Revision" value={monitor.revision.id} />
            </dl>
          )}
        </CardContent>
      </Card>

      {monitor.status === 'active' && !heartbeat && <ScheduleCard id={id} />}

      <Card>
        <CardHeader>
          <CardTitle>Revisions</CardTitle>
        </CardHeader>
        <CardContent>
          <Revisions id={id} />
        </CardContent>
      </Card>

      <ConfirmDialog
        open={confirmingToken}
        onOpenChange={setConfirmingToken}
        title="Issue a new ping token?"
        body="The previous token stops working once the new one replicates. Update the job that pings this monitor with the new token."
        confirmLabel="Issue token"
        onConfirm={issueToken}
      />
      {issued && <HeartbeatTokenDialog token={issued.token} pingPath={issued.ping_path} onDone={() => setIssued(null)} />}

      <ConfirmDialog
        open={confirming}
        onOpenChange={setConfirming}
        title="Delete this monitor?"
        body={`“${monitor.name ?? monitor.id}” will be deleted. Its revision history stays available to other nodes.`}
        confirmLabel="Delete monitor"
        destructive
        onConfirm={remove}
      />
    </div>
  )
}
