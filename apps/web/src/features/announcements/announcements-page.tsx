import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query'
import { getRouteApi, Link } from '@tanstack/react-router'
import { useMemo, useState, type ReactNode } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { LocalTime } from '@/components/local-time'
import { ProblemNotice } from '@/components/problem-notice'
import { Stat, StatGrid } from '@/components/stat'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { AnnouncementDialog } from './announcement-form'
import { canExpire, useAnnouncementActions } from './announcement-actions'
import { useAnnouncementAccess } from './edit-access'
import { announcementsQuery, announcementsSummaryQuery, refreshAnnouncementViews, type Announcement } from './queries'
import { ORDERS, STATES, validateAnnouncementSearch, type AnnouncementState } from './search'

/** Renders `children` only when the session holds `announcements:read`: nothing below it asks the API for anything otherwise. */
export function RequireRead({ children }: { children: ReactNode }) {
  const { data: session, isPending } = useQuery(sessionQuery)
  if (isPending) return <Skeleton className="h-40 w-full" />
  if (!session || !can(session, 'announcements:read')) {
    return (
      <Alert variant="destructive">
        <AlertTitle>Not allowed</AlertTitle>
        <AlertDescription>
          Your account is missing the <code className="font-mono">announcements:read</code> scope.
        </AlertDescription>
      </Alert>
    )
  }
  return <>{children}</>
}

const LABEL: Record<AnnouncementState, string> = { draft: 'Draft', scheduled: 'Scheduled', active: 'Active', expired: 'Expired' }

/** The API's own state: this never works it out from the dates. */
export const StateBadge = ({ state }: { state: AnnouncementState }) => (
  <Badge variant={state === 'active' ? 'default' : state === 'scheduled' ? 'secondary' : 'outline'}>{LABEL[state]}</Badge>
)

export const SeverityBadge = ({ severity }: { severity: Announcement['severity'] }) => (
  <Badge variant={severity === 'critical' ? 'destructive' : severity === 'warning' ? 'secondary' : 'outline'}>{severity}</Badge>
)

/** `starts_at` and `ends_at` as the API has them; either may be open. */
export function Window({ a }: { a: Pick<Announcement, 'starts_at' | 'ends_at'> }) {
  if (!a.starts_at && !a.ends_at) return <span className="text-muted-foreground">—</span>
  return (
    <span className="block text-sm whitespace-normal">
      {a.starts_at && (
        <span className="block">
          From <LocalTime iso={a.starts_at} />
        </span>
      )}
      {a.ends_at && (
        <span className="block">
          Until <LocalTime iso={a.ends_at} />
        </span>
      )}
    </span>
  )
}

/** "All pages", the labels the API gave, or "not visible" when it withheld them (no `status_pages:read`). */
function Pages({ a }: { a: Announcement }) {
  if (a.pages === 'all') return <span>All pages</span>
  if (a.page_labels == null) return <span className="text-muted-foreground">not visible</span>
  if (a.page_labels.length === 0) return <span className="text-muted-foreground">—</span>
  return (
    <ul className="min-w-36 max-w-xs text-sm whitespace-normal wrap-anywhere">
      {a.page_labels.map((p) => (
        <li key={p.id}>
          <Link to="/status-pages/$id" params={{ id: p.id }} className="underline">
            {p.title}
          </Link>
        </li>
      ))}
    </ul>
  )
}

function SummaryStrip({ page }: { page?: string }) {
  const { data: s, isError, error } = useQuery(announcementsSummaryQuery(page))
  if (isError) return <ProblemNotice error={error} />
  if (!s) return <Skeleton className="h-14 w-full" />
  return (
    <StatGrid compact>
      <Stat label="Total" value={s.total} id="an-total" />
      <Stat label="Draft" value={s.draft} id="an-draft" />
      <Stat label="Scheduled" value={s.scheduled} id="an-scheduled" />
      <Stat label="Active" value={s.active} id="an-active" />
      <Stat label="Expired" value={s.expired} id="an-expired" />
      <Stat label="Limit" value={s.max} id="an-max" />
    </StatGrid>
  )
}

interface Actions {
  canWrite: boolean
  canEdit: boolean
  onEdit: (a: Announcement) => void
  onExpire: (a: Announcement) => void
  onDelete: (a: Announcement) => void
}

