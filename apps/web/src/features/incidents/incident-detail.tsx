import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { useRef, useState } from 'react'
import { ApiError } from '@/api/errors'
import { can, sessionQuery } from '@/auth/session'
import { CollectionFailure, StaleCollectionNotice } from '@/components/collection-state'
import { ConflictNotice } from '@/components/conflict-notice'
import { ConsoleBackLink, ConsolePageHeader } from '@/components/console-page-header'
import { LocalTime } from '@/components/local-time'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { ImpactBadge, LifecycleBadge, PhaseBadge, ProgressBadge } from './badges'
import { incidentQuery, isNotFound, monitorLabel, monitorNamesQuery, useIncidentAction } from './queries'
import type { IncidentSearch } from './search'
import { Timeline } from './timeline'
import { NoteDialog, UpdateDialog } from './update-dialog'

export function IncidentDetail({ id, listSearch }: { id: string; listSearch?: IncidentSearch }) {
  const { data: session } = useQuery(sessionQuery)
  const query = useQuery(incidentQuery(id))
  const { data: names } = useQuery(monitorNamesQuery())
  const act = useIncidentAction(id)
  const [dialog, setDialog] = useState<'update' | 'resolve' | 'reopen' | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)
  const primaryAction = useRef<HTMLButtonElement>(null)
  const updateTrigger = useRef<HTMLButtonElement>(null)

  const back = <ConsoleBackLink to="/incidents" search={listSearch}>Back to incidents</ConsoleBackLink>
  const retry = { reload: () => void query.refetch(), fetching: query.isFetching }
  if (query.isPending) return (
    <>
      <ConsolePageHeader title="Incident details" back={back} />
      <div role="status"><span className="sr-only">Loading incident details</span><Skeleton aria-hidden className="h-32 w-full motion-reduce:animate-none" /></div>
    </>
  )
  if (!query.data) {
    return (
      <>
        <ConsolePageHeader title="Incident details" back={back} />
        {isNotFound(query.error) ? (
          <Alert role="status">
            <AlertTitle>Incident not found yet</AlertTitle>
            <AlertDescription>
              This node may not have received it yet; a new incident can take a moment to replicate. Try again shortly.
            </AlertDescription>
          </Alert>
        ) : <CollectionFailure title="Couldn’t load incident details" error={query.error} {...retry} />}
      </>
    )
  }

  const inc = query.data
  const canWrite = !!session && can(session, 'incidents:write')
  const managed = inc.kind !== 'maintenance'
  const live = inc.lifecycle === 'provisional' || inc.lifecycle === 'open'
  const title = inc.title ?? (inc.monitor_id ? monitorLabel(names, inc.monitor_id) : inc.id.slice(0, 8))
  const conflict = actionError instanceof ApiError && actionError.status === 409 ? actionError : null

  async function acknowledge() {
    if (act.isPending) return
    setActionError(null)
    try {
      await act.mutateAsync({ action: 'acknowledge' })
    } catch (e) {
      setActionError(e)
    }
  }

  function openUpdate(trigger: HTMLButtonElement) {
    updateTrigger.current = trigger
    setDialog('update')
  }

  function restoreUpdateFocus(event: Event) {
    const trigger = updateTrigger.current?.isConnected ? updateTrigger.current : primaryAction.current
    if (!trigger) return
    event.preventDefault()
    trigger.focus({ preventScroll: true })
  }

  return (
    <div className="space-y-5">
      <ConsolePageHeader
        title={title}
        back={back}
        meta={
          <div className="flex flex-wrap items-center gap-1.5">
            {managed ? <LifecycleBadge lifecycle={inc.lifecycle} /> : <PhaseBadge phase={inc.phase} />}
            {inc.impact && <ImpactBadge impact={inc.impact} />}
            {inc.progress && <ProgressBadge progress={inc.progress} />}
            <Badge variant="outline">{inc.kind}</Badge>
          </div>
        }
        actions={canWrite && managed && (live ? (
          <>
            <Button
              ref={primaryAction}
              className="max-md:min-h-11 aria-disabled:opacity-60"
              aria-disabled={!inc.acknowledged && act.isPending ? true : undefined}
              onClick={(e) => inc.acknowledged ? openUpdate(e.currentTarget) : void acknowledge()}
            >
              {inc.acknowledged ? 'Post update' : act.isPending ? 'Acknowledging…' : 'Acknowledge'}
            </Button>
            {!inc.acknowledged && (
              <Button variant="outline" className="max-md:min-h-11" onClick={(e) => openUpdate(e.currentTarget)} disabled={act.isPending}>
                Post update
              </Button>
            )}
            <Button variant="outline" className="max-md:min-h-11" onClick={() => setDialog('resolve')} disabled={act.isPending}>Resolve</Button>
          </>
        ) : inc.lifecycle === 'resolved' && (
          <Button variant="outline" className="max-md:min-h-11" onClick={() => setDialog('reopen')}>
            Reopen
          </Button>
        ))}
      />

      {!managed && (
        <p className="text-muted-foreground text-sm">
          Managed under <Link to="/maintenance" className="underline">Maintenance</Link>.
        </p>
      )}
      {conflict && <ConflictNotice error={conflict} what="incident" />}
      {actionError != null && !conflict && <ProblemNotice error={actionError} />}
      {query.isError && <StaleCollectionNotice updatedAt={query.dataUpdatedAt} {...retry} />}

      {inc.merged_into && (
        <Alert role="status">
          <AlertTitle>This incident was merged</AlertTitle>
          <AlertDescription>
            <Link to="/incidents/$id" params={{ id: inc.merged_into }} className="underline">
              Go to the surviving incident
            </Link>
          </AlertDescription>
        </Alert>
      )}

      <Card>
        <CardContent className="grid grid-cols-1 gap-x-8 gap-y-2 text-sm wrap-anywhere sm:grid-cols-2">
          <div className="flex flex-wrap gap-1">
            <span className="text-muted-foreground">Monitors:</span>
            {inc.monitors.map((m, i) => (
              <span key={m}>
                <Link to="/monitors/$id" params={{ id: m }} className="underline">
                  {monitorLabel(names, m)}
                </Link>
                {i < inc.monitors.length - 1 && ','}
              </span>
            ))}
            {inc.monitors.length === 0 && '—'}
          </div>
          <div>
            <span className="text-muted-foreground">Opened: </span>
            <LocalTime iso={inc.opened_at} />
          </div>
          <div>
            <span className="text-muted-foreground">Acknowledged: </span>
            {inc.acknowledged ? (
              <>
                {inc.acknowledged.by} <LocalTime iso={inc.acknowledged.at} />
              </>
            ) : (
              '—'
            )}
          </div>
          {managed ? (
            <div>
              <span className="text-muted-foreground">Resolved: </span>
              <LocalTime iso={inc.resolved_at} />
              {inc.resolved_by === 'auto' && ' (automatically)'}
            </div>
          ) : (
            <div>
              <span className="text-muted-foreground">Window: </span>
              {inc.window ? (
                <>
                  <LocalTime iso={inc.window.starts_at} /> to <LocalTime iso={inc.window.ends_at} />
                </>
              ) : (
                '—'
              )}
            </div>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Timeline</CardTitle>
          <p className="text-muted-foreground text-xs">This node may not show the newest events yet.</p>
        </CardHeader>
        <CardContent>
          <Timeline events={inc.events} />
        </CardContent>
      </Card>

      {canWrite && (
        <>
          <UpdateDialog incident={inc} open={dialog === 'update'} onOpenChange={(o) => setDialog(o ? 'update' : null)} onConflict={setActionError} onCloseAutoFocus={restoreUpdateFocus} />
          <NoteDialog incidentId={id} action="resolve" open={dialog === 'resolve'} onOpenChange={(o) => setDialog(o ? 'resolve' : null)} onConflict={setActionError} />
          <NoteDialog incidentId={id} action="reopen" open={dialog === 'reopen'} onOpenChange={(o) => setDialog(o ? 'reopen' : null)} onConflict={setActionError} />
        </>
      )}
    </div>
  )
}
