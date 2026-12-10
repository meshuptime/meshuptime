import { QueryClientProvider, useQuery } from '@tanstack/react-query'
import { renderHook, screen, waitFor, within } from '@testing-library/react'
import type { ReactNode } from 'react'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { detail } from '../../../test/incidents'
import { ID, mockSession, monitor, problem, READ } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { monitorsSummaryQuery, incidentsSummaryQuery } from '@/features/overview/queries'
import { useIncidentAction } from '@/features/incidents/queries'
import { useScheduleMaintenance } from '@/features/maintenance/queries'
import { useCreateMonitor } from './queries'

const SUM = {
  open: { total: 6, by_impact: { critical: 1, major: 2, minor: 1, none: 2 }, by_kind: { auto: 1, manual: 3, maintenance: 2 } },
  maintenance: { scheduled: 3, in_progress: 1 },
}
const row = (id: string, over: object = {}) => ({
  id, kind: 'manual', lifecycle: 'open', title: `Incident ${id}`, impact: 'major', monitors: [ID],
  opened_at: '2026-12-07T08:00:00Z', ...over,
})
const win = (id: string, phase: string) =>
  row(id, {
    kind: 'maintenance', lifecycle: 'open', phase, title: `Window ${id}`, impact: null,
    window: { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z' },
  })

let seen: string[] = []
let failing = false

function mockDetail(permissions: string[]) {
  seen = []
  failing = false
  mockSession(permissions)
  server.use(
    http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor(), { headers: { ETag: '"e"' } })),
    http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
    http.get('/api/v1/incidents/summary', ({ request }) => {
      const u = new URL(request.url)
      seen.push(u.pathname + u.search)
      if (failing) return problem(500, 'internal', 'Boom')
      return HttpResponse.json(SUM)
    }),
    http.get('/api/v1/incidents', ({ request }) => {
      const u = new URL(request.url)
      seen.push(u.pathname + u.search)
      if (failing) return problem(500, 'internal', 'Boom')
      if (u.searchParams.get('kind') === 'maintenance') {
        return HttpResponse.json({ items: [win('w1', 'in_progress'), win('w2', 'scheduled')] })
      }
      return HttpResponse.json({ items: [row('i1'), row('i2', { lifecycle: 'resolved', impact: 'minor' }), win('w3', 'scheduled')] })
    }),
  )
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

const params = (path: string) => {
  const u = new URL(path, 'http://x')
  return [u.pathname, Object.fromEntries(u.searchParams)] as const
}

