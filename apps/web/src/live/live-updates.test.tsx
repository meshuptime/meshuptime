import { QueryClientProvider, QueryObserver, type QueryClient, type QueryKey } from '@tanstack/react-query'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { StrictMode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { sessionQuery, type Session } from '@/auth/session'
import { TooltipProvider } from '@/components/ui/tooltip'
import { createQueryClient } from '@/router'
import { renderApp } from '../../test/app'
import { mockEventStream, mockEventStreamStatus } from '../../test/events'
import { IREAD, mockMonitorNames } from '../../test/incidents'
import { sessionBody } from '../../test/monitors'
import { server } from '../../test/msw'
import {
  incidentQuery,
  incidentsQuery,
  monitorIncidentSummaryQuery,
  monitorNamesQuery,
} from '@/features/incidents/queries'
import {
  allRevisionsQuery,
  monitorHealthQuery,
  monitorQuery,
  monitorsHealthQuery,
  monitorsQuery,
  observationsHeadQuery,
  observationsQuery,
  revisionsQuery,
  uptimeQuery,
} from '@/features/monitors/queries'
import { nodeQuery, nodesQuery } from '@/features/nodes/queries'
import { logQuery } from '@/features/notifications/log-queries'
import { incidentsSummaryQuery, meshQuery, monitorsSummaryQuery, newestOpenIncidentsQuery } from '@/features/overview/queries'
import { healthQuery } from '@/features/system/queries'
import { statusPagesQuery, statusPagesSummaryQuery } from '@/features/status-pages/queries'
import { announcementsQuery, announcementsSummaryQuery } from '@/features/announcements/queries'
import { LiveIndicator } from './live-indicator'
import { LiveUpdates } from './live-updates'
import { liveStore } from './status'

const ALL = ['monitors:read', 'incidents:read', 'mesh:read', 'status_pages:read', 'announcements:read']

/**
 * Inactive queries, one per view family, keyed by the real query factories (so a key that moves breaks the test): an
 * invalidation marks them without refetching, so nothing races.
 */
const SEEDS: Record<'monitors' | 'incidents' | 'mesh' | 'status_pages' | 'announcements' | 'other', QueryKey[]> = {
  monitors: [
    monitorsQuery({}).queryKey,
    monitorQuery('m1').queryKey,
    monitorsHealthQuery().queryKey,
    monitorsSummaryQuery().queryKey,
    monitorNamesQuery().queryKey,
  ],
  incidents: [
    incidentsQuery({ state: 'open' }).queryKey,
    incidentQuery('i1').queryKey,
    incidentsSummaryQuery().queryKey,
    newestOpenIncidentsQuery().queryKey,
    monitorIncidentSummaryQuery('m1').queryKey,
  ],
  mesh: [meshQuery().queryKey, nodesQuery().queryKey, nodeQuery('n1').queryKey],
  status_pages: [statusPagesQuery({}).queryKey, statusPagesSummaryQuery().queryKey],
  announcements: [announcementsQuery({}).queryKey, announcementsSummaryQuery().queryKey],
  other: [healthQuery().queryKey, logQuery({}).queryKey],
}
const ALL_SEEDS = Object.values(SEEDS).flat()

function seed(qc: QueryClient) {
  for (const key of ALL_SEEDS) qc.setQueryData(key, { seeded: key })
}
/** How many refresh rounds of the health views a spy on `invalidateQueries` saw (each invalidates the summary once). */
const rounds = (spy: { mock: { calls: unknown[][] } }) =>
  spy.mock.calls.filter(([f]) => JSON.stringify((f as { queryKey?: unknown } | undefined)?.queryKey) === '["monitors","summary"]')
    .length
const invalidated = (qc: QueryClient, keys: QueryKey[]) => keys.map((k) => qc.getQueryState(k)?.isInvalidated ?? false)
const none = (keys: QueryKey[]) => keys.map(() => false)
const all = (keys: QueryKey[]) => keys.map(() => true)

let sessionGets = 0
function mockSession(permissions: string[]) {
  sessionGets = 0
  server.use(
    http.get('/api/v1/auth/session', () => {
      sessionGets++
      return HttpResponse.json(sessionBody(permissions))
    }),
  )
}

function mount(permissions: string[], opts: { strict?: boolean } = {}) {
  mockSession(permissions)
  const qc = createQueryClient()
  qc.setDefaultOptions({ queries: { retry: false } })
  seed(qc)
  const tree = (
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <LiveUpdates>
          <LiveIndicator />
        </LiveUpdates>
      </TooltipProvider>
    </QueryClientProvider>
  )
  // StrictMode's double effect only shows when the first mount already has topics: start from a cached session.
  if (opts.strict) qc.setQueryData(sessionQuery.queryKey, sessionBody(permissions) as unknown as Session)
  const utils = render(opts.strict ? <StrictMode>{tree}</StrictMode> : tree)
  return { qc, ...utils }
}

/** An active query on `key` whose fetches the test counts and settles by hand. */
function watch(qc: QueryClient, key: QueryKey) {
  const fetches: { signal: AbortSignal; settle: () => void }[] = []
  const observer = new QueryObserver(qc, {
    queryKey: key,
    retry: false,
    staleTime: Infinity, // the seeded data is fresh: only an invalidation refetches it
    queryFn: ({ signal }) =>
      new Promise<unknown>((resolve) => {
        fetches.push({ signal, settle: () => resolve({ fetched: fetches.length }) })
      }),
  })
  const unsubscribe = observer.subscribe(() => {})
  return { fetches, unsubscribe }
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})
afterEach(() => vi.restoreAllMocks())

