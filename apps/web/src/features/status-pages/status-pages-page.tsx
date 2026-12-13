import { ExternalLinkIcon } from 'lucide-react'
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
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { useEditAccess } from './edit-access'
import { LiveOverall, StalledProvider } from './overall'
import { StatusPageDialog } from './page-form'
import { refreshStatusPageViews, statusPagesQuery, statusPagesSummaryQuery, type StatusPageItem } from './queries'
import { ORDERS, OVERALLS, SORTS, validateStatusPageSearch } from './search'

/** Renders `children` only when the session holds `scope`: nothing below it asks the API for anything otherwise. */
export function RequireRead({ children }: { children: ReactNode }) {
  const { data: session, isPending } = useQuery(sessionQuery)
  if (isPending) return <Skeleton className="h-40 w-full" />
  if (!session || !can(session, 'status_pages:read')) {
    return (
      <Alert variant="destructive">
        <AlertTitle>Not allowed</AlertTitle>
        <AlertDescription>
          Your account is missing the <code className="font-mono">status_pages:read</code> scope.
        </AlertDescription>
      </Alert>
    )
  }
  return <>{children}</>
}

export const StatusBadge = ({ published }: { published: boolean }) => (
  <Badge variant={published ? 'secondary' : 'outline'}>{published ? 'Published' : 'Draft'}</Badge>
)

function SummaryStrip() {
  const { data: s, isError, error } = useQuery(statusPagesSummaryQuery())
  if (isError) return <ProblemNotice error={error} />
  if (!s) return <Skeleton className="h-14 w-full" />
  return (
    <div className="space-y-4">
      <StatGrid compact>
        <Stat label="Total" value={s.total} id="sp-total" />
        <Stat label="Published" value={s.published} id="sp-published" />
        <Stat label="Drafts" value={s.drafts} id="sp-drafts" />
        <Stat label="Conflicted" value={s.conflicted} id="sp-conflicted" />
        <Stat label="With problems" value={s.with_problems} id="sp-problems" />
        <Stat label="Limit" value={s.max} id="sp-max" />
      </StatGrid>
      <StatGrid>
        {OVERALLS.map((o) => (
          <Stat key={o} label={`Overall: ${o.replaceAll('_', ' ')}`} value={s.by_overall[o]} id={`sp-overall-${o}`} />
        ))}
      </StatGrid>
    </div>
  )
}

const columns: CursorColumn<StatusPageItem>[] = [
  {
    id: 'slug',
    header: 'Slug',
    cell: ({ row }) => (
      <div className="flex max-w-xs items-center gap-2">
        <Link
          to="/status-pages/$id"
          params={{ id: row.original.id }}
          title={row.original.slug}
          className="block min-w-0 truncate font-mono font-medium hover:underline"
        >
          {row.original.slug}
        </Link>
        {row.original.urls.default != null && (
          <a
            href={row.original.urls.default}
            target="_blank"
            rel="noopener noreferrer"
            aria-label={`Open ${row.original.urls.default}`}
            title={row.original.urls.default}
            className="shrink-0 text-muted-foreground hover:text-foreground"
          >
            <ExternalLinkIcon className="size-4" aria-hidden />
          </a>
        )}
      </div>
    ),
  },
  {
    id: 'title',
    header: 'Title',
    cell: ({ row }) => (
      <span className="block max-w-xs truncate" title={row.original.title}>
        {row.original.title}
      </span>
    ),
  },
  { id: 'status', header: 'Status', cell: ({ row }) => <StatusBadge published={row.original.public} /> },
  { id: 'overall', header: 'Overall', cell: ({ row }) => <LiveOverall live={row.original.live} /> },
  {
    id: 'domains',
    header: 'Domains',
    cell: ({ row }) =>
      row.original.domains.length === 0 ? (
        <span className="text-muted-foreground">—</span>
      ) : (
        <ul className="text-sm">
          {row.original.domains.map((d) => (
            <li key={d}>{d}</li>
          ))}
        </ul>
      ),
  },
  { id: 'sections', header: 'Sections', cell: ({ row }) => row.original.sections },
  { id: 'components', header: 'Components', cell: ({ row }) => row.original.components },
  {
    id: 'conflicted',
    header: 'Conflicted',
    cell: ({ row }) =>
      row.original.conflicted ? <Badge variant="destructive">Conflicted</Badge> : <span className="text-muted-foreground">—</span>,
  },
  { id: 'problems', header: 'Problems', cell: ({ row }) => row.original.problems },
  {
    id: 'updated',
    header: 'Updated',
    cell: ({ row }) => (
      <span className="text-sm whitespace-nowrap">
        <LocalTime iso={row.original.updated_at} />
      </span>
    ),
  },
]

