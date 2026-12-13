import { act, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { server } from '../../../test/msw'

const ALL = [
  'monitors:read', 'nodes:read', 'mesh:read', 'system:read', 'users:read', 'tokens:read', 'audit:read',
]

const sessionBody = (permissions: string[]) => ({
  principal: { kind: 'user', user: { id: 'u1', display_name: 'ada', role: 'admin', status: 'active', created_at: '2026-01-01T00:00:00Z' } },
  via: 'session',
  permissions,
  csrf_token: 'c1',
})

const health = (monitoring = 'not_running') => ({
  status: 'ok',
  process: { uptime_seconds: 3700 },
  readiness: { local_read_ok: true, local_write_ok: true, ready: true, schema_ok: true, shutting_down: false, warmup: 'complete' },
  mesh: { alive: 1, down: 0, left: 0, local_isolated: false, peers: 2, suspect: 1, unknown: 0 },
  monitoring: { status: monitoring },
  replication: { members: 3, gaps: 2, p99_lag_seconds: 0.5, queue_size: 7, observed_at: '2026-12-06T10:00:00Z' },
})

const peer = (id: string, name: string, liveness: string) => ({
  id, name, region: 'eu', liveness, app_version: '0.1.0', schema_version: 1, ready: true,
})

const events = Array.from({ length: 10 }, (_, i) => ({
  id: `e${i}`, occurred_at: '2026-12-06T09:00:00Z', node_id: 'n1', actor: 'user:1',
  action: `thing.happened${i}`, target: { kind: 'user', id: `t${i}` }, details: {},
}))

const BANNER = "This node doesn't run checks. Monitor health comes from the nodes that do."

const MSUM = {
  total: 41, enabled: 30, disabled: 11, conflicted: 4,
  by_type: { http: 20, tcp: 10, dns: 5, tls: 3, heartbeat: 3 },
  by_health: { operational: 25, degraded: 3, down: 2, unknown: 6, maintenance: 1, paused: 4 },
}
const ISUM = {
  open: { total: 7, by_impact: { critical: 1, major: 2, minor: 3, none: 1 }, by_kind: { auto: 3, manual: 1, maintenance: 3 } },
  maintenance: { scheduled: 5, in_progress: 2 },
}
const inc = (id: string, over: object = {}) => ({
  id, kind: 'manual', lifecycle: 'open', title: `Incident ${id}`, impact: 'major', monitors: [],
  opened_at: '2026-12-07T08:00:00Z', ...over,
})

const requests: string[] = []

let auditUrl = ''

function mockAll(permissions = ALL, monitoring = 'not_running') {
  server.use(
    http.get('/api/v1/auth/session', () => HttpResponse.json(sessionBody(permissions))),
    http.get('/api/v1/system/health', () => HttpResponse.json(health(monitoring))),
    http.get('/api/v1/mesh', () =>
      HttpResponse.json({
        local_node_id: 'a', local_isolated: false,
        peers: [peer('a', 'alpha', 'self'), peer('b', 'bravo', 'alive'), peer('c', 'charlie', 'suspect')],
      }),
    ),
    http.get('/api/v1/monitors/summary', ({ request }) => {
      requests.push(new URL(request.url).pathname + new URL(request.url).search)
      return HttpResponse.json(MSUM)
    }),
    http.get('/api/v1/incidents/summary', ({ request }) => {
      requests.push(new URL(request.url).pathname + new URL(request.url).search)
      return HttpResponse.json(ISUM)
    }),
    http.get('/api/v1/incidents', ({ request }) => {
      requests.push(new URL(request.url).pathname + new URL(request.url).search)
      return HttpResponse.json({ items: [inc('i1'), inc('i2', { title: null, monitor_id: 'ffffffff-0000-0000-0000-000000000001' }), inc('i3')] })
    }),
    http.get('/api/v1/monitors', ({ request }) => {
      requests.push(new URL(request.url).pathname + new URL(request.url).search)
      return HttpResponse.json({ items: [] })
    }),
    http.get('/api/v1/monitors/:id', () => HttpResponse.json({ title: 'Not found' }, { status: 404 })),
    http.get('/api/v1/audit-events', ({ request }) => {
      auditUrl = request.url
      return HttpResponse.json({ items: events })
    }),
  )
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  auditUrl = ''
  requests.length = 0
})

