import { act, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { mockSession } from '../../../test/monitors'
import { server } from '../../../test/msw'

const node = (id: string, name: string, over: object = {}) => ({
  id, name, region: 'eu-west', deployment_id: 'dep', app_version: '0.1.0', schema_version: 1,
  roles: ['api', 'worker'], capabilities: ['http', 'dns'], capacity: 8, labels: { tier: 'edge' },
  registered_at: '2026-12-01T00:00:00Z', updated_at: '2026-12-06T09:00:00Z', local: false, liveness: 'alive',
  ...over,
})

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

describe('nodes', () => {
  it('table shows name, region, roles, liveness badge, app_version, a local marker; links to detail', async () => {
    mockSession(['nodes:read'])
    server.use(
      http.get('/api/v1/nodes', () =>
        HttpResponse.json({
          items: [node('n1', 'alpha', { local: true, liveness: 'self', app_version: '0.9.9' }), node('n2', 'bravo', { liveness: 'suspect', region: 'us-east' })],
        }),
      ),
    )
    await renderApp('/nodes')
    const link = await screen.findByRole('link', { name: 'alpha' })
    expect(link).toHaveAttribute('href', '/nodes/n1')
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    expect(screen.getByRole('heading', { level: 1, name: 'Nodes' })).toBeInTheDocument()
    const row = link.closest('tr')!
    expect(within(row).getByText('eu-west', { selector: 'td' })).toBeInTheDocument()
    expect(within(row).getByText('api, worker')).toBeInTheDocument()
    expect(within(row).getByText('self')).toBeInTheDocument()
    expect(within(row).getByText('0.9.9')).toBeInTheDocument()
    expect(within(row).getByText('local')).toBeInTheDocument()
    const other = screen.getByRole('link', { name: 'bravo' }).closest('tr')!
    expect(within(other).getByText('suspect')).toBeInTheDocument()
    expect(within(other).queryByText('local')).toBeNull()
  })

  it('node detail shows capabilities, labels, geo, capacity', async () => {
    mockSession(['nodes:read'])
    server.use(
      http.get('/api/v1/nodes/n1', () =>
        HttpResponse.json(node('n1', 'alpha', { geo: { lat: 52.52, lon: 13.4 }, capacity: 16 })),
      ),
    )
    await renderApp('/nodes/n1')
    expect(await screen.findByRole('heading', { name: 'alpha', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('http, dns')).toBeInTheDocument()
    expect(screen.getByText('tier=edge')).toBeInTheDocument()
    expect(screen.getByText('52.52, 13.4')).toBeInTheDocument()
    expect(screen.getByText('16')).toBeInTheDocument()
  })

  it('recovers from a list failure without presenting a missing node', async () => {
    mockSession(['nodes:read'])
    let available = false
    server.use(http.get('/api/v1/nodes', () => available
      ? HttpResponse.json({ items: [node('n1', 'alpha')] })
      : new HttpResponse(null, { status: 404, statusText: 'Not Found' })))
    await renderApp('/nodes')
    expect(await screen.findByText('Couldn’t load nodes')).toBeInTheDocument()
    expect(screen.queryByText('Not Found')).not.toBeInTheDocument()
    expect(screen.queryByRole('table')).not.toBeInTheDocument()
    available = true
    await userEvent.setup().click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByRole('link', { name: 'alpha' })).toBeInTheDocument()
    expect(screen.queryByText('Couldn’t load nodes')).not.toBeInTheDocument()
  })

  it('retains the last successful rows and reports when they were fetched', async () => {
    mockSession(['nodes:read'])
    let available = true
    server.use(http.get('/api/v1/nodes', () => available
      ? HttpResponse.json({ items: [node('n1', 'alpha')] })
      : new HttpResponse(null, { status: 503 })))
    const { qc } = await renderApp('/nodes')
    await screen.findByRole('link', { name: 'alpha' })
    const lastFetched = qc.getQueryState(['nodes', 'list'])!.dataUpdatedAt
    available = false
    await act(() => qc.invalidateQueries({ queryKey: ['nodes', 'list'] }))
    expect(await screen.findByText('Couldn’t refresh. Showing last known data.')).toBeInTheDocument()
    expect(screen.getByText('Last fetched').querySelector('time')).toHaveAttribute('datetime', new Date(lastFetched).toISOString())
    expect(screen.getByRole('link', { name: 'alpha' })).toBeInTheDocument()
  })

  it('shows a distinct confirmed empty state', async () => {
    mockSession(['nodes:read'])
    server.use(http.get('/api/v1/nodes', () => HttpResponse.json({ items: [] })))
    await renderApp('/nodes')
    expect(await screen.findByText('No nodes registered')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Retry' })).not.toBeInTheDocument()
  })

  it('only calls a missing individual node “not found”', async () => {
    mockSession(['nodes:read'])
    server.use(http.get('/api/v1/nodes/missing', () => new HttpResponse(null, { status: 404 })))
    await renderApp('/nodes/missing')
    expect(await screen.findByText('Node not found')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Back to nodes' })).toHaveAttribute('href', '/nodes')
  })
})
