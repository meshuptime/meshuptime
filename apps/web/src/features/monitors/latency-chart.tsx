import { useQuery } from '@tanstack/react-query'
import { useCallback, useId, useState } from 'react'
import { formatLatency } from '@/lib/format'
import { latencyPoints, latencySegments, type Observation } from './latency'
import { useNodeName } from './node-name'
import { uptimeQuery } from './queries'

/** The window of the summary line, in hours: the same default as the uptime card, so they share one request. */
const SUMMARY_HOURS = 24

const H = 200
const PAD = { l: 54, r: 12, t: 12, b: 24 }

/** Round the axis maximum up to a clean tick step. */
function niceMax(max: number): { top: number; step: number } {
  const raw = Math.max(max, 1) / 4
  const mag = 10 ** Math.floor(Math.log10(raw))
  const step = ([1, 2, 5, 10].find((m) => m * mag >= raw) ?? 10) * mag
  return { top: Math.ceil(Math.max(max, 1) / step) * step, step }
}

/**
 * The summary line: the API's average and maximum latency over this node's hourly rollups for the last
 * `SUMMARY_HOURS` hours. Nothing here is computed from the plotted points, which are only the loaded checks.
 */
function useLatencySummary(monitorId: string): string {
  // The uptime card asks for the same window: a short staleTime lets it share that response instead of refetching.
  const q = useQuery({ ...uptimeQuery(monitorId, SUMMARY_HOURS), staleTime: 30_000 })
  const nodeName = useNodeName()
  if (q.isPending) return 'Loading the latency summary…'
  if (!q.data) return 'Latency summary unavailable.'
  const where = `the last ${SUMMARY_HOURS} hours on ${nodeName(q.data.node_id)} (hourly rollups)`
  const { latency_avg_ms: avg, latency_max_ms: max } = q.data
  if (avg == null && max == null) return `No latency recorded in ${where}.`
  return `Last ${SUMMARY_HOURS} hours on ${nodeName(q.data.node_id)} (hourly rollups): avg ${formatLatency(avg)}, max ${formatLatency(max)}.`
}

/**
 * One line of latency over time from the loaded observations. Down checks are marked in the destructive
 * colour; `probe_error` checks and checks without latency break the line. A single series, so no legend: the title names it.
 */
