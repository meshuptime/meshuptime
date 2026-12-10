import { useQuery } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { Button } from '@/components/ui/button'
import { monitorNamesQuery } from '@/features/incidents/queries'

/**
 * What the session may do with status pages, and why not when it can't. The form picks monitors from the monitor list,
 * so creating and editing need `monitors:read` as well as `status_pages:write`; the list is only fetched for writers
 * who have it.
 */
export function useEditAccess(): {
  canRead: boolean
  canWrite: boolean
  canMonitors: boolean
  /** Show the New and Edit buttons (they stay disabled until the monitor list is loaded). */
  showEdit: boolean
  /** The monitor list is loaded, so the form can be used. */
  canEdit: boolean
  /** Why editing is not available, with a retry when the list failed to load; null when nothing is wrong. */
  note: ReactNode
} {
  const { data: session } = useQuery(sessionQuery)
  const canRead = !!session && can(session, 'status_pages:read')
  const canWrite = !!session && can(session, 'status_pages:write')
  const canMonitors = !!session && can(session, 'monitors:read')
  const names = useQuery(monitorNamesQuery(canWrite && canMonitors))
  const showEdit = canWrite && canMonitors
  let note: ReactNode = null
  if (canWrite && !canMonitors) {
    note = <p className="text-muted-foreground text-sm">Editing needs monitors:read to pick monitors.</p>
  } else if (showEdit && names.isError) {
    note = (
      <p className="text-muted-foreground flex items-center gap-2 text-sm">
        Couldn’t load the monitor list, so pages can’t be created or edited yet.
        <Button size="sm" variant="outline" onClick={() => void names.refetch()}>
          Retry
        </Button>
      </p>
    )
  }
  return { canRead, canWrite, canMonitors, showEdit, canEdit: showEdit && names.isSuccess, note }
}