describe('topics follow the session permissions', () => {
  it.each([
    [['monitors:read'], 'health'],
    [['incidents:read', 'users:read'], 'incidents'],
    [['mesh:read', 'nodes:read'], 'mesh'],
    [['status_pages:read'], 'status_pages'],
    [['announcements:read'], 'announcements'],
    [ALL, 'health,incidents,mesh,status_pages,announcements'],
  ])('%j subscribes to %s', async (permissions, topics) => {
    const { conns } = mockEventStream()
    mount(permissions)
    await waitFor(() => expect(conns).toHaveLength(1))
    expect(conns[0].topics).toBe(topics)
  })

  it('no readable topic: no stream at all, and the indicator says polling', async () => {
    let requested = false
    server.use(
      http.get('/api/v1/events', () => {
        requested = true
        return new Promise<never>(() => {})
      }),
    )
    mount(['users:read', 'nodes:read', 'system:read'])
    await waitFor(() => expect(sessionGets).toBe(1))
    await new Promise((r) => setTimeout(r, 50))
    expect(requested).toBe(false)
    expect(liveStore.get()).toEqual({ state: 'off' })
    expect(screen.getByText('Polling')).toBeInTheDocument()
  })
})

describe('each event refreshes its views (invalidation only)', () => {
  it.each([
    ['monitor.health', 'monitors'],
    ['monitor.removed', 'monitors'],
    ['health.reload', 'monitors'],
    ['incident.changed', 'incidents'],
    ['incidents.reload', 'incidents'],
    ['mesh.member', 'mesh'],
    ['mesh.local', 'mesh'],
    ['status_page.changed', 'status_pages'],
    ['status_page.removed', 'status_pages'],
    ['status_pages.reload', 'status_pages'],
    ['announcement.changed', 'announcements'],
    ['announcement.removed', 'announcements'],
    ['announcements.reload', 'announcements'],
  ] as const)('%s → the %s views', async (kind, family) => {
    const { conns } = mockEventStream()
    const { qc } = mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    const before = new Map(ALL_SEEDS.map((k) => [JSON.stringify(k), qc.getQueryData(k)]))
    conns[0].send(kind, { id: 'b-1', data: { monitor_id: 'm1', state: 'down', incident_id: 'i1', node_id: 'n1', isolated: true } })
    await waitFor(() => expect(invalidated(qc, SEEDS[family])).toEqual(all(SEEDS[family])))
    for (const other of (Object.keys(SEEDS) as (keyof typeof SEEDS)[]).filter((f) => f !== family)) {
      expect(invalidated(qc, SEEDS[other])).toEqual(none(SEEDS[other]))
    }
    // The event's data never reaches a cache: every entry is still the very object it was.
    for (const k of ALL_SEEDS) expect(qc.getQueryData(k)).toBe(before.get(JSON.stringify(k)))
  })

  it('resync refreshes every subscribed topic, and nothing else', async () => {
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read', 'incidents:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('resync')
    await waitFor(() => expect(invalidated(qc, [...SEEDS.monitors, ...SEEDS.incidents])).toEqual(all([...SEEDS.monitors, ...SEEDS.incidents])))
    expect(invalidated(qc, [...SEEDS.mesh, ...SEEDS.other])).toEqual(none([...SEEDS.mesh, ...SEEDS.other]))
  })

  it('kinds this console does not know, and topics it did not ask for, refresh nothing', async () => {
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('something.new')
    conns[0].send('message')
    conns[0].send('constructor')
    conns[0].send('mesh.member') // not subscribed
    conns[0].send('monitor.health') // a marker: once it lands, the others have been handled
    await waitFor(() => expect(invalidated(qc, SEEDS.monitors)).toEqual(all(SEEDS.monitors)))
    expect(invalidated(qc, [...SEEDS.incidents, ...SEEDS.mesh, ...SEEDS.other])).toEqual(
      none([...SEEDS.incidents, ...SEEDS.mesh, ...SEEDS.other]),
    )
  })

  it('a burst of events is coalesced into one refresh', async () => {
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    const spy = vi.spyOn(qc, 'invalidateQueries')
    for (let i = 0; i < 20; i++) conns[0].send('monitor.health', { id: `b-${i}` })
    await waitFor(() => expect(invalidated(qc, SEEDS.monitors)).toEqual(all(SEEDS.monitors)))
    await new Promise((r) => setTimeout(r, 300))
    expect(rounds(spy)).toBe(1) // one refresh, not twenty
  })

  it('however busy the stream, the views refresh at most once every 2 s', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { conns } = mockEventStream()
      const { qc } = mount(['monitors:read'])
      await waitFor(() => expect(conns).toHaveLength(1))
      await screen.findByText('Live')
      const spy = vi.spyOn(qc, 'invalidateQueries')
      conns[0].send('monitor.health')
      await waitFor(() => expect(rounds(spy)).toBe(1)) // a lone event: refreshed at once
      conns[0].send('monitor.health')
      await vi.advanceTimersByTimeAsync(1_500)
      expect(rounds(spy)).toBe(1) // within 2 s of the last refresh: held back
      await vi.advanceTimersByTimeAsync(1_000)
      await waitFor(() => expect(rounds(spy)).toBe(2))
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('connection lifecycle', () => {
  it('end: reconnects after a short backoff, resuming from the last id', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0)
    const { conns } = mockEventStream()
    mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('incident.changed', { id: 'b-41' })
    conns[0].send('end')
    await screen.findByText('Polling')
    await waitFor(() => expect(conns[0].gone).toBe(true))
    await waitFor(() => expect(conns).toHaveLength(2), { timeout: 3000 })
    expect(conns[1].lastEventId).toBe('b-41')
    expect(await screen.findByText('Live')).toBeInTheDocument()
  })

  it('losing the stream goes back to polling and refreshes the covered views at once', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(1) // the first retry waits a full second
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read', 'mesh:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].close()
    await screen.findByText('Polling')
    expect(liveStore.get()).toMatchObject({ state: 'retrying' })
    await waitFor(() => expect(invalidated(qc, [...SEEDS.monitors, ...SEEDS.mesh])).toEqual(all([...SEEDS.monitors, ...SEEDS.mesh])))
    expect(conns).toHaveLength(1) // refreshed on the drop itself, not by the reconnect
    expect(invalidated(qc, SEEDS.incidents)).toEqual(none(SEEDS.incidents))
  })

  it.each([
    ['without an id to resume from, refetches what the gap may have missed', undefined, true],
    ['resuming from an id, leaves it to the replay (or resync)', 'b-5', false],
  ])('a reconnect %s', async (_name, id, refetched) => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      vi.spyOn(Math, 'random').mockReturnValue(0)
      const { conns } = mockEventStream()
      const { qc } = mount(['monitors:read'])
      await waitFor(() => expect(conns).toHaveLength(1))
      await screen.findByText('Live')
      if (id) conns[0].send('something.unknown', { id })
      conns[0].close()
      // The drop itself refreshes; re-seed afterwards so only the reopen can mark them again.
      await waitFor(() => expect(invalidated(qc, SEEDS.monitors)).toEqual(all(SEEDS.monitors)))
      seed(qc)
      await vi.advanceTimersByTimeAsync(500) // the first retry
      await waitFor(() => expect(conns).toHaveLength(2))
      expect(conns[1].lastEventId).toBe(id ?? null)
      await screen.findByText('Live')
      await vi.advanceTimersByTimeAsync(2_500) // past the minimum gap between refresh rounds
      expect(invalidated(qc, SEEDS.monitors)).toEqual(SEEDS.monitors.map(() => refetched))
    } finally {
      vi.useRealTimers()
    }
  })

  it('revoked: stops, says so, and refreshes the session', async () => {
    const { conns } = mockEventStream()
    mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    const gets = sessionGets
    conns[0].send('revoked')
    await screen.findByText('Polling')
    expect(liveStore.get()).toEqual({ state: 'stopped', reason: 'revoked' })
    await waitFor(() => expect(sessionGets).toBeGreaterThan(gets))
    await waitFor(() => expect(conns[0].gone).toBe(true))
  })

  it('403 on connect: stops and refreshes the session', async () => {
    const s = mockEventStreamStatus(403, 'forbidden')
    mount(ALL)
    await waitFor(() => expect(s.calls()).toBe(1))
    await waitFor(() => expect(liveStore.get()).toEqual({ state: 'stopped', reason: 'forbidden' }))
    await waitFor(() => expect(sessionGets).toBeGreaterThan(1))
    expect(screen.getByText('Polling')).toBeInTheDocument()
  })

  it('429 too-many-streams: stays on polling and waits Retry-After', async () => {
    const s = mockEventStreamStatus(429, 'too-many-streams', { 'Retry-After': '120' })
    mount(ALL)
    await waitFor(() => expect(s.calls()).toBe(1))
    await waitFor(() => expect(liveStore.get()).toEqual({ state: 'retrying', reason: 'busy' }))
    expect(screen.getByText('Polling')).toBeInTheDocument()
  })

  it('a new session whose permissions change reconnects with the new topics', async () => {
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read', 'incidents:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    mockSession(['monitors:read'])
    await qc.refetchQueries({ queryKey: ['session'] })
    await waitFor(() => expect(conns).toHaveLength(2))
    expect(conns[0].gone).toBe(true)
    expect(conns[1].topics).toBe('health')
  })

  it('unmount closes the stream and leaves the store off', async () => {
    const { conns } = mockEventStream()
    const { unmount } = mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    unmount()
    await waitFor(() => expect(conns[0].gone).toBe(true))
    expect(liveStore.get()).toEqual({ state: 'off' })
  })

  it('unmount while waiting to reconnect leaves no reconnect behind', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0)
    const { conns } = mockEventStream()
    const { unmount } = mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('end')
    await screen.findByText('Polling')
    unmount()
    await new Promise((r) => setTimeout(r, 800)) // past the 500 ms retry
    expect(conns).toHaveLength(1)
  })
})

