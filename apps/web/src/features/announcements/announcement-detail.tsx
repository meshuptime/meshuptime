import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import type { ReactNode } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { LocalTime } from '@/components/local-time'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { canExpire, useAnnouncementActions } from './announcement-actions'
import { RequireRead, SeverityBadge, StateBadge, Window } from './announcements-page'
import { useAnnouncementAccess } from './edit-access'
import { announcementQuery, isNotFound, type Announcement } from './queries'

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid grid-cols-3 gap-4 py-2 text-sm">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="col-span-2 break-words">{children}</dd>
    </div>
  )
}

/** "All pages", the labels the API gave (linked), or "not visible" when it withheld them (no `status_pages:read`). */
function PagesValue({ a }: { a: Announcement }) {
  if (a.pages === 'all') return <span>All pages</span>
  if (a.page_labels == null) return <span className="text-muted-foreground">not visible</span>
  if (a.page_labels.length === 0) {
    // It lists pages, but none of them is live any more.
    return (
      <span className="text-muted-foreground">
        — <span className="text-xs">pages missing: none of the {a.pages.length} listed pages exists any more</span>
      </span>
    )
  }
  return (
    <ul>
      {a.page_labels.map((p) => (
        <li key={p.id}>
          <Link to="/status-pages/$id" params={{ id: p.id }} className="underline">
            {p.title}
          </Link>{' '}
          <span className="text-muted-foreground font-mono text-xs">{p.slug}</span>
        </li>
      ))}
    </ul>
  )
}

function Detail({ id }: { id: string }) {
  const access = useAnnouncementAccess()
  const query = useQuery(announcementQuery(id))
  const navigate = useNavigate()
  const { data: session } = useQuery(sessionQuery)
  const canNotifications = !!session && can(session, 'notifications:read')
  const actions = useAnnouncementActions({ canEdit: access.canEdit, onDeleted: () => void navigate({ to: '/announcements' }) })

  if (query.isPending) return <Skeleton className="h-60 w-full" />
  if (!query.data) {
    if (isNotFound(query.error)) {
      return (
        <Alert role="status">
          <AlertTitle>Announcement not found yet</AlertTitle>
          <AlertDescription>
            <p>
              This node may not have received it yet; a new announcement can take a moment to replicate, or it may have been
              deleted. Try again shortly.
            </p>
            <Link to="/announcements" className="underline">
              Back to announcements
            </Link>
          </AlertDescription>
        </Alert>
      )
    }
    return <ProblemNotice error={query.error} />
  }

  const a = query.data
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="min-w-0 flex-1 truncate text-lg font-semibold" title={a.title}>
          {a.title}
        </h2>
        <SeverityBadge severity={a.severity} />
        <StateBadge state={a.state} />
        {access.canWrite && (
          <>
            <Button variant="outline" disabled={!access.canEdit} onClick={() => actions.edit(a)}>
              Edit
            </Button>
            {canExpire(a) && (
              <Button variant="outline" onClick={() => actions.expire(a)}>
                Expire
              </Button>
            )}
            <Button variant="destructive" onClick={() => actions.remove(a)}>
              Delete
            </Button>
          </>
        )}
      </div>

      {access.note}
      {actions.notice}
      {a.problems.length > 0 && (
        <Alert role="status">
          <AlertTitle>Problems</AlertTitle>
          <AlertDescription>
            <ul className="list-disc pl-5">
              {a.problems.map((p) => (
                <li key={`${p.code}:${p.path}`}>
                  <Badge variant="outline">{p.code}</Badge> <span className="font-mono text-xs">{p.path}</span>
                  <div>{p.message}</div>
                </li>
              ))}
            </ul>
          </AlertDescription>
        </Alert>
      )}
      {query.isError && <ProblemNotice error={query.error} />}

      <Card>
        <CardHeader>
          <CardTitle>Announcement</CardTitle>
        </CardHeader>
        <CardContent>
          {/* Plain text only: line breaks kept, nothing parsed, linked or injected. */}
          <p data-testid="an-body" className="rounded-lg border p-3 text-sm whitespace-pre-wrap break-words">
            {a.body}
          </p>
          <dl className="mt-4 divide-y">
            <Row label="Pages">
              <PagesValue a={a} />
            </Row>
            <Row label="Published">{a.published ? 'Yes' : 'No (a draft, shown nowhere)'}</Row>
            <Row label="Window">
              <Window a={a} />
            </Row>
            <Row label="Notify">{a.notify ? 'Yes' : 'No'}</Row>
            <Row label="Notified at publication">
              {a.notified_at ? (
                <LocalTime iso={a.notified_at} />
              ) : a.notify && a.published ? (
                <span className="text-muted-foreground">
                  Not notified: Notify was turned on after it was published; edits don't notify
                </span>
              ) : a.notify ? (
                <span className="text-muted-foreground">Not notified yet: sent when it's published with Notify on</span>
              ) : (
                <span className="text-muted-foreground">Not notified (Notify is off)</span>
              )}
              <p className="text-muted-foreground text-xs">Deliveries are in the notification log.</p>
              {canNotifications && (
                <div>
                  <Link to="/notifications" search={{ announcement: a.id }} className="underline">
                    View notifications
                  </Link>
                </div>
              )}
            </Row>
            <Row label="Created">
              <LocalTime iso={a.created_at} />
            </Row>
            <Row label="Updated">
              <LocalTime iso={a.updated_at} />
            </Row>
          </dl>
        </CardContent>
      </Card>
      {actions.dialogs}
    </div>
  )
}

export function AnnouncementDetail({ id }: { id: string }) {
  return (
    <RequireRead>
      <Detail id={id} />
    </RequireRead>
  )
}
