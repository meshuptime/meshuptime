import { useQuery } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { Button } from '@/components/ui/button'
import { pageChoicesQuery } from './queries'

/**
 * What the session may do with announcements, and why not when it can't. Picking pages needs `status_pages:read`: without
 * it the form still works for "all pages" and keeps the pages an announcement already lists.
 */
export function useAnnouncementAccess() {
  const { data: session } = useQuery(sessionQuery)
  const canRead = !!session && can(session, 'announcements:read')
  const canWrite = !!session && can(session, 'announcements:write')
  const canPages = !!session && can(session, 'status_pages:read')
  const choices = useQuery(pageChoicesQuery(canRead && canPages))
  let note: ReactNode = null
  if (canWrite && !canPages) {
    note = (
      <p className="text-muted-foreground text-sm">
        Picking specific pages needs status_pages:read. You can still announce to all pages.
      </p>
    )
  } else if (canWrite && canPages && choices.isError) {
    note = (
      <p className="text-muted-foreground flex items-center gap-2 text-sm">
        Couldn’t load the status pages, so announcements can’t be created or edited yet.
        <Button size="sm" variant="outline" onClick={() => void choices.refetch()}>
          Retry
        </Button>
      </p>
    )
  }
  return {
    canRead,
    canWrite,
    canPages,
    /** Every status page (id, slug, title); undefined until loaded or without the scope. */
    pages: choices.data,
    /** The form can be used: the page list is loaded, or not needed. */
    canEdit: canWrite && (!canPages || choices.isSuccess),
    note,
  }
}