export function LatencyChart({ rows, nodeLabel, monitorId }: { rows: Observation[]; nodeLabel: string; monitorId: string }) {
  const points = latencyPoints(rows)
  const [hover, setHover] = useState<number | null>(null)
  const titleId = useId()
  const summary = useLatencySummary(monitorId)
  // Size the plot to its panel, keeping SVG text and markers at a readable size as the sidebar moves.
  const [width, setWidth] = useState(640)
  const measure = useCallback((element: HTMLDivElement | null) => {
    if (!element) return
    const observer = new ResizeObserver(([entry]) => {
      if (entry.contentRect.width > 0) setWidth(entry.contentRect.width)
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])

  if (points.length === 0) return <p className="text-muted-foreground text-sm">No latency data in the loaded checks.</p>

  const { top, step } = niceMax(Math.max(0, ...points.map((p) => p.ms ?? 0)))
  const t0 = points[0].t
  const t1 = points[points.length - 1].t
  const x = (t: number) => PAD.l + (t1 === t0 ? 0.5 : (t - t0) / (t1 - t0)) * (width - PAD.l - PAD.r)
  const y = (ms: number | null) => (ms == null ? H - PAD.b : PAD.t + (1 - ms / top) * (H - PAD.t - PAD.b))
  const ticks = Array.from({ length: Math.round(top / step) + 1 }, (_, i) => i * step)
  const segments = latencySegments(points)
  const path = segments
    .filter((seg) => seg.length > 1)
    .map((seg) => seg.map((p, i) => `${i === 0 ? 'M' : 'L'}${x(p.t).toFixed(1)},${y(p.ms).toFixed(1)}`).join(' '))
    .join(' ')
  const hp = hover != null ? points[hover] : null
  // Anchor the same fraction of the tooltip and the plot so even the end points stay inside the card.
  const position = hp ? (x(hp.t) / width) * 100 : 0
  const fmt = new Intl.DateTimeFormat('en', { hour: '2-digit', minute: '2-digit', month: 'short', day: 'numeric' })

  function nearest(e: React.MouseEvent<SVGSVGElement>) {
    const box = e.currentTarget.getBoundingClientRect()
    const px = ((e.clientX - box.left) / box.width) * width
    let best = 0
    for (let i = 1; i < points.length; i++) if (Math.abs(x(points[i].t) - px) < Math.abs(x(points[best].t) - px)) best = i
    setHover(best)
  }

  return (
    <figure className="space-y-2 wrap-anywhere">
      <figcaption id={titleId} className="text-muted-foreground text-xs">
        Latency in milliseconds (ms) by check, as checked by {nodeLabel}. Loaded checks only.
      </figcaption>
      <div ref={measure} className="relative">
        <svg
          viewBox={`0 0 ${width} ${H}`}
          height={H}
          className="w-full"
          role="img"
          aria-labelledby={titleId}
          aria-describedby={`${titleId}-s`}
          onMouseMove={nearest}
          onMouseLeave={() => setHover(null)}
        >
          {ticks.map((v) => (
            <g key={v}>
              <line x1={PAD.l} x2={width - PAD.r} y1={y(v)} y2={y(v)} stroke="var(--border)" strokeWidth={1} />
              <text x={PAD.l - 6} y={y(v)} textAnchor="end" dominantBaseline="middle" fontSize={12} fill="var(--muted-foreground)">
                {v}
              </text>
            </g>
          ))}
          <text x={width < 320 ? 0 : PAD.l} y={H - 6} fontSize={12} fill="var(--muted-foreground)">
            {fmt.format(t0)}
          </text>
          <text x={width - PAD.r} y={H - 6} textAnchor="end" fontSize={12} fill="var(--muted-foreground)">
            {fmt.format(t1)}
          </text>
          <path d={path} fill="none" stroke="var(--chart-2)" strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" />
          {segments
            .filter((seg) => seg.length === 1)
            .map((seg, i) => (
              <circle key={i} cx={x(seg[0].t)} cy={y(seg[0].ms)} r={4} fill="var(--chart-2)" />
            ))}
          {points.map((p, i) =>
            p.down && p.ms == null ? (
              <line
                key={i}
                data-testid="down-no-latency"
                x1={x(p.t)}
                x2={x(p.t)}
                y1={H - PAD.b - 12}
                y2={H - PAD.b}
                stroke="var(--destructive)"
                strokeWidth={3}
                strokeLinecap="round"
              />
            ) : p.down ? (
              <circle
                key={i}
                data-testid="down-point"
                cx={x(p.t)}
                cy={y(p.ms)}
                r={4}
                fill="var(--destructive)"
                stroke="var(--card)"
                strokeWidth={2}
              />
            ) : null,
          )}
          {hp && (
            <g pointerEvents="none">
              <line x1={x(hp.t)} x2={x(hp.t)} y1={PAD.t} y2={H - PAD.b} stroke="var(--muted-foreground)" strokeWidth={1} />
              <circle cx={x(hp.t)} cy={y(hp.ms)} r={4} fill={hp.down ? 'var(--destructive)' : 'var(--chart-2)'} stroke="var(--card)" strokeWidth={2} />
            </g>
          )}
        </svg>
        {hp && (
          <div
            className="pointer-events-none absolute top-0 w-max max-w-full rounded-md border bg-popover px-2 py-1 text-xs text-popover-foreground shadow-sm"
            style={{ left: `${position}%`, transform: `translateX(-${position}%)` }}
          >
            {fmt.format(hp.t)}: {hp.ms != null ? formatLatency(hp.ms) : 'no latency recorded'}{hp.down ? ' (down)' : ''}
          </div>
        )}
      </div>
      <p id={`${titleId}-s`} data-testid="latency-summary" className="text-sm">
        {summary}
      </p>
      <p className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
        <span className="inline-flex items-center gap-1">
          <span className="inline-block h-0.5 w-4" style={{ background: 'var(--chart-2)' }} />
          latency
        </span>
        <span className="inline-flex items-center gap-1">
          <span className="inline-block size-2 shrink-0 rounded-full" style={{ background: 'var(--destructive)' }} />
          down check (a tick on the axis when no latency was recorded)
        </span>
      </p>
    </figure>
  )
}
