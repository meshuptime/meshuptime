import type { Query } from '@tanstack/react-query'
import { afterEach, describe, expect, it } from 'vitest'
import { incidentQuery, incidentsQuery, monitorActiveMaintenanceQuery, monitorIncidentSummaryQuery, monitorLatestIncidentsQuery } from '@/features/incidents/queries'
import { windowsQuery } from '@/features/maintenance/queries'
import { monitorHealthQuery, monitorsHealthQuery } from '@/features/monitors/queries'
import { nodeQuery, nodesQuery } from '@/features/nodes/queries'
import { logQuery } from '@/features/notifications/log-queries'
import { incidentsSummaryQuery, meshQuery, monitorsSummaryQuery, newestOpenIncidentsQuery } from '@/features/overview/queries'
import { healthQuery } from '@/features/system/queries'
import { announcementsSummaryQuery } from '@/features/announcements/queries'
import { statusPagesSummaryQuery } from '@/features/status-pages/queries'
import { LIVE_POLL_MS, liveStore, type LiveTopic } from './status'

type Interval = number | false | undefined | ((q: Query) => number | false | undefined)
const interval = (o: { refetchInterval?: unknown }) => {
  const r = o.refetchInterval as Interval
  return typeof r === 'function' ? r({} as Query) : r
}

const live = (...topics: LiveTopic[]) => liveStore.set({ state: 'live', topics })

afterEach(() => liveStore.set({ state: 'off' }))

const COVERED: [LiveTopic, string, () => { refetchInterval?: unknown }][] = [
  ['health', 'monitors health', () => monitorsHealthQuery()],
  ['health', 'monitors summary', () => monitorsSummaryQuery()],
  ['incidents', 'incident list', () => incidentsQuery({ state: 'open' })],
  ['incidents', 'maintenance list', () => windowsQuery()],
  ['incidents', 'incident detail', () => incidentQuery('i1')],
  ['incidents', 'incidents summary', () => incidentsSummaryQuery()],
  ['incidents', 'newest open', () => newestOpenIncidentsQuery()],
  ['incidents', 'monitor section summary', () => monitorIncidentSummaryQuery('m1')],
  ['incidents', 'monitor section latest', () => monitorLatestIncidentsQuery('m1')],
  ['incidents', 'monitor section maintenance', () => monitorActiveMaintenanceQuery('m1')],
  ['mesh', 'nodes list', () => nodesQuery()],
  ['mesh', 'node detail', () => nodeQuery('n1')],
  ['status_pages', 'status pages summary', statusPagesSummaryQuery],
  ['announcements', 'announcements summary', announcementsSummaryQuery],
]

describe('covered queries', () => {
  it.each(COVERED)('%s / %s: 10 s while polling, about a minute while its topic is live', (topic, _name, make) => {
    expect(interval(make())).toBe(10_000)
    live(topic)
    expect(interval(make())).toBe(LIVE_POLL_MS)
    expect(LIVE_POLL_MS).toBe(60_000)
  })

  it.each(COVERED)('%s / %s: stays on 10 s when the stream is live without its topic', (topic, _name, make) => {
    live(...(['health', 'incidents', 'mesh', 'status_pages', 'announcements'] as const).filter((t) => t !== topic))
    expect(interval(make())).toBe(10_000)
  })

  it.each(COVERED)('%s / %s: the switch applies to options built before it (read at each tick)', (topic, _name, make) => {
    const opts = make()
    live(topic)
    expect(interval(opts)).toBe(LIVE_POLL_MS)
    liveStore.set({ state: 'retrying', reason: 'failed' })
    expect(interval(opts)).toBe(10_000)
  })
})

describe('queries the stream does not cover keep 10 s', () => {
  it.each([
    ['system health', () => healthQuery()],
    ['mesh (transport telemetry, peer readiness)', () => meshQuery()],
    ['one monitor health (per-probe verdicts)', () => monitorHealthQuery('m1')],
    ['notification log', () => logQuery({})],
  ] as const)('%s', (_name, make) => {
    live('health', 'incidents', 'mesh')
    expect(interval(make())).toBe(10_000)
  })
})