function columnsFor(x: Actions): CursorColumn<Announcement>[] {
  const cols: CursorColumn<Announcement>[] = [
    { id: 'severity', header: 'Severity', cell: ({ row }) => <SeverityBadge severity={row.original.severity} /> },
    {
      id: 'title',
      header: 'Title',
      cell: ({ row }) => (
        <div className="min-w-40 max-w-sm whitespace-normal wrap-anywhere">
          <Link
            to="/announcements/$id"
            params={{ id: row.original.id }}
            title={row.original.title}
            className="block font-medium hover:underline"
          >
            {row.original.title}
          </Link>
          {row.original.problems.length > 0 && (
            <ul className="mt-1 space-y-1 text-xs">
              {row.original.problems.map((p) => (
                <li key={`${p.code}:${p.path}`}>
                  <Badge variant="outline">{p.code}</Badge> <span className="font-mono">{p.path}</span>
                  <div>{p.message}</div>
                </li>
              ))}
            </ul>
          )}
        </div>
      ),
    },
    { id: 'state', header: 'State', cell: ({ row }) => <StateBadge state={row.original.state} /> },
    { id: 'pages', header: 'Pages', cell: ({ row }) => <Pages a={row.original} /> },
    { id: 'window', header: 'Window', cell: ({ row }) => <div className="min-w-48"><Window a={row.original} /></div> },
    { id: 'notify', header: 'Notify', cell: ({ row }) => (row.original.notify ? 'Yes' : 'No') },
  ]
  if (x.canWrite) {
    cols.push({
      id: 'actions',
      header: () => <span className="sr-only">Actions</span>,
      cell: ({ row }) => {
        const a = row.original
        return (
          <div className="flex gap-1">
            <Button size="sm" variant="outline" aria-label={`Edit ${a.title}`} disabled={!x.canEdit} onClick={() => x.onEdit(a)}>
              Edit
            </Button>
            {canExpire(a) && (
              <Button size="sm" variant="outline" aria-label={`Expire ${a.title}`} onClick={() => x.onExpire(a)}>
                Expire
              </Button>
            )}
            <Button size="sm" variant="destructive" aria-label={`Delete ${a.title}`} onClick={() => x.onDelete(a)}>
              Delete
            </Button>
          </div>
        )
      },
    })
  }
  return cols
}

const route = getRouteApi('/_app/announcements/')

function AnnouncementsList() {
  const search = route.useSearch({ select: validateAnnouncementSearch })
  const navigate = route.useNavigate()
  const access = useAnnouncementAccess()
  const qc = useQueryClient()
  const query = useInfiniteQuery(announcementsQuery(search))
  const actions = useAnnouncementActions({ canEdit: access.canEdit })
  const [creating, setCreating] = useState(false)
  const selected = search.state ?? []
  const filtered = search.state !== undefined || search.page !== undefined

  const set = (patch: Record<string, unknown>) =>
    void navigate({ search: (p) => validateAnnouncementSearch({ ...p, ...patch }) })
  const toggle = (s: AnnouncementState, on: boolean) => set({ state: on ? [...selected, s] : selected.filter((x) => x !== s) })

  const cols = useMemo(
    () =>
      columnsFor({
        canWrite: access.canWrite,
        canEdit: access.canEdit,
        onEdit: actions.edit,
        onExpire: actions.expire,
        onDelete: actions.remove,
      }),
    // The action openers only set state: they are stable in effect.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [access.canWrite, access.canEdit],
  )

  const pageKnown = access.pages?.some((p) => p.id === search.page)

  return (
    <div className="space-y-4">
      <SummaryStrip page={search.page} />
      <div className="flex flex-wrap items-end gap-4">
        <fieldset className="min-w-0 space-y-1.5">
          <legend className="text-sm leading-none font-medium">State</legend>
          <div className="flex flex-wrap gap-3 pt-1 text-sm">
            {STATES.map((s) => (
              <div key={s} className="flex items-center gap-1.5">
                <Checkbox id={`f-state-${s}`} checked={selected.includes(s)} onCheckedChange={(c) => toggle(s, c === true)} />
                <label htmlFor={`f-state-${s}`}>{LABEL[s]}</label>
              </div>
            ))}
          </div>
        </fieldset>
        {(access.canPages || search.page) && (
          <div className="space-y-1.5">
            <Label htmlFor="f-page">Page</Label>
            <NativeSelect id="f-page" className="w-48" value={search.page ?? ''} onChange={(e) => set({ page: e.target.value })}>
              <option value="">Any</option>
              {(access.pages ?? []).map((p) => (
                <option key={p.id} value={p.id}>
                  {p.title} ({p.slug})
                </option>
              ))}
              {search.page && !pageKnown && <option value={search.page}>Page {search.page.slice(0, 8)}</option>}
            </NativeSelect>
          </div>
        )}
        <div className="space-y-1.5">
          <Label htmlFor="f-order">Order</Label>
          <NativeSelect id="f-order" className="w-32" value={search.order ?? ''} onChange={(e) => set({ order: e.target.value })}>
            <option value="">Default</option>
            {ORDERS.map((o) => (
              <option key={o} value={o}>
                {o}
              </option>
            ))}
          </NativeSelect>
        </div>
        {access.canWrite && (
          <Button className="ml-auto" disabled={!access.canEdit} onClick={() => setCreating(true)}>
            New announcement
          </Button>
        )}
      </div>
      {access.note}
      {actions.notice}
      <CursorTable columns={cols} query={query} empty={filtered ? 'No announcements match these filters.' : 'No announcements yet.'} />
      {access.canEdit && creating && (
        <AnnouncementDialog open onOpenChange={setCreating} onReload={() => void refreshAnnouncementViews(qc)} />
      )}
      {actions.dialogs}
    </div>
  )
}

export function AnnouncementsPage() {
  return (
    <RequireRead>
      <AnnouncementsList />
    </RequireRead>
  )
}
