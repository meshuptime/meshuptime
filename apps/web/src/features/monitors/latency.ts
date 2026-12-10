import type { components } from '@/api/schema'

export type Observation = components['schemas']['ObservationResponse']

export interface LatencyPoint {
  t: number
  /** Null when the probe recorded no latency (TCP/TLS failures, timeouts, refused connections). */
  ms: number | null
  down: boolean
  /** A row left out (a `probe_error`) sits between the previous point and this one: the line must not bridge it. */
  breakBefore: boolean
}

type TimedPoint = LatencyPoint & { ms: number }

/**
 * Chartable checks, oldest first. `probe_error` rows (the node couldn't check) are left out but still break the
 * line; rows without latency are kept (a down check with no latency must stay visible).
 */
export function latencyPoints(rows: Observation[]): LatencyPoint[] {
  const sorted = rows
    .map((o) => ({ o, t: Date.parse(o.started_at) }))
    .filter((r) => !Number.isNaN(r.t))
    .sort((a, b) => a.t - b.t)
  const out: LatencyPoint[] = []
  let gap = false
  for (const { o, t } of sorted) {
    if (o.outcome === 'probe_error') {
      gap = true
      continue
    }
    out.push({ t, ms: o.latency_ms ?? null, down: o.outcome === 'down', breakBefore: gap })
    gap = false
  }
  return out
}

/** Runs of consecutive points that have latency and no gap between them; the line is drawn per run. */
export function latencySegments(points: LatencyPoint[]): TimedPoint[][] {
  const segs: TimedPoint[][] = []
  let cur: TimedPoint[] | null = null
  for (const p of points) {
    if (p.ms == null) {
      cur = null
      continue
    }
    if (!cur || p.breakBefore) {
      cur = []
      segs.push(cur)
    }
    cur.push(p as TimedPoint)
  }
  return segs
}
