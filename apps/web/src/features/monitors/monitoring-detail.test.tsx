import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { ID, mockSession, monitor, node, NODE_A, NODE_B, NODE_C, problem, READ, rev, schedule, spec, WRITE } from '../../../test/monitors'
import { server } from '../../../test/msw'

const URL_ = `/api/v1/monitors/${ID}`
const N1 = '00000000-0000-0000-0000-0000000000b1'
const N2 = '00000000-0000-0000-0000-0000000000b2'

const probe = (node_id: string, verdict: string, extra: object = {}) => ({
  node_id, region: 'eu', verdict, observed_at: '2026-12-06T09:59:00Z', latency_ms: 40, message: '', ...extra,
})
const health = (over: object = {}) => ({
  monitor_id: ID, name: 'web', monitor_type: 'tcp', revision_id: 'r', state: 'operational', counted: 1, failing: 0, probes: [], ...over,
})
const obs = (n: number, outcome: string, extra: object = {}) => ({
  id: `obs-${n}`, revision_id: 'r', window_start: '2026-12-06T09:00:00Z',
  started_at: `2026-12-06T09:${String(60 - n).padStart(2, '0')}:00Z`, outcome, message: '', ...extra,
})
const uptime = (over: object = {}) => ({
  node_id: N1, since: '2026-12-05T10:00:00Z', up: 9, down: 1, probe_errors: 2, ratio: 0.9, latency_avg_ms: 30, latency_max_ms: 80, ...over,
})

