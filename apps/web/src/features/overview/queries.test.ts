import { afterEach, describe, expect, it } from 'vitest'
import { healthQuery } from '@/features/system/queries'
import { liveStore } from '@/live/status'
import { incidentsSummaryQuery, meshQuery, monitorsSummaryQuery, newestOpenIncidentsQuery, recentAuditQuery } from './queries'

/** A `refetchInterval` as TanStack Query resolves it (a function is called at each reschedule). */
const interval = (o: { refetchInterval?: unknown }) =>
  typeof o.refetchInterval === 'function' ? (o.refetchInterval as () => unknown)() : o.refetchInterval

afterEach(() => liveStore.set({ state: 'off' }))

describe('polling', () => {
  it('health, mesh and the summaries poll (10 s) without the live stream; audit refetches on focus only', () => {
    expect(interval(healthQuery())).toBe(10_000)
    expect(interval(meshQuery())).toBe(10_000)
    expect(interval(monitorsSummaryQuery())).toBe(10_000)
    expect(interval(incidentsSummaryQuery())).toBe(10_000)
    expect(interval(newestOpenIncidentsQuery())).toBe(10_000)
    expect(recentAuditQuery().refetchInterval).toBeUndefined()
  })

  it('while live, the summaries and newest-open back off to a minute; health and mesh stay on 10 s', () => {
    liveStore.set({ state: 'live', topics: ['health', 'incidents', 'mesh'] })
    expect(interval(monitorsSummaryQuery())).toBe(60_000)
    expect(interval(incidentsSummaryQuery())).toBe(60_000)
    expect(interval(newestOpenIncidentsQuery())).toBe(60_000)
    expect(interval(healthQuery())).toBe(10_000)
    expect(interval(meshQuery())).toBe(10_000)
  })
})