describe('the polling switch on a mounted page', () => {
  afterEach(() => vi.useRealTimers())

  it('a covered list polls about once a minute while live, and every 10 s again once the stream is lost', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    mockMonitorNames()
    mockSession(IREAD)
    let lists = 0
    server.use(
      http.get('/api/v1/incidents', () => {
        lists++
        return HttpResponse.json({ items: [] })
      }),
    )
    const { conns } = mockEventStream()
    await renderApp('/incidents')
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    await waitFor(() => expect(lists).toBeGreaterThan(0))

    lists = 0
    await vi.advanceTimersByTimeAsync(25_000)
    // At most one tick: the one scheduled before the stream opened. Polling at 10 s would be two.
    expect(lists).toBeLessThanOrEqual(1)

    // The stream drops and every reconnect fails: refreshed at once, then every 10 s. Without the switch back, the
    // next poll would be the minute tick, still more than 25 s away.
    mockEventStreamStatus(503, 'unavailable')
    conns[0].close()
    await screen.findByText('Polling')
    lists = 0
    await vi.advanceTimersByTimeAsync(25_000)
    expect(lists).toBeGreaterThanOrEqual(2)
  })
})

describe('the top bar', () => {
  it('the top bar says Polling until the stream opens, then Live, with an honest tooltip', async () => {
    const { conns } = mockEventStream()
    server.use(
      http.get('/api/v1/account/passkeys', () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/account/tokens', () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/account/sessions', () => HttpResponse.json({ items: [] })),
    )
    mockSession(['monitors:read', 'incidents:read'])
    await renderApp('/account')
    expect(await screen.findByText('Polling')).toBeInTheDocument()
    await waitFor(() => expect(conns).toHaveLength(1))
    const badge = await screen.findByText('Live')
    await userEvent.setup().hover(badge)
    expect((await screen.findAllByText(/monitor health and incidents arrive as they happen/)).length).toBeGreaterThan(0)
  })

  it('the polling tooltip says why', async () => {
    mockEventStreamStatus(429, 'too-many-streams', { 'Retry-After': '120' })
    mount(ALL)
    await waitFor(() => expect(liveStore.get()).toMatchObject({ state: 'retrying' }))
    await userEvent.setup().hover(screen.getByText('Polling'))
    expect((await screen.findAllByText(/every 10 s/)).length).toBeGreaterThan(0)
  })

  it('signing out closes the stream', async () => {
    const { conns } = mockEventStream()
    server.use(
      http.get('/api/v1/account/passkeys', () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/account/tokens', () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/account/sessions', () => HttpResponse.json({ items: [] })),
      http.post('/api/v1/auth/logout', () => new HttpResponse(null, { status: 204 })),
      http.get('/api/v1/auth/config', () => HttpResponse.json({ passkeys: { enabled: false } })),
    )
    mockSession(['monitors:read'])
    await renderApp('/account')
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'User menu' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Sign out' }))
    await waitFor(() => expect(conns[0].gone).toBe(true))
    expect(liveStore.get()).toEqual({ state: 'off' })
    await new Promise((r) => setTimeout(r, 50))
    expect(conns).toHaveLength(1)
  })
})

