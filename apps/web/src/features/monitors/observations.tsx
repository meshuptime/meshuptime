import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useMemo } from 'react'
import { ProblemNotice } from '@/components/problem-notice'
import { TableDetail } from '@/components/table-detail'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { formatLatency, formatRelative } from '@/lib/format'
import type { Observation } from './latency'
import { LatencyChart } from './latency-chart'
import { NotApplicableNotice } from './node-label'
import { useNodeName } from './node-name'
import { isNotApplicable, observationsHeadQuery, observationsQuery } from './queries'

const OUTCOME: Record<string, { label: string; className: string }> = {
  up: { label: 'up', className: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400' },
  down: { label: 'down', className: 'bg-destructive/15 text-destructive' },
  probe_error: { label: "couldn't check", className: 'bg-muted text-muted-foreground' },
}

function OutcomeBadge({ outcome }: { outcome: string }) {
  const o = OUTCOME[outcome] ?? { label: outcome, className: 'bg-muted text-muted-foreground' }
  return (
    <Badge variant="secondary" className={`border-0 ${o.className}`}>
      {o.label}
    </Badge>
  )
}

/** Latency chart and observation history, both as checked by this node. */
export function ObservationsCard({ id }: { id: string }) {
  const qc = useQueryClient()
  const q = useInfiniteQuery(observationsQuery(id))
  // Derived from the cache, not local state, so it survives a remount: once more than one page is loaded the
  // infinite query stops polling and a separate page-1 poll takes over.
  const paged = (q.data?.pages.length ?? 0) > 1
  const head = useQuery(observationsHeadQuery(id, paged))
  // Everything shown comes from one node: the one that answered the first loaded page. A page or head poll from
  // another node (failover, DNS benching, a balancer without affinity) is held back until the reset below.
  const nodeId = q.data?.pages[0]?.node_id
  const headNode = paged ? head.data?.node_id : undefined
  const headItems = paged && head.data && head.data.node_id === nodeId ? head.data.items : undefined
  const foreignPage = q.data?.pages.some((p) => p.node_id !== nodeId) ?? false
  const nodeName = useNodeName()
  // The polled newest page and the fixed older pages can overlap or shift across a boundary: keep each id once
  // and always order newest first (by start time, then id), whatever order the pages arrived in.
  const rows = useMemo(() => {
    const seen = new Set<string>()
    const out: Observation[] = []
    for (const items of [headItems ?? [], ...(q.data?.pages ?? []).filter((p) => p.node_id === nodeId).map((p) => p.items)]) {
      for (const o of items) {
        if (!seen.has(o.id)) {
          seen.add(o.id)
          out.push(o)
        }
      }
    }
    return out.sort((a, b) => Date.parse(b.started_at) - Date.parse(a.started_at) || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0))
  }, [q.data, headItems, nodeId])

  // More new rows than one page arrived between polls: the head page no longer reaches the loaded rows, so
  // older rows would silently go missing. Start over from the newest page instead.
  const firstPage = q.data?.pages[0]?.items
  // Another node answered (the head poll or a newly loaded page): start over so rows and label share one node.
  const nodeChanged = foreignPage || (headNode != null && headNode !== nodeId)
  useEffect(() => {
    if (!nodeChanged) return
    qc.removeQueries({ queryKey: observationsHeadQuery(id, true).queryKey })
    void qc.resetQueries({ queryKey: observationsQuery(id).queryKey })
  }, [nodeChanged, id, qc])
  useEffect(() => {
    if (!headItems?.length || !firstPage?.length) return
    const oldestHead = Math.min(...headItems.map((o) => Date.parse(o.started_at)))
    const newestLoaded = Math.max(...firstPage.map((o) => Date.parse(o.started_at)))
    if (oldestHead > newestLoaded) {
      qc.removeQueries({ queryKey: observationsHeadQuery(id, true).queryKey })
      void qc.resetQueries({ queryKey: observationsQuery(id).queryKey })
    }
  }, [headItems, firstPage, id, qc])
  const label = nodeId ? nodeName(nodeId) : 'this node'
  const notApplicable = !q.data && isNotApplicable(q.error)

  return (
    <Card>
      <CardHeader>
        <CardTitle>Observations</CardTitle>
        {nodeId && (
          <p className="text-muted-foreground text-xs wrap-anywhere">
            As checked by node <span title={nodeId}>{label}</span>, newest first.
          </p>
        )}
      </CardHeader>
      <CardContent className="space-y-4">
        {notApplicable ? (
          <NotApplicableNotice />
        ) : q.isPending ? (
          <Skeleton className="h-40 w-full" />
        ) : !q.data ? (
          <ProblemNotice error={q.error} />
        ) : (
          <>
            {q.isError && <ProblemNotice error={q.error} />}
            {paged && head.isError && (isNotApplicable(head.error) ? <NotApplicableNotice /> : <ProblemNotice error={head.error} />)}
            <LatencyChart rows={rows} nodeLabel={label} monitorId={id} />
            <Table scrollLabel="Observation history">
              <TableHeader>
                <TableRow>
                  <TableHead>Started</TableHead>
                  <TableHead>Outcome</TableHead>
                  <TableHead>Latency</TableHead>
                  <TableHead>HTTP</TableHead>
                  <TableHead>Failure</TableHead>
                  <TableHead>Message</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.length === 0 ? (
                  <TableRow>
                    <TableCell colSpan={6} className="text-muted-foreground h-20 text-center">
                      No observations yet.
                    </TableCell>
                  </TableRow>
                ) : (
                  rows.map((o) => (
                    <TableRow key={o.id}>
                      <TableCell>
                        <time dateTime={o.started_at} title={o.started_at}>
                          {formatRelative(o.started_at)}
                        </time>
                      </TableCell>
                      <TableCell>
                        <OutcomeBadge outcome={o.outcome} />
                      </TableCell>
                      <TableCell>{formatLatency(o.latency_ms)}</TableCell>
                      <TableCell>{o.status ?? '—'}</TableCell>
                      <TableCell>{o.failure ?? '—'}</TableCell>
                      <TableCell>{o.message ? <TableDetail text={o.message} /> : '—'}</TableCell>
                    </TableRow>
                  ))
                )}
              </TableBody>
            </Table>
            {q.hasNextPage && (
              <div className="flex justify-center">
                <Button
                  variant="outline"
                  onClick={() => {
                    // Seed the head poll with the loaded page 1 so enabling it does not refetch at once.
                    if (!paged && q.data) qc.setQueryData(observationsHeadQuery(id, true).queryKey, q.data.pages[0])
                    void q.fetchNextPage()
                  }}
                  disabled={q.isFetchingNextPage}
                >
                  {q.isFetchingNextPage ? 'Loading…' : 'Load more'}
                </Button>
              </div>
            )}
          </>
        )}
      </CardContent>
    </Card>
  )
}
