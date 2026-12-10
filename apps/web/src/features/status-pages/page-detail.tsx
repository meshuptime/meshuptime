import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { useState, type ReactNode } from 'react'
import { AnnouncementsOnPage } from '@/features/announcements/on-page'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { LocalTime } from '@/components/local-time'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { useEditAccess } from './edit-access'
import { LiveDetails, ProblemList, StalledProvider, PublicSummaryView } from './overall'
import { StaleNotice, StatusPageDialog } from './page-form'
import { isNotFound, isStale, refreshStatusPageViews, statusPagePreviewQuery, statusPageQuery, useDeleteStatusPage, type StatusPage } from './queries'
import { RequireRead, StatusBadge } from './status-pages-page'

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid grid-cols-3 gap-4 py-2 text-sm">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="col-span-2 break-words">{children}</dd>
    </div>
  )
}

function Conflicts({ page }: { page: StatusPage }) {
  if (page.conflicts.length === 0) return null
  return (
    <Alert role="status">
      <AlertTitle>Another page owns part of this one’s address</AlertTitle>
      <AlertDescription>
        <ul className="list-disc pl-5">
          {page.conflicts.map((c) => (
            <li key={`${c.field}:${c.value}`}>
              This page loses its {c.field} <span className="font-mono">{c.value}</span> to{' '}
              <Link to="/status-pages/$id" params={{ id: c.owner_id }} className="underline">
                the page that owns it
              </Link>
              .
            </li>
          ))}
        </ul>
      </AlertDescription>
    </Alert>
  )
}

function Problems({ page }: { page: StatusPage }) {
  if (page.problems.length === 0) return null
  return (
    <Alert role="status">
      <AlertTitle>Problems</AlertTitle>
      <AlertDescription>
        <ProblemList problems={page.problems} />
      </AlertDescription>
    </Alert>
  )
}

