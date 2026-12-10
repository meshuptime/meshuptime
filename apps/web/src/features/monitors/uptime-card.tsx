import { useQuery } from '@tanstack/react-query'
import { useState } from 'react'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { formatRelative } from '@/lib/format'
import { NotApplicableNotice } from './node-label'
import { useNodeName } from './node-name'
import { isNotApplicable, UPTIME_WINDOWS, uptimeQuery } from './queries'

/** Percentage floored to 3 decimals, so 0.9999996 reads 99.999%, never an overstated 100.000%. */
function formatRatio(ratio: number): string {
  return `${(Math.floor(ratio * 1e5 + 1e-6) / 1e3).toFixed(3)}%`
}

function Stat({ label, value, id }: { label: string; value: string; id: string }) {
  return (
    <div>
      <dt className="text-muted-foreground text-xs">{label}</dt>
      <dd data-testid={id} className="text-lg font-semibold tabular-nums">
        {value}
      </dd>
    </div>
  )
}

/** This node's uptime over a selectable window. Probe errors are shown apart: they are not downtime. */
export function UptimeCard({ id }: { id: string }) {
  const [hours, setHours] = useState<number>(24)
  const q = useQuery(uptimeQuery(id, hours))
  const nodeName = useNodeName()
  const u = q.data
  const notApplicable = !u && isNotApplicable(q.error)

  return (
    <Card>
      <CardHeader>
        <CardTitle>Uptime</CardTitle>
        <CardAction role="group" aria-label="Uptime window" className="flex gap-1">
          {UPTIME_WINDOWS.map((w) => (
            <Button
              key={w.hours}
              size="sm"
              variant={w.hours === hours ? 'secondary' : 'ghost'}
              aria-pressed={w.hours === hours}
              onClick={() => setHours(w.hours)}
            >
              {w.label}
            </Button>
          ))}
        </CardAction>
      </CardHeader>
      <CardContent className="space-y-3">
        {notApplicable ? (
          <NotApplicableNotice />
        ) : (
          <>
            {q.isError && <ProblemNotice error={q.error} />}
            {q.isPending ? (
              <Skeleton className="h-20 w-full" />
            ) : u ? (
              <>
                {u.ratio == null ? (
                  <p className="text-lg font-semibold">No checks yet</p>
                ) : (
                  <p data-testid="uptime-ratio" className="text-2xl font-semibold tabular-nums">
                    {formatRatio(u.ratio)}
                  </p>
                )}
                <dl className="grid grid-cols-2 gap-4 sm:grid-cols-5">
                  <Stat label="Up" value={String(u.up)} id="uptime-up" />
                  <Stat label="Down" value={String(u.down)} id="uptime-down" />
                  <Stat label="Couldn't check" value={String(u.probe_errors)} id="uptime-probe-errors" />
                  <Stat label="Avg latency" value={u.latency_avg_ms != null ? `${u.latency_avg_ms} ms` : '—'} id="uptime-avg" />
                  <Stat label="Max latency" value={u.latency_max_ms != null ? `${u.latency_max_ms} ms` : '—'} id="uptime-max" />
                </dl>
                <p className="text-muted-foreground text-xs">
                  As checked by node <span title={u.node_id}>{nodeName(u.node_id)}</span>, since{' '}
                  <time dateTime={u.since}>{formatRelative(u.since)}</time>. Checks it couldn't run don't count as downtime.
                </p>
              </>
            ) : null}
          </>
        )}
      </CardContent>
    </Card>
  )
}