const route = getRouteApi('/_app/status-pages/')

const tri = (v: boolean | undefined) => (v === undefined ? '' : String(v))

function StatusPagesList() {
  const search = route.useSearch({ select: validateStatusPageSearch })
  const navigate = route.useNavigate()
  const access = useEditAccess()
  const qc = useQueryClient()
  const query = useInfiniteQuery(statusPagesQuery(search))
  const nullItems = (query.data?.pages ?? []).flatMap((p) => p.items).filter((i) => i.live === null)
  const nullSignature = nullItems.length === 0 ? null : nullItems.map((i) => `${i.id}:${i.etag}`).join(',')
  const [creating, setCreating] = useState(false)
  const [text, setText] = useState(search.q ?? '')
  const filtered = search.public !== undefined || search.conflicted !== undefined || search.overall !== undefined || search.q !== undefined

  const set = (patch: Record<string, unknown>) =>
    void navigate({ search: (p) => validateStatusPageSearch({ ...p, ...patch }) })
  const cols = useMemo(() => columns, [])

  return (
    <div className="space-y-4">
      <SummaryStrip />
      <div className="flex flex-wrap items-end gap-3">
        <div className="space-y-1.5">
          <Label htmlFor="f-public">Status</Label>
          <NativeSelect id="f-public" className="w-36" value={tri(search.public)} onChange={(e) => set({ public: e.target.value })}>
            <option value="">Any</option>
            <option value="true">Published</option>
            <option value="false">Draft</option>
          </NativeSelect>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="f-conflicted">Conflicts</Label>
          <NativeSelect
            id="f-conflicted"
            className="w-36"
            value={tri(search.conflicted)}
            onChange={(e) => set({ conflicted: e.target.value })}
          >
            <option value="">Any</option>
            <option value="true">Conflicted</option>
            <option value="false">Not conflicted</option>
          </NativeSelect>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="f-overall">Overall</Label>
          <NativeSelect id="f-overall" className="w-40" value={search.overall ?? ''} onChange={(e) => set({ overall: e.target.value })}>
            <option value="">Any</option>
            {OVERALLS.map((o) => (
              <option key={o} value={o}>
                {o.replaceAll('_', ' ')}
              </option>
            ))}
          </NativeSelect>
        </div>
        <form
          className="flex min-w-0 items-end gap-2"
          onSubmit={(e) => {
            e.preventDefault()
            set({ q: text })
          }}
        >
          <div className="min-w-0 space-y-1.5">
            <Label htmlFor="f-q">Search slug or title</Label>
            <Input id="f-q" className="w-56 max-w-full" maxLength={100} value={text} onChange={(e) => setText(e.target.value)} />
          </div>
          <Button type="submit" variant="outline">
            Search
          </Button>
        </form>
        <div className="space-y-1.5">
          <Label htmlFor="f-sort">Sort by</Label>
          <NativeSelect id="f-sort" className="w-32" value={search.sort ?? ''} onChange={(e) => set({ sort: e.target.value })}>
            <option value="">Default</option>
            {SORTS.map((s) => (
              <option key={s} value={s}>
                {s}
              </option>
            ))}
          </NativeSelect>
        </div>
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
        {access.showEdit && (
          <Button className="ml-auto" disabled={!access.canEdit} onClick={() => setCreating(true)}>
            New status page
          </Button>
        )}
      </div>
      {access.note}
      <StalledProvider signature={nullSignature}>
        <CursorTable
          columns={cols}
          query={query}
          empty={filtered ? 'No status pages match these filters.' : 'No status pages yet.'}
        />
      </StalledProvider>
      {access.canEdit && creating && (
        <StatusPageDialog open onOpenChange={setCreating} onReload={() => void refreshStatusPageViews(qc)} />
      )}
    </div>
  )
}

export function StatusPagesPage() {
  return (
    <RequireRead>
      <StatusPagesList />
    </RequireRead>
  )
}
