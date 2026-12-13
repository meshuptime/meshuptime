import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { useMemo, useState } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ConsolePageHeader } from '@/components/console-page-header'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { LocalTime } from '@/components/local-time'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { PhaseBadge } from '@/features/incidents/badges'
import { monitorLabel, monitorNamesQuery, type IncidentResponse } from '@/features/incidents/queries'
import { isMaintenanceEnded, useCancelMaintenance, windowsQuery } from './queries'
import { MaintenanceEndedNotice, WindowDialog } from './window-form'

/** Only a window that has not ended or been cancelled can change. */
const changeable = (w: IncidentResponse) => w.phase === 'scheduled' || w.phase === 'in_progress'

function Monitors({ ids }: { ids: string[] }) {
  const { data: names } = useQuery(monitorNamesQuery())
  if (ids.length === 0) return <span className="text-muted-foreground">—</span>
  const text = ids.map((id) => monitorLabel(names, id)).join(', ')
  return (
    <span className="block max-w-xs truncate" title={text}>
      {text}
    </span>
  )
}

export function MaintenancePage() {
  const { data: session } = useQuery(sessionQuery)
  const names = useQuery(monitorNamesQuery())
  const query = useInfiniteQuery(windowsQuery())
  const cancel = useCancelMaintenance()
  const [scheduling, setScheduling] = useState(false)
  const [editing, setEditing] = useState<IncidentResponse | null>(null)
  const [cancelling, setCancelling] = useState<IncidentResponse | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)
  const canWrite = !!session && can(session, 'incidents:write')
  // The schedule and edit forms need the monitor list; without it (e.g. no monitors:read) they could never be
  // submitted. Cancel needs nothing but the write permission.
  const canForm = canWrite && names.isSuccess

  const columns = useMemo<CursorColumn<IncidentResponse>[]>(() => {
    const cols: CursorColumn<IncidentResponse>[] = [
      { id: 'phase', header: 'Phase', cell: ({ row }) => <PhaseBadge phase={row.original.phase} /> },
      {
        id: 'title',
        header: 'Title',
        cell: ({ row }) => (
          <Link
            to="/incidents/$id"
            params={{ id: row.original.id }}
            title={row.original.title ?? undefined}
            className="block min-w-36 max-w-xs font-medium whitespace-normal wrap-anywhere hover:underline"
          >
            {row.original.title ?? row.original.id.slice(0, 8)}
          </Link>
        ),
      },
      {
        id: 'window',
        header: 'Window',
        cell: ({ row }) => {
          const w = row.original.window
          if (!w) return <span className="text-muted-foreground">—</span>
          return (
            <span className="block min-w-48 max-w-60 text-sm whitespace-normal">
              <LocalTime iso={w.starts_at} /> to <LocalTime iso={w.ends_at} />
            </span>
          )
        },
      },
      { id: 'monitors', header: 'Monitors', cell: ({ row }) => <Monitors ids={row.original.monitors} /> },
      {
        id: 'message',
        header: 'Message',
        cell: ({ row }) =>
          row.original.message ? (
            <span className="block max-w-xs truncate text-sm" title={row.original.message}>
              {row.original.message}
            </span>
          ) : (
            <span className="text-muted-foreground">—</span>
          ),
      },
    ]
    if (canWrite) {
      cols.push({
        id: 'actions',
        header: () => <span className="sr-only">Actions</span>,
        cell: ({ row }) => {
          const w = row.original
          if (!changeable(w)) return null
          const label = w.title ?? w.id.slice(0, 8)
          return (
            <div className="flex justify-end gap-2">
              {canForm && (
                <Button variant="outline" size="sm" aria-label={`Edit ${label}`} onClick={() => setEditing(w)}>
                  Edit
                </Button>
              )}
              <Button
                variant="outline"
                size="sm"
                aria-label={`Cancel ${label}`}
                onClick={() => {
                  setActionError(null)
                  setCancelling(w)
                }}
              >
                Cancel
              </Button>
            </div>
          )
        },
      })
    }
    return cols
  }, [canWrite, canForm])

  async function confirmCancel() {
    if (!cancelling) return
    setActionError(null)
    try {
      await cancel.mutateAsync(cancelling.id)
    } catch (e) {
      setActionError(e) // the dialog closes either way; the page shows what happened
    }
  }

  return (
    <div className="space-y-4">
      <ConsolePageHeader
        title="Maintenance"
        description="While a window is in progress its monitors read as maintenance and open no automatic incidents."
        actions={canForm && (
          <Button onClick={() => setScheduling(true)}>Schedule maintenance</Button>
        )}
      />
      {isMaintenanceEnded(actionError) ? (
        <MaintenanceEndedNotice />
      ) : (
        actionError != null && <ProblemNotice error={actionError} />
      )}
      <CursorTable columns={columns} query={query} empty="No maintenance windows." />
      {canForm && scheduling && <WindowDialog open onOpenChange={setScheduling} />}
      {canForm && editing && (
        <WindowDialog open win={editing} onOpenChange={(o) => !o && setEditing(null)} />
      )}
      <ConfirmDialog
        open={cancelling !== null}
        onOpenChange={(o) => !o && setCancelling(null)}
        title="Cancel this maintenance window?"
        body={
          <>
            <strong>{cancelling?.title}</strong> will end now and its monitors go back to reporting their real health
            at once.
          </>
        }
        confirmLabel="Cancel window"
        destructive
        onConfirm={confirmCancel}
      />
    </div>
  )
}