describe('health events refresh the health views only', () => {
  const NARROW: QueryKey[] = [
    monitorsHealthQuery().queryKey,
    monitorHealthQuery('m1').queryKey,
    monitorsSummaryQuery().queryKey,
    monitorsQuery({}).queryKey,
    monitorQuery('m1').queryKey,
  ]
  const HEAVY: QueryKey[] = [
    observationsQuery('m1').queryKey,
    observationsHeadQuery('m1', true).queryKey,
    uptimeQuery('m1', 24).queryKey,
    revisionsQuery('m1').queryKey,
    allRevisionsQuery('m1', true).queryKey,
  ]
  const NAMES: QueryKey = monitorNamesQuery().queryKey

  // health.reload replaces per-monitor events when an evaluation changes many monitors (a node joining or leaving):
  // the busy case, so it takes the same narrow refresh.
  it.each(['monitor.health', 'monitor.removed', 'health.reload'])(
    '%s: health, summary, lists and details; not observations, uptime or revisions; the name map only marked stale',
    async (kind) => {
      const { conns } = mockEventStream()
      const { qc } = mount(['monitors:read'])
      for (const k of [...NARROW, ...HEAVY]) qc.setQueryData(k, { seeded: k })
      const names = watch(qc, NAMES)
      await waitFor(() => expect(conns).toHaveLength(1))
      await screen.findByText('Live')
      conns[0].send(kind)
      await waitFor(() => expect(invalidated(qc, NARROW)).toEqual(all(NARROW)))
      expect(invalidated(qc, HEAVY)).toEqual(none(HEAVY))
      await new Promise((r) => setTimeout(r, 100))
      expect(qc.getQueryState(NAMES)?.isInvalidated).toBe(true)
      expect(names.fetches).toHaveLength(0) // active, yet not refetched (it pages through every monitor)
      names.unsubscribe()
    },
  )

  it.each(['resync'])('%s: every monitor view, the name map refetched too', async (kind) => {
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read'])
    for (const k of [...NARROW, ...HEAVY]) qc.setQueryData(k, { seeded: k })
    const names = watch(qc, NAMES)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send(kind)
    await waitFor(() => expect(invalidated(qc, [...NARROW, ...HEAVY])).toEqual(all([...NARROW, ...HEAVY])))
    await waitFor(() => expect(names.fetches).toHaveLength(1))
    names.fetches[0].settle()
    names.unsubscribe()
  })
})