function mockBase(extra: Parameters<typeof server.use> = []) {
  mockSession([...READ, 'nodes:read'])
  server.use(
    ...extra, // first: earlier handlers win
    http.get(URL_, () => HttpResponse.json(monitor(), { headers: { ETag: '"e"' } })),
    http.get(`${URL_}/revisions`, () => HttpResponse.json({ items: [{ ...rev(1), author_principal: 'user:ada', spec: spec('web') }] })),
    http.get('/api/v1/nodes', () => HttpResponse.json({ items: [{ id: N1, name: 'alpha' }, { id: N2, name: 'bravo' }] })),
    http.get(`${URL_}/health`, () => HttpResponse.json(health())),
    http.get(`${URL_}/uptime`, () => HttpResponse.json(uptime())),
    http.get(`${URL_}/observations`, () => HttpResponse.json({ node_id: N1, items: [] })),
  )
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

const card = async (title: string) =>
  (await screen.findByText(title, { selector: '[data-slot="card-title"]' })).closest('[data-slot="card"]') as HTMLElement

describe('monitoring on the monitor detail page', () => {
  it('health card renders probes with node names and excluded reasons; probe_error reads "couldn\'t check", not down', async () => {
    mockBase([
      http.get(`${URL_}/health`, () =>
        HttpResponse.json(
          health({
            state: 'degraded', counted: 1, failing: 1,
            probes: [
              probe(N1, 'down', { excluded: 'stale' }),
              probe(N2, 'probe_error', { excluded: 'probe_error', latency_ms: null, message: 'resolver failed' }),
            ],
          }),
        ),
      ),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Health')
    await waitFor(() => expect(within(c).getByText('alpha')).toBeInTheDocument())
    expect(within(c).getByText('1 counted, 1 failing')).toBeInTheDocument()
    const bravo = within(c).getByText('bravo').closest('tr') as HTMLElement
    expect(within(bravo).getByText("couldn't check")).toBeInTheDocument()
    expect(within(bravo).queryByText('down')).toBeNull()
    expect(within(bravo).getByText('resolver failed')).toBeInTheDocument()
    const alpha = within(c).getByText('alpha').closest('tr') as HTMLElement
    expect(within(alpha).getByText('down')).toBeInTheDocument()
    expect(within(alpha).getByText('stale')).toBeInTheDocument()
    expect(within(bravo).getByText('probe error')).toBeInTheDocument()
  })

  it('uptime shows percentage with 3 decimals, counts and the node; switching to 7d requests hours=168', async () => {
    const hours: string[] = []
    mockBase([
      http.get(`${URL_}/uptime`, ({ request }) => {
        hours.push(new URL(request.url).searchParams.get('hours') ?? '')
        return HttpResponse.json(uptime({ ratio: 0.99952 }))
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Uptime')
    expect(await within(c).findByTestId('uptime-ratio')).toHaveTextContent('99.952%')
    expect(within(c).getByTestId('uptime-probe-errors')).toHaveTextContent('2')
    await waitFor(() => expect(within(c).getByText('alpha')).toBeInTheDocument())
    expect(hours).toEqual(['24'])
    await userEvent.setup().click(within(c).getByRole('button', { name: '7d' }))
    await waitFor(() => expect(hours).toContain('168'))
  })

  it('a null ratio shows "No checks yet", never NaN or 0%', async () => {
    mockBase([http.get(`${URL_}/uptime`, () => HttpResponse.json(uptime({ ratio: null, up: 0, down: 0, probe_errors: 0, latency_avg_ms: null, latency_max_ms: null })))])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Uptime')
    expect(await within(c).findByText('No checks yet')).toBeInTheDocument()
    expect(c).not.toHaveTextContent('NaN')
    expect(c).not.toHaveTextContent('0.000%')
  })

  it('409 not-applicable shows the calm notice on uptime and observations', async () => {
    mockBase([
      http.get(`${URL_}/uptime`, () => problem(409, 'not-applicable', 'Not applicable')),
      http.get(`${URL_}/observations`, () => problem(409, 'not-applicable', 'Not applicable')),
    ])
    await renderApp(`/monitors/${ID}`)
    const notice = "This node doesn't run checks. Point the console (MU_API_UPSTREAMS) at a node that does."
    await waitFor(() => expect(screen.getAllByText(notice)).toHaveLength(2))
    expect(screen.queryByText('Not applicable')).toBeNull()
  })

  it('observations "Load more" sends before=<next_before>, with no duplicate rows', async () => {
    const befores: (string | null)[] = []
    mockBase([
      http.get(`${URL_}/observations`, ({ request }) => {
        const before = new URL(request.url).searchParams.get('before')
        befores.push(before)
        if (!before) {
          return HttpResponse.json({
            node_id: N1,
            items: [obs(1, 'up', { latency_ms: 20, status: 200 }), obs(2, 'down', { latency_ms: 90, failure: 'timeout', message: 'slow one' })],
            next_before: 1765000000000,
          })
        }
        // The server re-sends obs-2 across the boundary: it must show once.
        return HttpResponse.json({ node_id: N1, items: [obs(2, 'down', { latency_ms: 90 }), obs(3, 'probe_error', { message: 'no route' })] })
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    expect(await within(c).findByText('slow one')).toBeInTheDocument()
    expect(within(c).getByText('As checked by node', { exact: false })).toBeInTheDocument()
    await userEvent.setup().click(within(c).getByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(within(c).getByText('no route')).toBeInTheDocument())
    expect(befores).toEqual([null, '1765000000000'])
    // header row + 3 unique observations
    expect(within(c).getAllByRole('row')).toHaveLength(4)
    expect(within(c).queryByRole('button', { name: 'Load more' })).toBeNull()
    expect(within(c).getByText("couldn't check")).toBeInTheDocument()
  })

  it('no observations yet: empty table, no NaN chart', async () => {
    mockBase()
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    expect(await within(c).findByText('No observations yet.')).toBeInTheDocument()
    expect(c).not.toHaveTextContent('NaN')
  })

  it('latency chart summary is the API uptime avg and max (not computed from the points), marks down points and omits probe errors', async () => {
    mockBase([
      http.get(`${URL_}/observations`, () =>
        HttpResponse.json({
          node_id: N1,
          items: [
            obs(1, 'up', { latency_ms: 10 }),
            obs(2, 'down', { latency_ms: 50 }),
            obs(3, 'probe_error', { latency_ms: 9999 }),
            obs(4, 'up', { latency_ms: 30 }),
          ],
        }),
      ),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    await waitFor(() => expect(within(c).getByTestId('latency-summary')).toHaveTextContent(
      'Last 24 hours on alpha (hourly rollups): avg 30 ms, max 80 ms.',
    ))
    expect(within(c).getAllByTestId('down-point')).toHaveLength(1)
    expect(within(c).getByRole('img')).toBeInTheDocument()
  })
})

describe('down checks without latency', () => {
  it('are marked on the axis and break the line; the summary still comes from the API', async () => {
    mockBase([
      http.get(`${URL_}/uptime`, () => HttpResponse.json(uptime({ latency_avg_ms: 61, latency_max_ms: 700 }))),
      http.get(`${URL_}/observations`, () =>
        HttpResponse.json({
          node_id: N1,
          items: [
            obs(1, 'up', { latency_ms: 10 }),
            obs(2, 'up', { latency_ms: 10 }),
            obs(3, 'down', { failure: 'timeout' }), // no latency_ms: a timeout
            obs(4, 'up', { latency_ms: 30 }),
            obs(5, 'up', { latency_ms: 40 }),
          ],
        }),
      ),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    await waitFor(() => expect(within(c).getByTestId('latency-summary')).toHaveTextContent(
      'Last 24 hours on alpha (hourly rollups): avg 61 ms, max 700 ms.',
    ))
    expect(within(c).getAllByTestId('down-no-latency')).toHaveLength(1)
    const d = within(c).getByRole('img').querySelector('path[stroke="var(--chart-2)"]')?.getAttribute('d') ?? ''
    expect(d.match(/M/g)).toHaveLength(2) // two runs, not one line bridging the outage
  })

  it('a monitor with only latency-less down checks still draws markers', async () => {
    mockBase([
      http.get(`${URL_}/uptime`, () => HttpResponse.json(uptime({ latency_avg_ms: null, latency_max_ms: null }))),
      http.get(`${URL_}/observations`, () =>
        HttpResponse.json({ node_id: N1, items: [obs(1, 'down', { failure: 'connect' }), obs(2, 'down', { failure: 'connect' })] }),
      ),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    await waitFor(() => expect(within(c).getByTestId('latency-summary')).toHaveTextContent(
      'No latency recorded in the last 24 hours on alpha (hourly rollups).',
    ))
    expect(within(c).getAllByTestId('down-no-latency')).toHaveLength(2)
  })

  it('says so when the API summary cannot be loaded, and still draws the points', async () => {
    mockBase([
      http.get(`${URL_}/uptime`, () => problem(503, 'unavailable', 'Service unavailable')),
      http.get(`${URL_}/observations`, () => HttpResponse.json({ node_id: N1, items: [obs(1, 'up', { latency_ms: 10 })] })),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    await waitFor(() => expect(within(c).getByTestId('latency-summary')).toHaveTextContent('Latency summary unavailable.'))
    expect(within(c).getByRole('img')).toBeInTheDocument()
  })
})

describe('node names', () => {
  it('distinguishes ranked names and falls back to an unranked owner’s ID without nodes:read', async () => {
    let nodesCalls = 0
    mockBase([
      http.get('/api/v1/nodes', () => { nodesCalls++; return HttpResponse.json({ items: [] }) }),
      http.get(`${URL_}/schedule`, () => HttpResponse.json(schedule({ rank: [node(NODE_A, 'edge'), node(NODE_C, 'edge')] }))),
    ])
    mockSession(READ)
    await renderApp(`/monitors/${ID}`)
    const windows = await screen.findByRole('region', { name: 'Upcoming check windows' })
    expect(windows).toHaveTextContent('edge · 000000a1')
    expect(windows).toHaveTextContent('edge · 000000c3')
    expect(windows).toHaveTextContent(NODE_B)
    expect(nodesCalls).toBe(0)
  })
})

describe('monitor configuration', () => {
  it('shows the health policy on the read-only view', async () => {
    mockBase([
      http.get(URL_, () =>
        HttpResponse.json(
          monitor({ health: { rule: 'regions', regions: ['eu', 'us'], fail_after: 3, recover_after: 4, min_fresh: 2, freshness_seconds: 300 } }),
          { headers: { ETag: '"e"' } },
        ),
      ),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Configuration')
    const row = within(c).getByText('Health policy').closest('div') as HTMLElement
    expect(row).toHaveTextContent('every node in one of the regions sees it down (eu, us)')
    expect(row).toHaveTextContent('fail after 3, recover after 4, min 2 fresh, freshness 300s')
  })
})

describe('health policy section in the edit form', () => {
  const edit = async (health: object) => {
    mockBase([http.get(URL_, () => HttpResponse.json(monitor({ health }), { headers: { ETag: '"e"' } }))])
    mockSession(WRITE)
    await renderApp(`/monitors/${ID}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    return user
  }

  it('stays collapsed for an all-defaults policy and opens for a customised one', async () => {
    await edit({ rule: 'majority', regions: [], fail_after: 2, recover_after: 2, min_fresh: 1 })
    expect(screen.queryByLabelText('Fail after')).toBeNull()
  })

  it('opens for a customised policy and can be hidden again', async () => {
    const user = await edit({ rule: 'any', regions: [], fail_after: 5, recover_after: 2, min_fresh: 1 })
    const toggle = screen.getByRole('button', { name: /Health policy/ })
    expect(toggle).toHaveAttribute('aria-controls')
    expect(screen.getByLabelText('Fail after')).toHaveValue(5)
    await user.click(toggle)
    expect(screen.queryByLabelText('Fail after')).toBeNull()
  })

  it('a submit with an invalid health value reopens a section the user hid', async () => {
    const user = await edit({ rule: 'any', regions: [], fail_after: 5, recover_after: 2, min_fresh: 1 })
    await user.click(screen.getByRole('button', { name: /Health policy/ }))
    expect(screen.queryByLabelText('Fail after')).toBeNull()
    // Hidden, so break the value first by reopening, then hide again before submitting.
    await user.click(screen.getByRole('button', { name: /Health policy/ }))
    const field = screen.getByLabelText('Fail after')
    await user.clear(field)
    await user.type(field, '99')
    await user.click(screen.getByRole('button', { name: /Health policy/ }))
    expect(screen.queryByLabelText('Fail after')).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(await screen.findByLabelText('Fail after')).toBeInTheDocument()
    expect(screen.getByText(/10|between|at most|less/i, { selector: 'p.text-destructive' })).toBeInTheDocument()
  })
})

describe('failed health fetch is visible', () => {
  const failing = http.get('/api/v1/monitors/health', () => problem(500, 'internal', 'Boom'))

  it('monitors table shows an inline notice and labels unreported health', async () => {
    mockSession(READ)
    server.use(http.get('/api/v1/monitors', () => HttpResponse.json({ items: [monitor({ name: 'alpha' })] })), failing)
    await renderApp('/monitors')
    expect(await screen.findByText("Couldn't load health — retrying")).toBeInTheDocument()
    expect(screen.getByTestId('health-none')).toHaveTextContent('Not reported')
  })
})

describe('stale health after a failed refresh', () => {
  afterEach(() => vi.useRealTimers())

  it('monitors table keeps the badges and shows how old they are', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    mockSession(READ)
    let calls = 0
    server.use(
      http.get('/api/v1/monitors', () => HttpResponse.json({ items: [monitor({ name: 'alpha' })] })),
      http.get('/api/v1/monitors/health', () => {
        calls++
        if (calls > 1) return problem(500, 'internal', 'Boom')
        return HttpResponse.json({ items: [{ monitor_id: ID, name: 'x', monitor_type: 'tcp', revision_id: 'r', state: 'operational', counted: 1, failing: 0, probes: [] }] })
      }),
    )
    await renderApp('/monitors')
    expect(await screen.findByText('operational')).toBeInTheDocument()
    await vi.advanceTimersByTimeAsync(10_000)
    expect(await screen.findByText(/Couldn't refresh health \(updated .+\), retrying/)).toBeInTheDocument()
    expect(screen.getByText('operational')).toBeInTheDocument()
  })
})

describe('polling cost', () => {
  afterEach(() => vi.useRealTimers())

  it('after loading 3 pages, each 10 s tick makes exactly one observations request (page 1)', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const befores: (string | null)[] = []
    mockBase([
      http.get(`${URL_}/observations`, ({ request }) => {
        const before = new URL(request.url).searchParams.get('before')
        befores.push(before)
        if (!before) return HttpResponse.json({ node_id: N1, items: [obs(1, 'up')], next_before: 300 })
        if (before === '300') return HttpResponse.json({ node_id: N1, items: [obs(2, 'up')], next_before: 200 })
        return HttpResponse.json({ node_id: N1, items: [obs(3, 'up')] })
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    await user.click(await within(c).findByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(befores).toContain('300'))
    await user.click(await within(c).findByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(4)) // header + 3 rows
    befores.length = 0
    await vi.advanceTimersByTimeAsync(10_000)
    await waitFor(() => expect(befores).toEqual([null]))
    await vi.advanceTimersByTimeAsync(10_000)
    await waitFor(() => expect(befores).toEqual([null, null]))
    expect(within(c).getAllByRole('row')).toHaveLength(4) // still no duplicates
  })

  it('stops polling uptime and observations after a 409 not-applicable', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    let uptimeCalls = 0
    let obsCalls = 0
    mockBase([
      http.get(`${URL_}/uptime`, () => {
        uptimeCalls++
        return problem(409, 'not-applicable', 'Not applicable')
      }),
      http.get(`${URL_}/observations`, () => {
        obsCalls++
        return problem(409, 'not-applicable', 'Not applicable')
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    await waitFor(() => expect(screen.getAllByText(/This node doesn't run checks/)).toHaveLength(2))
    await vi.advanceTimersByTimeAsync(130_000)
    expect(uptimeCalls).toBe(1)
    expect(obsCalls).toBe(1)
  })
})

describe('observations head poll', () => {
  afterEach(() => vi.useRealTimers())
  const at = (id: string, hhmmss: string, extra: object = {}) => ({
    id, revision_id: 'r', window_start: '2026-12-06T09:00:00Z', started_at: `2026-12-06T${hhmmss}Z`, outcome: 'up', message: id, latency_ms: 10, ...extra,
  })
  const ids = (c: HTMLElement) => within(c).getAllByRole('row').slice(1).map((r) => r.textContent ?? '')

  it('remount within gcTime keeps newest-first order and one request per tick', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const befores: (string | null)[] = []
    let newer = false
    mockBase([
      http.get(`${URL_}/observations`, ({ request }) => {
        const before = new URL(request.url).searchParams.get('before')
        befores.push(before)
        if (!before) {
          const items = [at('a1', '09:50:00')]
          return HttpResponse.json({ node_id: N1, items: newer ? [at('a9', '09:55:00'), ...items] : items, next_before: 300 })
        }
        return HttpResponse.json({ node_id: N1, items: [at('a0', '09:40:00')] })
      }),
    ])
    const { router } = await renderApp(`/monitors/${ID}`)
    let c = await card('Observations')
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    await user.click(await within(c).findByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(3))
    await router.navigate({ to: '/' })
    await waitFor(() => expect(screen.queryByText('Observations', { selector: '[data-slot="card-title"]' })).toBeNull())
    newer = true
    await router.navigate({ to: '/monitors/$id', params: { id: ID } })
    c = await card('Observations')
    await waitFor(() => expect(ids(c)).toEqual(['a9', 'a1', 'a0'].map((s) => expect.stringContaining(s) as unknown as string)))
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(4))
    await vi.advanceTimersByTimeAsync(0)
    befores.length = 0
    await vi.advanceTimersByTimeAsync(10_000)
    await waitFor(() => expect(befores).toEqual([null]))
    await vi.advanceTimersByTimeAsync(10_000)
    await waitFor(() => expect(befores).toEqual([null, null]))
    expect(ids(c).map((t) => t.slice(0, 40)).join('|')).toMatch(/a9.*a1.*a0/)
  })

  it('resets to the newest page when the head page does not overlap the loaded rows', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    let gap = false
    mockBase([
      http.get(`${URL_}/observations`, ({ request }) => {
        const before = new URL(request.url).searchParams.get('before')
        if (!before) {
          const items = gap ? [at('n2', '09:58:00'), at('n3', '09:57:00')] : [at('a1', '09:50:00')]
          return HttpResponse.json({ node_id: N1, items, next_before: 300 })
        }
        return HttpResponse.json({ node_id: N1, items: [at('a0', '09:40:00')] })
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    await user.click(await within(c).findByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(3))
    gap = true
    await vi.advanceTimersByTimeAsync(10_000)
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(3))
    await waitFor(() => expect(ids(c).join('|')).toMatch(/n2.*n3/))
    expect(ids(c).join('|')).not.toMatch(/a0|a1/)
    expect(within(c).getByRole('button', { name: 'Load more' })).toBeInTheDocument()
  })

  it('shows a head-poll error above the still-visible rows', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    let fail = false
    mockBase([
      http.get(`${URL_}/observations`, ({ request }) => {
        const before = new URL(request.url).searchParams.get('before')
        if (!before) {
          if (fail) return problem(500, 'internal', 'Head poll boom')
          return HttpResponse.json({ node_id: N1, items: [at('a1', '09:50:00')], next_before: 300 })
        }
        return HttpResponse.json({ node_id: N1, items: [at('a0', '09:40:00')] })
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    await user.click(await within(c).findByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(3))
    fail = true
    await vi.advanceTimersByTimeAsync(10_000)
    expect(await within(c).findByText('Head poll boom')).toBeInTheDocument()
    expect(within(c).getAllByRole('row')).toHaveLength(3)
  })
})

describe('observations from another node', () => {
  afterEach(() => vi.useRealTimers())
  const at = (id: string, hhmmss: string) => ({
    id, revision_id: 'r', window_start: '2026-12-06T09:00:00Z', started_at: `2026-12-06T${hhmmss}Z`, outcome: 'up', message: id, latency_ms: 10,
  })
  const ids = (c: HTMLElement) => within(c).getAllByRole('row').slice(1).map((r) => r.textContent ?? '').join('|')

  it('a head poll answered by another node resets the list to that node alone', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    let node = N1
    mockBase([
      http.get(`${URL_}/observations`, ({ request }) => {
        if (new URL(request.url).searchParams.get('before')) return HttpResponse.json({ node_id: N1, items: [at('a0', '09:40:00')] })
        return HttpResponse.json({ node_id: node, items: [node === N1 ? at('a1', '09:50:00') : at('b1', '09:45:00')], next_before: 300 })
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    await user.click(await within(c).findByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(3))
    expect(c).toHaveTextContent('As checked by node alpha')
    node = N2
    await vi.advanceTimersByTimeAsync(10_000)
    await waitFor(() => expect(c).toHaveTextContent('As checked by node bravo'))
    await waitFor(() => expect(within(c).getAllByRole('row')).toHaveLength(2))
    expect(ids(c)).toMatch(/b1/)
    expect(ids(c)).not.toMatch(/a0|a1/)
  })

  it('a newly loaded page from another node resets instead of mixing', async () => {
    mockBase([
      http.get(`${URL_}/observations`, ({ request }) => {
        if (new URL(request.url).searchParams.get('before')) return HttpResponse.json({ node_id: N2, items: [at('b0', '09:40:00')] })
        return HttpResponse.json({ node_id: N1, items: [at('a1', '09:50:00')], next_before: 300 })
      }),
    ])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Observations')
    const user = userEvent.setup()
    await user.click(await within(c).findByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(within(c).getByRole('button', { name: 'Load more' })).toBeInTheDocument())
    expect(ids(c)).toMatch(/a1/)
    expect(ids(c)).not.toMatch(/b0/)
    expect(within(c).getAllByRole('row')).toHaveLength(2)
  })
})

describe('uptime ratio formatting', () => {
  it.each([
    [0.9999996, '99.999%'],
    [1, '100.000%'],
    [0.99952, '99.952%'],
  ])('ratio %s reads %s (floored, never overstated)', async (ratio, text) => {
    mockBase([http.get(`${URL_}/uptime`, () => HttpResponse.json(uptime({ ratio })))])
    await renderApp(`/monitors/${ID}`)
    const c = await card('Uptime')
    expect(await within(c).findByTestId('uptime-ratio')).toHaveTextContent(text)
  })
})