describe('Overview', () => {
  it('shows the reworded banner when monitoring.status is not_running', async () => {
    mockAll()
    await renderApp('/')
    expect(await screen.findByText(BANNER)).toBeInTheDocument()
    expect(screen.queryByText("Monitoring isn't running yet")).toBeNull()
  })

  it('shows no banner when monitoring.status is running', async () => {
    mockAll(ALL, 'running')
    await renderApp('/')
    await screen.findByText('Ready', { exact: false })
    expect(screen.queryByText(BANNER)).toBeNull()
  })

  const card = async (title: string) =>
    screen.findByRole('region', { name: title === 'Monitors' ? 'Monitor health' : title === 'Incidents' ? 'Open incidents' : title })

  it('monitors card shows exactly the summary the API returns, with no monitor paging', async () => {
    mockAll()
    await renderApp('/')
    const c = await card('Monitors')
    expect(await within(c).findByTestId('monitors-total')).toHaveTextContent('41')
    expect(within(c).getByTestId('monitors-enabled')).toHaveTextContent('30')
    expect(within(c).getByTestId('monitors-disabled')).toHaveTextContent('11')
    expect(within(c).getByTestId('monitors-conflicted')).toHaveTextContent('4')
    for (const [s, n] of Object.entries(MSUM.by_health)) expect(within(c).getByTestId(`health-${s}`)).toHaveTextContent(String(n))
    expect(within(c).getByText("This node's view")).toBeInTheDocument()
    expect(within(c).getByText('2 down')).toBeInTheDocument()
    expect(within(c).getByText('3 degraded')).toBeInTheDocument()
    expect(requests).toContain('/api/v1/monitors/summary')
    expect(requests.filter((r) => r.startsWith('/api/v1/monitors?') || r === '/api/v1/monitors')).toEqual([])
  })

  it.each([
    [4, 1, 'Health unknown for 1 monitor'],
    [5, 0, 'No failures reported'],
    [0, 0, 'No active health results'],
  ] as const)('distinguishes previously counted and unknown health (%s operational, %s unknown)', async (operational, unknown, headline) => {
    mockAll(['monitors:read'])
    server.use(http.get('/api/v1/monitors/summary', () =>
      HttpResponse.json({
        ...MSUM, total: 5,
        by_health: { operational, unknown, paused: 5 - operational - unknown, degraded: 0, down: 0, maintenance: 0 },
      }),
    ))
    await renderApp('/')
    const c = await card('Monitors')
    expect(await within(c).findByText(headline)).toBeInTheDocument()
    if (unknown) expect(within(c).queryByText('No failures reported')).not.toBeInTheDocument()
  })

  const emptyMonitors = () =>
    http.get('/api/v1/monitors/summary', () =>
      HttpResponse.json({
        ...MSUM,
        total: 0, enabled: 0, disabled: 0, conflicted: 0,
        by_health: Object.fromEntries(Object.keys(MSUM.by_health).map((state) => [state, 0])),
      }),
    )

  it('guides a new operator to the monitor form after a confirmed empty response', async () => {
    mockAll(['monitors:read', 'monitors:write'])
    server.use(emptyMonitors())
    await renderApp('/')
    const c = await card('Monitors')
    expect(await within(c).findByText('No monitors yet')).toBeInTheDocument()
    expect(within(c).getByRole('link', { name: 'Create monitor' })).toHaveAttribute('href', '/monitors/new')
  })

  it('does not offer creation to a read-only operator', async () => {
    mockAll(['monitors:read'])
    server.use(emptyMonitors())
    await renderApp('/')
    const c = await card('Monitors')
    expect(await within(c).findByText('No monitors yet')).toBeInTheDocument()
    expect(within(c).queryByRole('link', { name: 'Create monitor' })).not.toBeInTheDocument()
  })

  it('explains that no Overview data is accessible without issuing protected reads', async () => {
    mockAll([])
    await renderApp('/')
    expect(await screen.findByText('No Overview data available to this account')).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Monitor health' })).not.toBeInTheDocument()
    expect(requests).toEqual([])
    expect(auditUrl).toBe('')
  })

  it('a failed monitors summary shows the problem notice', async () => {
    mockAll()
    server.use(http.get('/api/v1/monitors/summary', () => HttpResponse.json({ title: 'Boom', status: 500, code: 'internal' }, { status: 500 })))
    await renderApp('/')
    const c = await card('Monitors')
    expect(await within(c).findByText('Boom')).toBeInTheDocument()
    expect(within(c).getByText('Monitor health unavailable')).toBeInTheDocument()
    expect(within(c).queryByText('No monitors yet')).not.toBeInTheDocument()
    expect(within(c).queryByTestId('monitors-total')).toBeNull()
  })

  it('monitors card shows a skeleton while the summary loads', async () => {
    mockAll()
    server.use(http.get('/api/v1/monitors/summary', () => new Promise(() => {})))
    await renderApp('/')
    const c = await card('Monitors')
    expect(c.querySelector('[data-slot="skeleton"]')).not.toBeNull()
    expect(within(c).queryByTestId('monitors-total')).toBeNull()
  })

  const INCIDENT_SCOPES = [...ALL, 'incidents:read']

  it('shows monitor health before open incidents and infrastructure', async () => {
    mockAll(INCIDENT_SCOPES)
    await renderApp('/')
    const monitors = await card('Monitors')
    const incidents = await card('Incidents')
    const infrastructure = screen.getByRole('region', { name: 'Infrastructure' })
    expect(monitors.compareDocumentPosition(incidents) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(incidents.compareDocumentPosition(infrastructure) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
  })

  it('incidents card shows the summary numbers, newest three, and the incident list link', async () => {
    mockAll(INCIDENT_SCOPES)
    await renderApp('/')
    const c = await card('Incidents')
    await waitFor(() => expect(within(c).getByTestId('incidents-open')).toHaveTextContent('7'))
    const disclosure = c.querySelector('summary')!
    expect(within(disclosure).getByText('1 critical')).toBeInTheDocument()
    expect(within(disclosure).getByText('2 major')).toBeInTheDocument()
    expect(within(disclosure).getByText('3 minor')).toBeInTheDocument()
    expect(within(c).getByTestId('impact-critical')).toHaveTextContent('1')
    expect(within(c).getByTestId('impact-major')).toHaveTextContent('2')
    expect(within(c).getByTestId('impact-minor')).toHaveTextContent('3')
    expect(within(c).getByTestId('impact-none')).toHaveTextContent('1')
    expect(within(c).getByTestId('kind-auto')).toHaveTextContent('3')
    expect(within(c).getByTestId('kind-manual')).toHaveTextContent('1')
    expect(within(c).getByTestId('kind-maintenance')).toHaveTextContent('3')
    expect(within(c).getByTestId('maintenance-scheduled')).toHaveTextContent('5')
    expect(within(c).getByTestId('maintenance-in-progress')).toHaveTextContent('2')
    expect(within(c).getByRole('link', { name: 'Incident i1' })).toHaveAttribute('href', '/incidents/i1')
    expect(within(c).getByRole('link', { name: 'Incident i3' })).toBeInTheDocument()
    expect(within(c).getByRole('link', { name: 'View incidents' })).toHaveAttribute('href', '/incidents')
    expect(requests).toContain('/api/v1/incidents/summary')
    expect(requests).toContain('/api/v1/incidents?state=open&order=newest&limit=3')
  })

  const UNTITLED = 'ffffffff-0000-0000-0000-000000000001'

  it('incidents card names an untitled incident by an exact monitor lookup, never the list', async () => {
    mockAll(INCIDENT_SCOPES)
    server.use(
      http.get(`/api/v1/monitors/${UNTITLED}`, ({ request }) => {
        requests.push(new URL(request.url).pathname)
        return HttpResponse.json({ id: UNTITLED, name: 'checkout-api', status: 'active', read_only: false, conflicts: [], revision: { id: 'r', node_id: 'n' } })
      }),
    )
    await renderApp('/')
    const c = await card('Incidents')
    expect(await within(c).findByRole('link', { name: 'checkout-api' })).toBeInTheDocument()
    expect(requests.filter((r) => r === `/api/v1/monitors/${UNTITLED}`)).toHaveLength(1)
    expect(requests.filter((r) => r === '/api/v1/monitors')).toEqual([])
  })

  it('shows a maintenance window as its phase and window, not an impact', async () => {
    mockAll(INCIDENT_SCOPES)
    server.use(
      http.get('/api/v1/incidents', () =>
        HttpResponse.json({
          items: [
            inc('w1', {
              kind: 'maintenance', title: 'DB upgrade', impact: null, phase: 'in_progress',
              window: { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z' },
            }),
          ],
        }),
      ),
    )
    await renderApp('/')
    const c = await card('Incidents')
    const li = (await within(c).findByRole('link', { name: 'DB upgrade' })).closest('li')!
    expect(within(li).getByText('In progress')).toBeInTheDocument()
    expect(li.querySelectorAll('time').length).toBeGreaterThanOrEqual(2)
    expect(li).not.toHaveTextContent('—')
  })

  it('falls back to the short id when the monitor lookup 404s', async () => {
    mockAll(INCIDENT_SCOPES)
    server.use(http.get(`/api/v1/monitors/${UNTITLED}`, () => HttpResponse.json({ title: 'Not found', status: 404, code: 'not_found' }, { status: 404 })))
    await renderApp('/')
    const c = await card('Incidents')
    expect(await within(c).findByRole('link', { name: UNTITLED.slice(0, 8) })).toBeInTheDocument()
  })

  it('without monitors:read no /monitors request of any kind is made', async () => {
    mockAll(['incidents:read'])
    await renderApp('/')
    const c = await card('Incidents')
    expect(await within(c).findByRole('link', { name: UNTITLED.slice(0, 8) })).toBeInTheDocument()
    expect(requests.some((r) => r.startsWith('/api/v1/monitors'))).toBe(false)
  })

  it('a refetch error keeps the last numbers and shows the notice', async () => {
    mockAll(INCIDENT_SCOPES)
    const { qc } = await renderApp('/')
    const c = await card('Incidents')
    await waitFor(() => expect(within(c).getByTestId('incidents-open')).toHaveTextContent('7'))
    server.use(http.get('/api/v1/incidents/summary', () => HttpResponse.json({ title: 'Boom', status: 500, code: 'internal' }, { status: 500 })))
    await act(() => qc.refetchQueries({ queryKey: ['incidents', 'summary'] }))
    expect(await within(c).findByText('Boom')).toBeInTheDocument()
    expect(within(c).getByText('Stale')).toBeInTheDocument()
    expect(within(c).getByText(/last fetched/i).querySelector('time')).toHaveAttribute('datetime')
    expect(within(c).getByTestId('incidents-open')).toHaveTextContent('7')
  })

  it('keeps incident counts when the open list is unavailable and does not imply it is empty', async () => {
    mockAll(INCIDENT_SCOPES)
    server.use(http.get('/api/v1/incidents', () => HttpResponse.json({ title: 'List failed' }, { status: 500 })))
    await renderApp('/')
    const c = await card('Incidents')
    expect(await within(c).findByText('Open incident list unavailable')).toBeInTheDocument()
    expect(await within(c).findByTestId('incidents-open')).toHaveTextContent('7')
    expect(within(c).queryByText('No open incidents.')).not.toBeInTheDocument()
  })

  it('does not present an empty latest list as a confirmed all-clear while the summary reports open items', async () => {
    mockAll(INCIDENT_SCOPES)
    server.use(http.get('/api/v1/incidents', () => HttpResponse.json({ items: [] })))
    await renderApp('/')
    const c = await card('Incidents')
    expect(await within(c).findByText('No items returned by the latest list.')).toBeInTheDocument()
    expect(within(c).queryByText('No open incidents.')).not.toBeInTheDocument()
  })

  it('shows the confirmed empty incident state when both reads succeed with no open items', async () => {
    mockAll(['incidents:read'])
    server.use(
      http.get('/api/v1/incidents', () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/incidents/summary', () => HttpResponse.json({
        open: { total: 0, by_impact: { critical: 0, major: 0, minor: 0, none: 0 }, by_kind: { auto: 0, manual: 0, maintenance: 0 } },
        maintenance: { scheduled: 0, in_progress: 0 },
      })),
    )
    await renderApp('/')
    const c = await card('Incidents')
    expect(await within(c).findByText('No open incidents.')).toBeInTheDocument()
  })

  it('incidents card fires no request without incidents:read', async () => {
    mockAll()
    await renderApp('/')
    await card('Monitors')
    expect(screen.queryByRole('region', { name: 'Open incidents' })).not.toBeInTheDocument()
    expect(requests.some((r) => r.startsWith('/api/v1/incidents'))).toBe(false)
  })

  it('incidents card: loading and error states', async () => {
    mockAll(INCIDENT_SCOPES)
    server.use(http.get('/api/v1/incidents/summary', () => new Promise(() => {})))
    await renderApp('/')
    const c = await card('Incidents')
    expect(c.querySelector('[data-slot="skeleton"]')).not.toBeNull()
  })

  it('incidents card shows the problem notice when the summary fails', async () => {
    mockAll(INCIDENT_SCOPES)
    server.use(http.get('/api/v1/incidents/summary', () => HttpResponse.json({ title: 'Boom', status: 500, code: 'internal' }, { status: 500 })))
    await renderApp('/')
    const c = await card('Incidents')
    expect(await within(c).findByText('Boom')).toBeInTheDocument()
    expect(within(c).queryByTestId('incidents-open')).toBeNull()
    expect(await within(c).findByRole('link', { name: 'Incident i1' })).toBeInTheDocument()
  })

  it('mesh card shows peers, liveness and replication metrics, and no PQ text', async () => {
    mockAll()
    await renderApp('/')
    expect(await screen.findByText('bravo')).toBeInTheDocument()
    expect(screen.getByText('charlie')).toBeInTheDocument()
    expect(screen.getByText('suspect')).toBeInTheDocument()
    expect(screen.getByTestId('repl-gaps')).toHaveTextContent('2')
    expect(screen.getByTestId('repl-queue')).toHaveTextContent('7')
    expect(screen.getByTestId('repl-lag')).toHaveTextContent('500 ms')
    expect(screen.queryByText(/quantum|PQ/i)).toBeNull()
  })

  it('raises a node isolation warning above triage without implying the mesh is down', async () => {
    mockAll()
    server.use(http.get('/api/v1/mesh', () => HttpResponse.json({ local_node_id: 'a', local_isolated: true, peers: [] })))
    await renderApp('/')
    const warning = await screen.findByText('Local node is isolated')
    const monitors = await card('Monitors')
    expect(warning.compareDocumentPosition(monitors) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(screen.queryByText('Mesh is down')).not.toBeInTheDocument()
  })

  it('prioritizes a down peer and distinguishes it from a namesake outside the abbreviated list', async () => {
    mockAll(['mesh:read'])
    server.use(http.get('/api/v1/mesh', () => HttpResponse.json({
      local_node_id: 'n0', local_isolated: false,
      peers: [
        ...Array.from({ length: 6 }, (_, i) => peer(`n${i}`, `Online node ${i}`, i ? 'alive' : 'self')),
        peer('n6', 'Online node 5', 'down'),
      ],
    })))
    await renderApp('/')
    const mesh = await screen.findByRole('region', { name: 'Mesh' })
    expect(await within(mesh).findByText('Online node 5 · n6')).toBeInTheDocument()
    expect(within(mesh).queryByText('Online node 5 · n5')).not.toBeInTheDocument()
    expect(within(mesh).getAllByRole('listitem')).toHaveLength(5)
    expect(within(mesh).getByRole('link', { name: 'View mesh' })).toHaveAttribute('href', '/mesh')
  })

  it('recent activity lists the 10 newest audit events', async () => {
    mockAll()
    await renderApp('/')
    expect(await screen.findByText('thing.happened0')).toBeInTheDocument()
    expect(screen.getByText('thing.happened9')).toBeInTheDocument()
    expect(new URL(auditUrl).searchParams.get('limit')).toBe('10')
  })

  it('recent activity names the actor and target by the labels the API returns', async () => {
    mockAll()
    server.use(
      http.get('/api/v1/audit-events', () =>
        HttpResponse.json({
          items: [{ ...events[0], actor: 'user:u1', actor_label: 'grace', target: { kind: 'credential', id: 'c1', label: 'ci-deploy' } }],
        }),
      ),
    )
    await renderApp('/')
    const li = (await screen.findByText('thing.happened0')).closest('li')!
    expect(li).toHaveTextContent('by grace on credential ci-deploy')
    expect(li).not.toHaveTextContent('user:u1')
  })

  it('recent activity falls back to the raw actor without a label', async () => {
    mockAll()
    await renderApp('/')
    const li = (await screen.findByText('thing.happened0')).closest('li')!
    expect(li).toHaveTextContent('by user:1 on user')
  })

  it('a card whose scope is missing is not rendered', async () => {
    mockAll(['system:read'])
    await renderApp('/')
    expect(await screen.findByText(BANNER)).toBeInTheDocument()
    expect(screen.queryByText('Recent activity')).toBeNull()
    expect(screen.queryByRole('region', { name: 'Monitor health' })).not.toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Mesh' })).not.toBeInTheDocument()
  })

  it('user menu shows the username and role', async () => {
    server.use(
      http.get('/api/v1/auth/session', () =>
        HttpResponse.json({
          ...sessionBody(['system:read']),
          principal: { kind: 'user', user: { id: 'u1', username: 'ada.l', display_name: 'Ada Lovelace', role: 'admin', status: 'active', created_at: '2026-01-01T00:00:00Z' } },
        }),
      ),
      http.get('/api/v1/system/health', () => HttpResponse.json(health())),
    )
    await renderApp('/')
    const trigger = await screen.findByRole('button', { name: 'User menu' })
    expect(trigger).toHaveTextContent('ada.l')
    await userEvent.setup().click(trigger)
    expect(await screen.findByText('admin')).toBeInTheDocument()
    expect(screen.queryByText('Ada Lovelace')).toBeNull()
  })
})
