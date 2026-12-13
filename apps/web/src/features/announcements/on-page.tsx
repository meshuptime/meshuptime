import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { can, sessionQuery } from '@/auth/session'
import { ProblemNotice } from '@/components/problem-notice'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { SeverityBadge, StateBadge, Window } from './announcements-page'
import { announcementsOnPageQuery } from './queries'

function Items({ pageId }: { pageId: string }) {
  const q = useQuery(announcementsOnPageQuery(pageId))
  if (q.isError) return <ProblemNotice error={q.error} />
  if (!q.data) return <Skeleton className="h-16 w-full" />
  return (
    <div className="space-y-3">
      {q.data.items.length === 0 ? (
        <p className="text-muted-foreground text-sm">No announcements are scoped to this page.</p>
      ) : (
        <ul className="divide-y rounded-lg border text-sm">
          {q.data.items.map((a) => (
            <li key={a.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
              <SeverityBadge severity={a.severity} />
              <Link
                to="/announcements/$id"
                params={{ id: a.id }}
                className="min-w-0 flex-auto font-medium wrap-anywhere hover:underline"
                title={a.title}
              >
                {a.title}
              </Link>
              <StateBadge state={a.state} />
              <Window a={a} />
            </li>
          ))}
        </ul>
      )}
      <Link to="/announcements" search={{ page: pageId }} className="text-sm underline">
        All announcements for this page
      </Link>
    </div>
  )
}

/** The announcements a status page shows, newest first. Nothing is requested without `announcements:read`. */
export function AnnouncementsOnPage({ pageId }: { pageId: string }) {
  const { data: session } = useQuery(sessionQuery)
  if (!session || !can(session, 'announcements:read')) return null
  return (
    <Card>
      <CardHeader>
        <CardTitle>
          <h3>Announcements on this page</h3>
        </CardTitle>
      </CardHeader>
      <CardContent>
        <Items pageId={pageId} />
      </CardContent>
    </Card>
  )
}
