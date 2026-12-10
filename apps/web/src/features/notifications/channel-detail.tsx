import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { useState } from 'react'
import { toast } from 'sonner'
import { can, sessionQuery } from '@/auth/session'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { LocalTime } from '@/components/local-time'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { isNotFound, monitorLabel, monitorNamesQuery } from '@/features/incidents/queries'
import { ChannelDialog, StaleNotice } from './channel-form'
import {
  channelQuery,
  isStale,
  monitorsText,
  targetRefs,
  undeliverableReason,
  useDeleteChannel,
  useTestChannel,
  type Channel,
} from './channel-queries'
import { DeliverableBy, EnabledBadge } from './channel-bits'

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="grid grid-cols-3 gap-4 py-2 text-sm">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="col-span-2 break-words">{children}</dd>
    </div>
  )
}

function Monitors({ channel }: { channel: Channel }) {
  const { data: names } = useQuery(monitorNamesQuery())
  if (channel.monitors === 'all') return <>{monitorsText(channel)}</>
  return (
    <ul className="space-y-0.5">
      {channel.monitors.map((id) => (
        <li key={id}>
          <Link to="/monitors/$id" params={{ id }} className="hover:underline">
            {monitorLabel(names, id)}
          </Link>
        </li>
      ))}
    </ul>
  )
}

function TargetRows({ channel }: { channel: Channel }) {
  const t = channel.target
  switch (t.type) {
    case 'webhook':
      return (
        <>
          <Row label="Target">Webhook</Row>
          <Row label="URL">
            <span className="font-mono">{t.url}</span>
          </Row>
          {t.secret_ref && (
            <Row label="Signing secret name">
              <span className="font-mono">{t.secret_ref}</span>
            </Row>
          )}
        </>
      )
    case 'slack':
    case 'discord':
      return (
        <>
          <Row label="Target">{t.type === 'slack' ? 'Slack' : 'Discord'}</Row>
          <Row label="Webhook URL secret name">
            <span className="font-mono">{t.url_ref}</span>
          </Row>
        </>
      )
    case 'email':
      return (
        <>
          <Row label="Target">Email</Row>
          <Row label="Recipients">{t.to.join(', ')}</Row>
        </>
      )
  }
}

export function ChannelDetail({ id }: { id: string }) {
  const { data: session } = useQuery(sessionQuery)
  const query = useQuery(channelQuery(id))
  const qc = useQueryClient()
  const navigate = useNavigate()
  const del = useDeleteChannel()
  const test = useTestChannel()
  // The snapshot the open edit form is based on: a background refetch must not change its ETag.
  const [editing, setEditing] = useState<Channel | null>(null)
  // Likewise for delete: the ETag of the version the user confirmed against, not the live one.
  const [deleting, setDeleting] = useState<Channel | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)

  if (query.isPending) return <Skeleton className="h-60 w-full" />
  if (!query.data) {
    if (isNotFound(query.error)) {
      return (
        <Alert role="status">
          <AlertTitle>Channel not found</AlertTitle>
          <AlertDescription>
            <p>
              This channel doesn’t exist on this node: it may have been deleted, or a new one may still be replicating.
            </p>
            <Link to="/notifications/channels" className="underline">
              Back to channels
            </Link>
          </AlertDescription>
        </Alert>
      )
    }
    return <ProblemNotice error={query.error} />
  }

  const channel = query.data
  const canWrite = !!session && can(session, 'notifications:write')
  const warning = undeliverableReason(channel)
  const refs = targetRefs(channel.target)

  async function reload() {
    setActionError(null)
    setEditing(null)
    await qc.invalidateQueries({ queryKey: ['channels'] })
  }

  async function remove() {
    if (!deleting) return
    setActionError(null)
    try {
      await del.mutateAsync({ id, etag: deleting.etag })
      await navigate({ to: '/notifications/channels' })
    } catch (e) {
      setActionError(e) // a 412 shows the stale banner; the channel is left alone
    }
  }

  async function sendTest() {
    setActionError(null)
    try {
      await test.mutateAsync(id)
      toast.success('Test queued', {
        description: (
          <span>
            It shows first in this channel’s log, newest first.{' '}
            <Link to="/notifications" search={{ channel: id, on: 'test' }} className="underline">
              View in the notification log
            </Link>
          </span>
        ),
      })
    } catch (e) {
      setActionError(e)
    }
  }

  const stale = isStale(actionError)

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="min-w-0 flex-1 truncate text-lg font-semibold" title={channel.name}>
          {channel.name}
        </h2>
        <Badge variant="outline">{channel.target.type}</Badge>
        <EnabledBadge enabled={channel.enabled} />
        {canWrite && (
          <>
            <Button variant="outline" disabled={test.isPending} onClick={() => void sendTest()}>
              Send test
            </Button>
            <Button variant="outline" onClick={() => setEditing(channel)}>
              Edit
            </Button>
            <Button variant="destructive" onClick={() => setDeleting(channel)}>
              Delete
            </Button>
          </>
        )}
      </div>

      {warning && (
        <Alert role="status">
          <AlertTitle>Not deliverable yet</AlertTitle>
          <AlertDescription>
            {warning}
            {refs.length > 0 && (
              <p className="text-muted-foreground mt-1 text-xs">
                Secrets are configured on each node, under <code className="font-mono">notifications.secrets</code>.
              </p>
            )}
          </AlertDescription>
        </Alert>
      )}
      {stale && <StaleNotice onReload={() => void reload()} />}
      {actionError != null && !stale && <ProblemNotice error={actionError} />}
      {query.isError && <ProblemNotice error={query.error} />}

      <Card>
        <CardHeader>
          <CardTitle>Configuration</CardTitle>
        </CardHeader>
        <CardContent>
          <dl className="divide-y">
            <TargetRows channel={channel} />
            <Row label="Events">{channel.events.join(', ')}</Row>
            <Row label="Monitors">
              <Monitors channel={channel} />
            </Row>
            <Row label="Deliverable by">
              <DeliverableBy ids={channel.deliverable_by} />
            </Row>
            <Row label="Created">
              <LocalTime iso={channel.created_at} />
            </Row>
            <Row label="Updated">
              <LocalTime iso={channel.updated_at} />
            </Row>
          </dl>
        </CardContent>
      </Card>

      {canWrite && editing && (
        <ChannelDialog
          open
          channel={editing}
          onOpenChange={(o) => !o && setEditing(null)}
          onReload={() => void reload()}
        />
      )}
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(o) => !o && setDeleting(null)}
        title="Delete this channel?"
        body={`“${(deleting ?? channel).name}” will be deleted for good. Notifications already queued for it stay in the log.`}
        confirmLabel="Delete channel"
        destructive
        onConfirm={remove}
      />
    </div>
  )
}