function Sections({ page, canMonitors }: { page: StatusPage; canMonitors: boolean }) {
  return (
    <div className="space-y-4">
      {page.sections.map((s, i) => (
        <div key={i}>
          <h4 className="mb-1 font-medium">{s.name}</h4>
          <ul className="divide-y rounded-lg border text-sm">
            {s.components.map((c) => (
              <li key={c.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <span className="font-medium">{c.name}</span>
                <span className="text-muted-foreground">
                  {c.monitor_missing ? (
                    <Badge variant="destructive">monitor missing</Badge>
                  ) : c.monitor_name != null || canMonitors ? (
                    // With monitors:read a null name is an unnamed monitor: link it by its short id.
                    <Link to="/monitors/$id" params={{ id: c.monitor_id }} className="underline">
                      {c.monitor_name ?? c.monitor_id.slice(0, 8)}
                    </Link>
                  ) : (
                    'not visible'
                  )}
                </span>
              </li>
            ))}
          </ul>
        </div>
      ))}
    </div>
  )
}

function RenderedPreview({ id, title }: { id: string; title: string }) {
  // Same-origin path built from the id alone (Caddy and the Vite dev proxy both forward /api).
  const base = `/api/v1/status-pages/${encodeURIComponent(id)}/preview.html`
  const [n, setN] = useState(0)
  const src = n === 0 ? base : `${base}?r=${n}`
  return (
    <Card role="region" aria-label="Rendered preview">
      <CardHeader>
        <CardTitle>Rendered preview</CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        <div className="flex flex-wrap items-center gap-3">
          <Button variant="outline" size="sm" onClick={() => setN((k) => k + 1)}>
            Refresh preview
          </Button>
          <a href={base} target="_blank" rel="noopener noreferrer" className="text-sm underline">
            Open preview in a new tab
          </a>
        </div>
        {/* sandbox="" : no scripts, opaque origin. The page runs no script; its stylesheet is an unauthenticated subresource. */}
        <iframe
          key={src}
          src={src}
          title={`Preview of ${title} — not published`}
          sandbox=""
          referrerPolicy="no-referrer"
          loading="lazy"
          className="h-[36rem] w-full rounded-lg border bg-white"
        />
      </CardContent>
    </Card>
  )
}

const hostOf = (url: string) => {
  try {
    return new URL(url).hostname
  } catch {
    return url
  }
}

function ExternalLink({ href, children, label }: { href: string; children?: ReactNode; label?: string }) {
  return (
    <a href={href} target="_blank" rel="noopener noreferrer" aria-label={label} className="underline">
      {children ?? href}
    </a>
  )
}

/** Display-only hints beside a public link: the link itself stays as the API gave it. */
function Hints({ draft, lost }: { draft: boolean; lost: boolean }) {
  if (!draft && !lost) return null
  return (
    <span className="ml-2 font-sans text-xs text-muted-foreground">
      {[draft && '(served once published)', lost && '(another page holds this)'].filter(Boolean).join(' ')}
    </span>
  )
}

function Preview({ id }: { id: string }) {
  const preview = useQuery(statusPagePreviewQuery(id))
  return (
    <Card role="region" aria-label="What the public page shows now (preview)">
      <CardHeader>
        <CardTitle>What the public page shows now (preview)</CardTitle>
      </CardHeader>
      <CardContent>
        {preview.data ? (
          <PublicSummaryView summary={preview.data} />
        ) : preview.isError ? (
          <ProblemNotice error={preview.error} />
        ) : (
          <Skeleton className="h-24 w-full" />
        )}
      </CardContent>
    </Card>
  )
}

function Detail({ id }: { id: string }) {
  const access = useEditAccess()
  const query = useQuery(statusPageQuery(id))
  const qc = useQueryClient()
  const navigate = useNavigate()
  const del = useDeleteStatusPage()
  // The snapshot the open edit form is based on: a background refetch must not change its ETag.
  const [editing, setEditing] = useState<StatusPage | null>(null)
  // Likewise for delete: the ETag of the version the user confirmed against, not the live one.
  const [deleting, setDeleting] = useState<StatusPage | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)

  if (query.isPending) return <Skeleton className="h-60 w-full" />
  if (!query.data) {
    if (isNotFound(query.error)) {
      return (
        <Alert role="status">
          <AlertTitle>Status page not found</AlertTitle>
          <AlertDescription>
            <p>
              This page doesn’t exist on this node: it may have been deleted, or a new one may still be replicating.
            </p>
            <Link to="/status-pages" className="underline">
              Back to status pages
            </Link>
          </AlertDescription>
        </Alert>
      )
    }
    return <ProblemNotice error={query.error} />
  }

  const page = query.data
  const { canWrite, canEdit, showEdit } = access

  async function reload() {
    setActionError(null)
    setEditing(null)
    await refreshStatusPageViews(qc)
  }

  async function remove() {
    if (!deleting) return
    setActionError(null)
    try {
      await del.mutateAsync({ id, etag: deleting.etag })
      await navigate({ to: '/status-pages' })
    } catch (e) {
      setActionError(e) // a 412 shows the stale banner; the page is left alone
    }
  }

  const stale = isStale(actionError)

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="min-w-0 flex-1 truncate text-lg font-semibold" title={page.title}>
          {page.title}
        </h2>
        <StatusBadge published={page.public} />
        {showEdit && (
          <Button variant="outline" disabled={!canEdit} onClick={() => setEditing(page)}>
            Edit
          </Button>
        )}
        {canWrite && (
          <Button variant="destructive" onClick={() => setDeleting(page)}>
            Delete
          </Button>
        )}
      </div>

      {access.note}
      <Conflicts page={page} />
      <Problems page={page} />
      {stale && <StaleNotice onReload={() => void reload()} />}
      {actionError != null && !stale && <ProblemNotice error={actionError} />}
      {query.isError && <ProblemNotice error={query.error} />}

      <Card>
        <CardHeader>
          <CardTitle>Page</CardTitle>
        </CardHeader>
        <CardContent>
          <dl className="divide-y">
            <Row label="Slug">
              <span className="font-mono">{page.slug}</span>
            </Row>
            <Row label="Description">
              {page.description ? <span className="whitespace-pre-wrap">{page.description}</span> : <span className="text-muted-foreground">—</span>}
            </Row>
            <Row label="Home URL">{page.home_url ?? <span className="text-muted-foreground">—</span>}</Row>
            <Row label="Uptime days">{page.uptime_days}</Row>
            <Row label="Served at">
              <ul>
                {page.urls.default != null && (
                  <li className="font-mono">
                    <ExternalLink href={page.urls.default} />
                    <Hints draft={!page.public} lost={page.conflicts.some((c) => c.field === 'slug')} />
                  </li>
                )}
                <li className="font-mono">{page.urls.path}</li>
                {page.urls.domains.map((d) => (
                  <li key={d} className="font-mono">
                    <ExternalLink href={d} />
                    <Hints draft={!page.public} lost={page.conflicts.some((c) => c.field === 'domain' && hostOf(d) === c.value)} />
                  </li>
                ))}
              </ul>
              {page.urls.default == null && (
                <p className="mt-1 text-xs text-muted-foreground">
                  The full public link appears once the nodes are configured with a public host.
                </p>
              )}
            </Row>
            <Row label="Size">
              {page.size.bytes} of {page.size.max_bytes} bytes
            </Row>
            <Row label="Created">
              <LocalTime iso={page.created_at} />
            </Row>
            <Row label="Updated">
              <LocalTime iso={page.updated_at} />
            </Row>
          </dl>
        </CardContent>
      </Card>

      <Card role="region" aria-label="Live state">
        <CardHeader>
          <CardTitle>Live state</CardTitle>
        </CardHeader>
        <CardContent>
          <StalledProvider signature={page.live === null ? page.etag : null}>
            <LiveDetails live={page.live} />
          </StalledProvider>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Sections</CardTitle>
        </CardHeader>
        <CardContent>
          <Sections page={page} canMonitors={access.canMonitors} />
        </CardContent>
      </Card>

      <RenderedPreview id={id} title={page.title} />

      <Preview id={id} />

      <AnnouncementsOnPage pageId={id} />

      {canEdit && editing && (
        <StatusPageDialog open page={editing} onOpenChange={(o) => !o && setEditing(null)} onReload={() => void reload()} />
      )}
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(o) => !o && setDeleting(null)}
        title="Delete this status page?"
        body={`“${(deleting ?? page).title}” will stop being served and its address is released. Deletion is final.`}
        confirmLabel="Delete status page"
        destructive
        onConfirm={remove}
      />
    </div>
  )
}

export function StatusPageDetail({ id }: { id: string }) {
  return (
    <RequireRead>
      <Detail id={id} />
    </RequireRead>
  )
}
