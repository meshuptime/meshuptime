import { useQuery } from '@tanstack/react-query'
import type { components } from '@/api/schema'
import { ProblemNotice } from '@/components/problem-notice'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { nodesQuery } from '@/features/nodes/queries'
import { formatRelative } from '@/lib/format'
import { scheduleQuery } from './queries'
import { isOneRunner } from './schema'

/** Where this monitor's checks run, as the serving node sees the mesh. */
export function ScheduleCard({ id }: { id: string }) {
  const query = useQuery(scheduleQuery(id))
  const s = query.data

  // Names come from the rank; the nodes list only fills in nodes the rank leaves out.
  const ranked = new Map(s?.rank.map((n) => [n.node_id, n.name]))
  const wanted = [s?.last_run?.node_id, ...(s?.windows.map((w) => w.owner) ?? []), ...(s?.assigned ?? [])]
  const missing = wanted.some((n) => n && !ranked.has(n))
  const nodes = useQuery({ ...nodesQuery(), enabled: missing })
  const nameOf = (nodeId: string) =>
    ranked.get(nodeId) ?? nodes.data?.items.find((n) => n.id === nodeId)?.name ?? nodeId

  return (
    <Card>
      <CardHeader>
        <CardTitle>Schedule</CardTitle>
      </CardHeader>
      <CardContent className="space-y-4 text-sm">
        {query.isPending && <Skeleton className="h-24 w-full" />}
        {query.isError && <ProblemNotice error={query.error} />}
        {s && (
          <>
            {!s.settled && (
              <p className="text-muted-foreground">This node is still learning which nodes are alive, so the list may be short.</p>
            )}
            {s.rank.length === 0 ? (
              <p>No node can run this monitor right now.</p>
            ) : isOneRunner(s.mode) ? (
              <OneRunner s={s} nameOf={nameOf} />
            ) : (
              <div className="space-y-1">
                <h3 className="text-muted-foreground">Assigned nodes</h3>
                <ul aria-label="Assigned nodes" className="flex flex-wrap gap-2">
                  {(s.assigned.length > 0 ? s.assigned : s.rank.map((n) => n.node_id)).map((n) => (
                    <li key={n}>
                      <Badge variant="outline">{nameOf(n)}</Badge>
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </>
        )}
      </CardContent>
    </Card>
  )
}

type Schedule = components['schemas']['MonitorScheduleResponse']

function OneRunner({ s, nameOf }: { s: Schedule; nameOf: (id: string) => string }) {
  const last = s.last_run
  return (
    <>
      <div className="space-y-1">
        <h3 className="text-muted-foreground">Rotation</h3>
        <ol aria-label="Rotation" className="list-decimal space-y-0.5 pl-5">
          {s.rank.map((n) => (
            <li key={n.node_id}>
              {n.name} <span className="text-muted-foreground">({n.region})</span>
            </li>
          ))}
        </ol>
      </div>
      {last && (
        <p>
          <span className="text-muted-foreground">Last run:</span> {nameOf(last.node_id)}, {last.verdict.replaceAll('_', ' ')},{' '}
          {formatRelative(last.observed_at)}
        </p>
      )}
      <div className="space-y-1">
        <h3 className="text-muted-foreground">Next windows</h3>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Window</TableHead>
              <TableHead>Runs on</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {s.windows.map((w, i) => (
              <TableRow key={w.start}>
                <TableCell>{i === 0 ? 'Now' : formatRelative(w.start)}</TableCell>
                <TableCell>{w.owner ? nameOf(w.owner) : '—'}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </div>
    </>
  )
}