describe('monitor detail incidents section', () => {
  it('asks the API for the summary, the latest five and the active maintenance, with exact params', async () => {
    mockDetail([...READ, 'incidents:read'])
    await renderApp(`/monitors/${ID}`)
    await screen.findByText('Incident i1')
    await screen.findByText('Window w1')
    expect(seen.map(params)).toEqual(
      expect.arrayContaining([
        ['/api/v1/incidents/summary', { monitor: ID }],
        ['/api/v1/incidents', { monitor: ID, state: 'all', order: 'newest', limit: '5' }],
        ['/api/v1/incidents', { monitor: ID, kind: 'maintenance', phase: 'scheduled,in_progress', order: 'newest', limit: '5' }],
      ]),
    )
    expect(seen).toHaveLength(3)
  })

  it('shows the API numbers as given', async () => {
    mockDetail([...READ, 'incidents:read'])
    await renderApp(`/monitors/${ID}`)
    await screen.findByText('Incident i1')
    expect(screen.getByTestId('incidents-open')).toHaveTextContent('6')
    expect(screen.getByTestId('impact-critical')).toHaveTextContent('1')
    expect(screen.getByTestId('impact-major')).toHaveTextContent('2')
    expect(screen.getByTestId('impact-minor')).toHaveTextContent('1')
    expect(screen.getByTestId('impact-none')).toHaveTextContent('2')
    expect(screen.getByTestId('kind-auto')).toHaveTextContent('1')
    expect(screen.getByTestId('kind-manual')).toHaveTextContent('3')
    expect(screen.getByTestId('kind-maintenance')).toHaveTextContent('2')
    expect(screen.getByTestId('maintenance-scheduled')).toHaveTextContent('3')
    expect(screen.getByTestId('maintenance-in-progress')).toHaveTextContent('1')
  })

  it('renders the latest rows in API order with a phase and window for maintenance, linked to each incident', async () => {
    mockDetail([...READ, 'incidents:read'])
    await renderApp(`/monitors/${ID}`)
    await screen.findByText('Incident i1')
    const latest = screen.getByRole('list', { name: 'Latest incidents' })
    const links = within(latest).getAllByRole('link')
    expect(links.map((l) => l.textContent)).toEqual(['Incident i1', 'Incident i2', 'Window w3'])
    expect(links[0]).toHaveAttribute('href', '/incidents/i1')
    const w3 = within(latest).getByText('Window w3').closest('li')!
    expect(within(w3).getByText('scheduled')).toBeInTheDocument()
    expect(w3.querySelectorAll('time').length).toBe(2)
    expect(within(latest).getByText('Incident i2').closest('li')).toHaveTextContent('resolved')
  })

  it('lists active maintenance with its phase and window', async () => {
    mockDetail([...READ, 'incidents:read'])
    await renderApp(`/monitors/${ID}`)
    await screen.findByText('Window w1')
    const active = screen.getByRole('list', { name: 'Scheduled and in-progress maintenance' })
    const items = within(active).getAllByRole('listitem')
    expect(items).toHaveLength(2)
    expect(items[0]).toHaveTextContent('Window w1')
    expect(within(items[0]!).getByText('In progress')).toBeInTheDocument()
    expect(items[0]!.querySelectorAll('time').length).toBe(2)
    expect(within(items[0]!).getByRole('link', { name: 'Window w1' })).toHaveAttribute('href', '/incidents/w1')
  })

  it('names an untitled automatic incident of this monitor by the monitor, not by its short id', async () => {
    mockDetail([...READ, 'incidents:read'])
    server.use(
      http.get('/api/v1/incidents', ({ request }) => {
        if (new URL(request.url).searchParams.get('kind') === 'maintenance') return HttpResponse.json({ items: [] })
        return HttpResponse.json({
          items: [
            row('aaaaaaaa-1111', { kind: 'auto', title: null, monitor_id: ID, monitors: [ID] }),
            row('bbbbbbbb-2222', { kind: 'auto', title: null, monitor_id: null, monitors: [ID] }),
          ],
        })
      }),
    )
    await renderApp(`/monitors/${ID}`)
    const latest = await screen.findByRole('list', { name: 'Latest incidents' })
    await waitFor(() => expect(within(latest).getAllByRole('link')).toHaveLength(2))
    const links = within(latest).getAllByRole('link')
    expect(links[0]).toHaveTextContent('web')
    expect(links[0]).toHaveAttribute('href', '/incidents/aaaaaaaa-1111')
    expect(links[1]).toHaveTextContent('bbbbbbbb')
  })

  it('keeps both links to the filtered lists', async () => {
    mockDetail([...READ, 'incidents:read'])
    await renderApp(`/monitors/${ID}`)
    const all = await screen.findByRole('link', { name: 'Incidents for this monitor' })
    const maint = screen.getByRole('link', { name: 'Maintenance for this monitor' })
    const a = new URL(all.getAttribute('href')!, 'http://x')
    expect(a.pathname).toBe('/incidents')
    expect(Object.fromEntries(a.searchParams)).toEqual({ monitor: ID, state: 'all' })
    const m = new URL(maint.getAttribute('href')!, 'http://x')
    expect(m.pathname).toBe('/incidents')
    expect(Object.fromEntries(m.searchParams)).toEqual({ monitor: ID, kind: 'maintenance', state: 'all' })
  })

  it('sends no incident request and renders nothing without incidents:read', async () => {
    mockDetail(READ)
    await renderApp(`/monitors/${ID}`)
    await screen.findByText('Configuration', { selector: '[data-slot="card-title"]' })
    expect(screen.queryByRole('link', { name: 'Incidents for this monitor' })).toBeNull()
    expect(screen.queryByRole('link', { name: 'Maintenance for this monitor' })).toBeNull()
    expect(seen).toEqual([])
  })

  it('shows a notice when the API fails and keeps the links', async () => {
    mockDetail([...READ, 'incidents:read'])
    failing = true
    await renderApp(`/monitors/${ID}`)
    expect((await screen.findAllByText('Boom', {}, { timeout: 3000 })).length).toBeGreaterThan(0)
    expect(screen.getByRole('link', { name: 'Incidents for this monitor' })).toBeInTheDocument()
    expect(screen.queryByTestId('incidents-open')).toBeNull()
  })

  it('keeps the last data under a notice when a refresh fails', async () => {
    mockDetail([...READ, 'incidents:read'])
    const { qc } = await renderApp(`/monitors/${ID}`)
    await screen.findByText('Incident i1')
    failing = true
    void qc.invalidateQueries({ queryKey: ['incidents', 'monitor-section'] })
    expect((await screen.findAllByText('Boom', {}, { timeout: 3000 })).length).toBeGreaterThan(0)
    expect(screen.getByText('Incident i1')).toBeInTheDocument()
    expect(screen.getByTestId('incidents-open')).toHaveTextContent('6')
  })

  it('refetches the monitor section and the Overview summary after an incident action', async () => {
    mockDetail([...READ, 'incidents:read'])
    server.use(http.post('/api/v1/incidents/i1/acknowledge', () => HttpResponse.json(detail({ id: 'i1' }))))
    const { qc } = await renderApp(`/monitors/${ID}`)
    await screen.findByText('Incident i1')
    const wrapper = ({ children }: { children: ReactNode }) => <QueryClientProvider client={qc}>{children}</QueryClientProvider>
    const { result } = renderHook(() => ({ overview: useQuery(incidentsSummaryQuery()), act: useIncidentAction('i1') }), { wrapper })
    await waitFor(() => expect(result.current.overview.data).toBeDefined())
    seen = []
    result.current.act.mutate({ action: 'acknowledge' })
    await waitFor(() => expect(seen.map(params)).toEqual(expect.arrayContaining([
      ['/api/v1/incidents/summary', { monitor: ID }],
      ['/api/v1/incidents/summary', {}],
      ['/api/v1/incidents', { monitor: ID, state: 'all', order: 'newest', limit: '5' }],
      ['/api/v1/incidents', { monitor: ID, kind: 'maintenance', phase: 'scheduled,in_progress', order: 'newest', limit: '5' }],
    ])))
  })

  it('refetches the monitor section after a maintenance window is scheduled', async () => {
    mockDetail([...READ, 'incidents:read'])
    server.use(http.post('/api/v1/maintenance', () => HttpResponse.json(detail({ id: 'w9' }))))
    const { qc } = await renderApp(`/monitors/${ID}`)
    await screen.findByText('Incident i1')
    const wrapper = ({ children }: { children: ReactNode }) => <QueryClientProvider client={qc}>{children}</QueryClientProvider>
    const { result } = renderHook(() => useScheduleMaintenance(), { wrapper })
    seen = []
    result.current.mutate({ starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z', monitors: [ID] } as never)
    await waitFor(() => expect(seen.map(params)).toContainEqual(['/api/v1/incidents/summary', { monitor: ID }]))
  })

  it('refetches the monitors summary after a monitor is created', async () => {
    mockDetail([...READ, 'incidents:read'])
    let hits = 0
    server.use(
      http.get('/api/v1/monitors/summary', () => {
        hits++
        return HttpResponse.json({ total: 1, enabled: 1, disabled: 0, conflicted: 0, by_type: {}, by_health: {} })
      }),
      http.post('/api/v1/monitors', () => HttpResponse.json(monitor(), { status: 201 })),
    )
    const { qc } = await renderApp(`/monitors/${ID}`)
    const wrapper = ({ children }: { children: ReactNode }) => <QueryClientProvider client={qc}>{children}</QueryClientProvider>
    const { result } = renderHook(() => ({ s: useQuery(monitorsSummaryQuery()), c: useCreateMonitor() }), { wrapper })
    await waitFor(() => expect(hits).toBe(1))
    result.current.c.mutate({} as never)
    await waitFor(() => expect(hits).toBe(2))
  })

  it('shows loading placeholders, not empty labels, until the API answers', async () => {
    mockDetail([...READ, 'incidents:read'])
    server.use(
      http.get('/api/v1/incidents/summary', async () => {
        await new Promise((r) => setTimeout(r, 300))
        return HttpResponse.json(SUM)
      }),
      http.get('/api/v1/incidents', async () => {
        await new Promise((r) => setTimeout(r, 300))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp(`/monitors/${ID}`)
    await screen.findByLabelText('Loading counts')
    expect(screen.getAllByLabelText(/^Loading (latest incidents|scheduled and in-progress maintenance)$/)).toHaveLength(2)
    expect(screen.queryByText('No incidents.')).toBeNull()
    expect(await screen.findByText('No incidents.')).toBeInTheDocument()
  })
})
