import { useQuery } from '@tanstack/react-query'
import { ProblemNotice } from '@/components/problem-notice'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { formatLatency, formatRelative } from '@/lib/format'
import { reasonLabel } from './health'
import { HealthBadge } from './health-badge'
import { useNodeName } from './node-name'
import { monitorHealthQuery } from './queries'

const VERDICT: Record<string, string> = { up: 'up', down: 'down', probe_error: "couldn't check" }

/** The mesh-wide verdict as this node computes it, with every probe node's verdict. */
export function HealthCard({ id }: { id: string }) {
  const q = useQuery(monitorHealthQuery(id))
  const nodeName = useNodeName()
  const h = q.data

  return (
    <Card>
      <CardHeader>
        <CardTitle>Health</CardTitle>
        <p className="text-muted-foreground text-xs">Mesh-wide verdict, as this node computes it.</p>
      </CardHeader>
      <CardContent className="space-y-3">
        {q.isError && <ProblemNotice error={q.error} />}
        {q.isPending ? (
          <Skeleton className="h-20 w-full" />
        ) : h ? (
          <>
            <div className="flex flex-wrap items-center gap-3 text-sm">
              <HealthBadge health={h} />
              <span className="text-muted-foreground">
                {h.counted} counted, {h.failing} failing
              </span>
            </div>
            {h.probes.length === 0 ? (
              <p className="text-muted-foreground text-sm">No probe has reported yet.</p>
            ) : (
              <Table scrollLabel="Probe results">
                <TableHeader>
                  <TableRow>
                    <TableHead>Node</TableHead>
                    <TableHead>Region</TableHead>
                    <TableHead>Verdict</TableHead>
                    <TableHead>Latency</TableHead>
                    <TableHead>Observed</TableHead>
                    <TableHead>Excluded</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {h.probes.map((p) => (
                    <TableRow key={p.node_id}>
                      <TableCell title={p.node_id} className="min-w-32 whitespace-normal wrap-anywhere">{nodeName(p.node_id)}</TableCell>
                      <TableCell>{p.region}</TableCell>
                      <TableCell>
                        <span className={p.verdict === 'down' ? 'text-destructive' : p.verdict === 'probe_error' ? 'text-muted-foreground' : ''}>
                          {VERDICT[p.verdict] ?? p.verdict}
                        </span>
                        {p.verdict === 'probe_error' && p.message && (
                          <span className="block min-w-40 max-w-xs text-xs whitespace-normal text-muted-foreground wrap-anywhere">{p.message}</span>
                        )}
                      </TableCell>
                      <TableCell>{formatLatency(p.latency_ms)}</TableCell>
                      <TableCell>
                        <time dateTime={p.observed_at}>{formatRelative(p.observed_at)}</time>
                      </TableCell>
                      <TableCell className="text-muted-foreground">{p.excluded ? reasonLabel(p.excluded) : '—'}</TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            )}
          </>
        ) : null}
      </CardContent>
    </Card>
  )
}