describe('refresh rounds', () => {
  afterEach(() => vi.useRealTimers())

  it('never overlap: the next starts 2 s after the previous one settles, and never cancels its refetch', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read'])
    const summary = watch(qc, ['monitors', 'summary'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('monitor.health')
    await waitFor(() => expect(summary.fetches).toHaveLength(1)) // round one: a slow refetch, still running
    await vi.advanceTimersByTimeAsync(3_000)
    conns[0].send('monitor.health')
    await vi.advanceTimersByTimeAsync(3_000)
    expect(summary.fetches).toHaveLength(1) // no second round while the first is in flight
    expect(summary.fetches[0].signal.aborted).toBe(false) // and the slow refetch was not cancelled
    summary.fetches[0].settle()
    await vi.advanceTimersByTimeAsync(1_500)
    expect(summary.fetches).toHaveLength(1) // within 2 s of it settling
    await vi.advanceTimersByTimeAsync(1_000)
    await waitFor(() => expect(summary.fetches).toHaveLength(2))
    summary.fetches[1].settle()
    summary.unsubscribe()
  })

  it('a round that never settles is given up after 30 s, so live refreshes carry on', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read'])
    const summary = watch(qc, ['monitors', 'summary'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('monitor.health')
    await waitFor(() => expect(summary.fetches).toHaveLength(1)) // hangs, and is never settled
    conns[0].send('monitor.health')
    for (let t = 0; t < 30_000; t += 10_000) {
      await vi.advanceTimersByTimeAsync(10_000)
      conns[0].keepAlive()
    }
    expect(summary.fetches).toHaveLength(1) // still capped: the round runs up to 30 s
    await vi.advanceTimersByTimeAsync(2_500) // the cap, then the gap between rounds
    // The next round's invalidation cancels the hung refetch and starts it again.
    await waitFor(() => expect(summary.fetches).toHaveLength(2))
    expect(summary.fetches[0].signal.aborted).toBe(true)
    summary.fetches[1].settle()
    summary.unsubscribe()
  })

  it('a refresh still owed when the topics change is not lost', async () => {
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read', 'incidents:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('monitor.health')
    await waitFor(() => expect(invalidated(qc, SEEDS.monitors)).toEqual(all(SEEDS.monitors)))
    seed(qc)
    conns[0].send('monitor.health') // held back by the 2 s gap
    await new Promise((r) => setTimeout(r, 100))
    mockSession(['monitors:read'])
    await qc.refetchQueries({ queryKey: ['session'] })
    await waitFor(() => expect(conns).toHaveLength(2))
    await waitFor(() => expect(invalidated(qc, SEEDS.monitors)).toEqual(all(SEEDS.monitors)))
  })

  it('unmounting with a refresh pending leaves nothing behind', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { conns } = mockEventStream()
    const { qc, unmount } = mount(['monitors:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('monitor.health')
    await waitFor(() => expect(invalidated(qc, SEEDS.monitors)).toEqual(all(SEEDS.monitors)))
    conns[0].send('monitor.health') // pending behind the 2 s gap
    await vi.advanceTimersByTimeAsync(100)
    const spy = vi.spyOn(qc, 'invalidateQueries')
    unmount()
    window.dispatchEvent(new Event('online'))
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(10_000)
    expect(spy).not.toHaveBeenCalled()
    expect(conns).toHaveLength(1)
  })
})

describe('a hidden tab', () => {
  let visibility: DocumentVisibilityState = 'visible'
  const setVisibility = (v: DocumentVisibilityState) => {
    visibility = v
    document.dispatchEvent(new Event('visibilitychange'))
  }
  beforeEach(() => {
    visibility = 'visible'
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => visibility })
  })
  afterEach(() => {
    Reflect.deleteProperty(document, 'visibilityState')
    vi.useRealTimers()
  })

  it('closes its stream after 45 s hidden, and reconnects from the last id when shown', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { conns } = mockEventStream()
    mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    conns[0].send('incident.changed', { id: 'b-1' })
    setVisibility('hidden')
    for (let i = 0; i < 2; i++) {
      await vi.advanceTimersByTimeAsync(15_000)
      conns[0].keepAlive()
    }
    await vi.advanceTimersByTimeAsync(14_000)
    expect(conns[0].gone).toBe(false)
    await vi.advanceTimersByTimeAsync(1_500)
    await waitFor(() => expect(conns[0].gone).toBe(true))
    expect(liveStore.get()).toEqual({ state: 'paused' })
    setVisibility('visible')
    await waitFor(() => expect(conns).toHaveLength(2))
    expect(conns[1].lastEventId).toBe('b-1')
    expect(await screen.findByText('Live')).toBeInTheDocument()
  })

  it('a short absence keeps the same stream', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const { conns } = mockEventStream()
    mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    setVisibility('hidden')
    await vi.advanceTimersByTimeAsync(20_000)
    conns[0].keepAlive()
    setVisibility('visible')
    for (let i = 0; i < 3; i++) {
      await vi.advanceTimersByTimeAsync(15_000)
      conns[0].keepAlive()
    }
    expect(conns).toHaveLength(1)
    expect(conns[0].gone).toBe(false)
    expect(liveStore.get()).toMatchObject({ state: 'live' })
  })

  it('holds refreshes while hidden and runs them when shown', async () => {
    const { conns } = mockEventStream()
    const { qc } = mount(['monitors:read'])
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    setVisibility('hidden')
    conns[0].send('monitor.health')
    await new Promise((r) => setTimeout(r, 300))
    expect(invalidated(qc, SEEDS.monitors)).toEqual(none(SEEDS.monitors))
    setVisibility('visible')
    await waitFor(() => expect(invalidated(qc, SEEDS.monitors)).toEqual(all(SEEDS.monitors)))
  })
})

