import { useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ConflictNotice } from '@/components/conflict-notice'
import { ProblemNotice } from '@/components/problem-notice'
import { AnnouncementDialog, StaleNotice } from './announcement-form'
import {
  isNotLive,
  isStale,
  refreshAnnouncementViews,
  useDeleteAnnouncement,
  useExpireAnnouncement,
  type Announcement,
} from './queries'

/** Expire is offered while the API says the announcement is scheduled or active (the state is the API's, never worked out here). */
export const canExpire = (a: Pick<Announcement, 'state'>): boolean => a.state === 'scheduled' || a.state === 'active'

/**
 * Edit, expire and delete for the list and the detail page: the same dialogs, rules and If-Match behaviour. Each action
 * is based on the announcement it was opened for, so a background refetch never changes the version it acts on.
 * Expire sends no If-Match (it means "end it now", whatever the version); delete sends the opened version's.
 */
export function useAnnouncementActions({ canEdit, onDeleted }: { canEdit: boolean; onDeleted?: () => void }) {
  const qc = useQueryClient()
  const expire = useExpireAnnouncement()
  const del = useDeleteAnnouncement()
  const [editing, setEditing] = useState<Announcement | null>(null)
  const [expiring, setExpiring] = useState<Announcement | null>(null)
  const [deleting, setDeleting] = useState<Announcement | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)

  const open = (set: (a: Announcement) => void) => (a: Announcement) => {
    setActionError(null)
    set(a)
  }

  async function reload() {
    setActionError(null)
    setEditing(null)
    await refreshAnnouncementViews(qc)
  }

  async function endNow() {
    if (!expiring) return
    try {
      await expire.mutateAsync(expiring.id)
    } catch (e) {
      setActionError(e) // 409 announcement-not-live is a calm notice
    }
  }

  async function remove() {
    if (!deleting) return
    try {
      await del.mutateAsync({ id: deleting.id, etag: deleting.etag })
      onDeleted?.()
    } catch (e) {
      setActionError(e) // a 412 shows the stale banner; the announcement is left alone
    }
  }

  const notice = isStale(actionError) ? (
    <StaleNotice onReload={() => void reload()} />
  ) : isNotLive(actionError) ? (
    <ConflictNotice error={actionError} what="announcement" />
  ) : (
    actionError != null && <ProblemNotice error={actionError} />
  )

  const dialogs = (
    <>
      {canEdit && editing && (
        <AnnouncementDialog open id={editing.id} onOpenChange={(o) => !o && setEditing(null)} onReload={() => void reload()} />
      )}
      <ConfirmDialog
        open={expiring !== null}
        onOpenChange={(o) => !o && setExpiring(null)}
        title="End this announcement now?"
        body={`“${expiring?.title ?? ''}” stops showing on its status pages and won’t start later.`}
        confirmLabel="Expire announcement"
        onConfirm={endNow}
      />
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(o) => !o && setDeleting(null)}
        title="Delete this announcement?"
        body={`“${deleting?.title ?? ''}” is removed for good. Deletion is final.`}
        confirmLabel="Delete announcement"
        destructive
        onConfirm={remove}
      />
    </>
  )

  return { edit: open(setEditing), expire: open(setExpiring), remove: open(setDeleting), notice, dialogs }
}
