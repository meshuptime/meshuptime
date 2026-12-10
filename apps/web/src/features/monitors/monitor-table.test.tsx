import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { monitor, mockSession, READ, WRITE } from '../../../test/monitors'
import { server } from '../../../test/msw'

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

describe('monitor list', () => {
  it('a 200-character name renders truncated with the full name in title', async () => {
    mockSession(READ)
    const long = 'n'.repeat(200)
    server.use(http.get('/api/v1/monitors', () => HttpResponse.json({ items: [monitor({ name: long })] })))
    await renderApp('/monitors')
    const cell = await screen.findByTitle(long)
    expect(cell).toHaveClass('truncate')
    expect(cell.textContent).toBe(long)
  })

  it('never sends junk URL params to the API', async () => {
    mockSession(READ)
    const urls: URL[] = []
    server.use(
      http.get('/api/v1/monitors', ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [monitor()] })
      }),
    )
    await renderApp('/monitors?type=bogus&enabled=maybe&foo=bar')
    await waitFor(() => expect(urls.length).toBeGreaterThan(0))
    expect([...urls[0].searchParams.keys()].sort()).toEqual(['limit'])
  })

  it('type and enabled filters map to the query params type= and enabled=', async () => {
    mockSession(WRITE)
    const urls: URL[] = []
    server.use(
      http.get('/api/v1/monitors', ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [monitor()] })
      }),
    )
    const { router } = await renderApp('/monitors')
    await screen.findByText('web')
    expect(urls[0].searchParams.get('limit')).toBe('50')
    expect(urls[0].searchParams.has('type')).toBe(false)
    const user = userEvent.setup()
    await user.selectOptions(screen.getByLabelText('Type'), 'tcp')
    await user.selectOptions(screen.getByLabelText('Enabled'), 'false')
    await waitFor(() => {
      const last = urls.at(-1)!
      expect(last.searchParams.get('type')).toBe('tcp')
      expect(last.searchParams.get('enabled')).toBe('false')
    })
    expect(router.state.location.search).toMatchObject({ type: 'tcp', enabled: false })
  })

  it('shows a target column derived from each check', async () => {
    mockSession(READ)
    const id = (n: number) => `00000000-0000-0000-0000-00000000001${n}`
    const items = [
      monitor({ id: id(1), name: 'h', check: { type: 'http', url: 'https://example.com/health' } }),
      monitor({ id: id(2), name: 't', check: { type: 'tcp', host: 'db.internal', port: 5432 } }),
      monitor({ id: id(3), name: 'd', check: { type: 'dns', name: 'example.com', record_type: 'aaaa' } }),
      monitor({ id: id(4), name: 'l', check: { type: 'tls', host: 'example.com', port: 443, min_days_remaining: 14 } }),
      monitor({ id: id(5), name: 'b', check: { type: 'heartbeat', grace_seconds: 60 } }),
    ]
    server.use(http.get('/api/v1/monitors', () => HttpResponse.json({ items })))
    await renderApp('/monitors')
    expect(await screen.findByRole('columnheader', { name: 'Target' })).toBeInTheDocument()
    expect(screen.getByText('https://example.com/health')).toBeInTheDocument()
    expect(screen.getByText('db.internal:5432')).toBeInTheDocument()
    expect(screen.getByText('example.com (AAAA)')).toBeInTheDocument()
    expect(screen.getByText('example.com:443')).toBeInTheDocument()
  })

  it('leads with name and health, with different labels for unknown and unreported health', async () => {
    mockSession(READ)
    const A = '00000000-0000-0000-0000-0000000000a1'
    const B = '00000000-0000-0000-0000-0000000000a2'
    const C = '00000000-0000-0000-0000-0000000000a3'
    const h = (id: string, state: string, reason?: string) => ({
      monitor_id: id, name: 'x', monitor_type: 'tcp', revision_id: 'r', state, reason, counted: 1, failing: 0, probes: [],
    })
    server.use(
      http.get('/api/v1/monitors', () =>
        HttpResponse.json({ items: [monitor({ id: A, name: 'alpha' }), monitor({ id: B, name: 'bravo' }), monitor({ id: C, name: 'charlie' })] }),
      ),
      http.get('/api/v1/monitors/health', () =>
        HttpResponse.json({ items: [h(A, 'operational'), h(B, 'unknown', 'awaiting_first_ping')] }),
      ),
    )
    await renderApp('/monitors')
    const table = await screen.findByRole('table', { name: 'Monitors' })
    expect(within(table).getAllByRole('columnheader').slice(0, 2).map((cell) => cell.textContent)).toEqual([
      'Name', 'Health (mesh-wide, as this node computes it)',
    ])
    expect(within(table).getByRole('columnheader', { name: 'Config updated' })).toBeInTheDocument()
    const row = (name: string) => screen.getByText(name).closest('tr') as HTMLElement
    await waitFor(() => expect(within(row('alpha')).getByText('operational')).toBeInTheDocument())
    expect(within(row('bravo')).getByText('unknown')).toBeInTheDocument()
    expect(within(row('bravo')).getByText('awaiting first ping')).toBeInTheDocument()
    expect(within(row('charlie')).getByTestId('health-none')).toHaveTextContent('Not reported')
  })

  it('hides New monitor without monitors:write', async () => {
    mockSession(READ)
    server.use(http.get('/api/v1/monitors', () => HttpResponse.json({ items: [] })))
    await renderApp('/monitors')
    await screen.findByText(/No monitors/)
    expect(screen.queryByRole('link', { name: 'New monitor' })).toBeNull()
  })
})