describe('network and lifecycle edges', () => {
  afterEach(() => vi.useRealTimers())

  it('coming back online reconnects at once, with the backoff reset', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    vi.spyOn(Math, 'random').mockReturnValue(1)
    const failing = mockEventStreamStatus(503, 'unavailable')
    mount(ALL)
    await waitFor(() => expect(failing.calls()).toBe(1))
    await vi.advanceTimersByTimeAsync(1_000)
    await waitFor(() => expect(failing.calls()).toBe(2))
    await vi.advanceTimersByTimeAsync(2_000)
    await waitFor(() => expect(failing.calls()).toBe(3)) // now waiting 4 s
    const { conns } = mockEventStream()
    window.dispatchEvent(new Event('online'))
    await waitFor(() => expect(conns).toHaveLength(1)) // well inside the 4 s
    expect(await screen.findByText('Live')).toBeInTheDocument()
  })

  it('a 401 on the stream goes through the sign-out flow, and the stream is not retried', async () => {
    const unauthorized = mockEventStreamStatus(401, 'unauthorized')
    server.use(
      http.get('/api/v1/account/passkeys', () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/account/tokens', () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/auth/config', () => HttpResponse.json({ passkeys: { enabled: false } })),
    )
    mockSession(['monitors:read'])
    const { router } = await renderApp('/account')
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'))
    expect(liveStore.get()).toEqual({ state: 'off' })
    await new Promise((r) => setTimeout(r, 100))
    expect(unauthorized.calls()).toBe(1)
  })

  it('unmount removes every visibility and online listener it added', async () => {
    const added: [EventTarget, string, unknown][] = []
    const removed: [EventTarget, string, unknown][] = []
    for (const target of [document, window] as EventTarget[]) {
      const add = target.addEventListener.bind(target)
      const remove = target.removeEventListener.bind(target)
      vi.spyOn(target, 'addEventListener').mockImplementation((type, fn, o) => {
        added.push([target, type, fn])
        add(type, fn, o)
      })
      vi.spyOn(target, 'removeEventListener').mockImplementation((type, fn, o) => {
        removed.push([target, type, fn])
        remove(type, fn, o)
      })
    }
    const { conns } = mockEventStream()
    const { unmount } = mount(ALL)
    await waitFor(() => expect(conns).toHaveLength(1))
    await screen.findByText('Live')
    const ours = added.filter(([, type]) => type === 'visibilitychange' || type === 'online')
    expect(ours.length).toBeGreaterThanOrEqual(2)
    unmount()
    for (const [target, type, fn] of ours) {
      expect(removed.some(([t, ty, f]) => t === target && ty === type && f === fn)).toBe(true)
    }
  })

  it('StrictMode (mount, unmount, mount) leaves exactly one open connection', async () => {
    const { conns } = mockEventStream()
    mount(ALL, { strict: true })
    await screen.findByText('Live')
    await waitFor(() => expect(conns.filter((c) => !c.gone)).toHaveLength(1))
  })
})
