import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { detail, event, incident, INC, IREAD, IWRITE, M1, M2, mockIncidentSession, mockMonitorNames } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'

const OTHER = '00000000-0000-0000-0000-0000000000c9'

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  mockMonitorNames()
})

describe('incident list', () => {
  it('defaults to state=open and sends filters as query params', async () => {
    mockIncidentSession(IREAD)
    const urls: URL[] = []
    server.use(
      http.get('/api/v1/incidents', ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [incident()] })
      }),
    )
    const { router } = await renderApp('/incidents')
    await screen.findByText('Checkout is slow')
    expect(urls[0].searchParams.get('state')).toBe('open')
    expect(urls[0].searchParams.get('limit')).toBe('50')
    expect(urls[0].searchParams.get('order')).toBe('newest')
    expect(urls[0].searchParams.has('include_merged')).toBe(false)
    const user = userEvent.setup()
    await user.selectOptions(screen.getByLabelText('State'), 'resolved')
    await user.selectOptions(screen.getByLabelText('Kind'), 'auto')
    await waitFor(() => {
      const last = urls.at(-1)!
      expect(last.searchParams.get('state')).toBe('resolved')
      expect(last.searchParams.get('kind')).toBe('auto')
    })
    await user.selectOptions(await screen.findByLabelText('Monitor'), M2)
    await waitFor(() => expect(urls.at(-1)!.searchParams.get('monitor')).toBe(M2))
    expect(router.state.location.search).toMatchObject({ state: 'resolved', kind: 'auto', monitor: M2 })
  })

  it('never sends junk URL params to the API', async () => {
    mockIncidentSession(IREAD)
    const urls: URL[] = []
    server.use(
      http.get('/api/v1/incidents', ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/incidents?state=bogus&kind=nope&monitor=zzz&foo=bar')
    await waitFor(() => expect(urls.length).toBeGreaterThan(0))
    expect(urls[0].searchParams.get('state')).toBe('open')
    expect([...urls[0].searchParams.keys()].sort()).toEqual(['limit', 'order', 'state'])
  })

  it('shows the monitor name for auto incidents, the columns and a link to the detail', async () => {
    mockIncidentSession(IREAD)
    server.use(
      http.get('/api/v1/incidents', () =>
        HttpResponse.json({
          items: [
            incident({ id: '00000000-0000-0000-0000-0000000000c2', kind: 'auto', title: null, monitor_id: M1, impact: null, progress: null, lifecycle: 'provisional' }),
            incident({ acknowledged: { by: 'ada', at: '2026-12-07T08:05:00Z' } }),
          ],
        }),
      ),
    )
    await renderApp('/incidents')
    const link = await screen.findByRole('link', { name: 'checkout-api' })
    expect(link).toHaveAttribute('href', '/incidents/00000000-0000-0000-0000-0000000000c2')
    const table = screen.getByRole('table', { name: 'Incidents' })
    expect(within(table).getAllByRole('columnheader').map((cell) => cell.textContent)).toEqual([
      'Incident', 'Impact', 'Opened', 'Progress', 'Acknowledged', 'Resolved',
    ])
    expect(within(link.closest('tr')!).getByText('provisional')).toBeInTheDocument()
    expect(within(link.closest('tr')!).getByText('Automatic')).toBeInTheDocument()
    expect(table.querySelector('time[datetime="2026-12-07T08:05:00.000Z"]')).not.toBeNull()
  })

  it('remembers validated incident-list filters through detail and back', async () => {
    mockIncidentSession(IREAD)
    server.use(
      http.get('/api/v1/incidents', () => HttpResponse.json({ items: [incident()] })),
      http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(detail())),
    )
    const { router } = await renderApp(`/incidents?state=all&kind=manual&monitor=${M1}&junk=ignored`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('link', { name: 'Checkout is slow' }))
    await screen.findByRole('heading', { name: 'Checkout is slow', level: 1 })
    expect(router.state.location.search).toEqual({ state: 'all', kind: 'manual', monitor: M1 })
    await user.click(await screen.findByRole('link', { name: 'Back to incidents' }))
    expect(await screen.findByLabelText('Monitor')).toHaveValue(M1)
    expect(screen.getByLabelText('State')).toHaveValue('all')
    expect(screen.getByLabelText('Kind')).toHaveValue('manual')
  })

  it('maintenance rows show the API phase and the window, not a lifecycle', async () => {
    mockIncidentSession(IREAD)
    server.use(
      http.get('/api/v1/incidents', () =>
        HttpResponse.json({
          items: [incident({ kind: 'maintenance', lifecycle: 'open', title: 'DB upgrade', impact: null, progress: null, phase: 'completed', window: { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z' } })],
        }),
      ),
    )
    await renderApp('/incidents')
    const row = (await screen.findByRole('link', { name: 'DB upgrade' })).closest('tr')!
    expect(within(row).getByText('completed')).toBeInTheDocument()
    expect(within(row).queryByText('open')).not.toBeInTheDocument()
    expect(row.querySelector('time[title="2026-12-08T01:00:00Z (UTC)"]')).not.toBeNull()
    expect(row.querySelector('time[title="2026-12-08T02:00:00Z (UTC)"]')).not.toBeNull()
  })

  it('keeps the monitor filter visible, with the short id, when the URL monitor is not in the names list', async () => {
    mockIncidentSession(IREAD)
    const GONE = '11111111-2222-3333-4444-555555555555'
    const urls: URL[] = []
    server.use(
      http.get('/api/v1/incidents', ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp(`/incidents?monitor=${GONE}`)
    const select = await screen.findByLabelText('Monitor')
    await waitFor(() => expect(select).toHaveValue(GONE))
    expect(within(select).getByRole('option', { name: '11111111' })).toBeInTheDocument()
    expect(urls[0].searchParams.get('monitor')).toBe(GONE)
  })

  it('keeps the monitor filter visible when the monitor names failed to load', async () => {
    mockIncidentSession(['incidents:read'])
    server.use(
      http.get('/api/v1/monitors', () => problem(403, 'forbidden', 'Forbidden', { detail: 'needs monitors:read' })),
      http.get('/api/v1/incidents', () => HttpResponse.json({ items: [] })),
    )
    await renderApp(`/incidents?monitor=${M2}`)
    const select = await screen.findByLabelText('Monitor')
    expect(select).toHaveValue(M2)
  })

  it('no longer claims the list is oldest first, and every page carries order=newest with its own cursor', async () => {
    mockIncidentSession(IREAD)
    const urls: URL[] = []
    server.use(
      http.get('/api/v1/incidents', ({ request }) => {
        const u = new URL(request.url)
        urls.push(u)
        return HttpResponse.json(
          u.searchParams.has('cursor') ? { items: [incident({ id: OTHER, title: 'Older one' })] } : { items: [incident()], next_cursor: 'c1' },
        )
      }),
    )
    await renderApp('/incidents')
    await screen.findByText('Checkout is slow')
    expect(screen.queryByText(/oldest first/i)).not.toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: /load more/i }))
    await screen.findByText('Older one')
    // A background refetch may add requests (it refetches every loaded page), so assert the invariants rather than an
    // exact request count: every request asks for newest first, the first page has no cursor, and the next page is
    // asked for with the cursor the first one returned.
    const pairs = urls.map((u) => [u.searchParams.get('order'), u.searchParams.get('cursor')])
    expect(pairs.every(([order]) => order === 'newest')).toBe(true)
    expect(pairs[0]).toEqual(['newest', null])
    expect(pairs).toContainEqual(['newest', 'c1'])
  })

  it('no open incident button when the monitor list cannot load', async () => {
    mockIncidentSession(['incidents:read', 'incidents:write'])
    server.use(
      http.get('/api/v1/monitors', () => problem(403, 'forbidden', 'Forbidden', { detail: 'needs monitors:read' })),
      http.get('/api/v1/incidents', () => HttpResponse.json({ items: [] })),
    )
    await renderApp('/incidents')
    await screen.findByText(/No incidents/)
    expect(screen.queryByRole('button', { name: 'Open incident' })).not.toBeInTheDocument()
  })

  it('the open incident button needs incidents:write', async () => {
    mockIncidentSession(IREAD)
    server.use(http.get('/api/v1/incidents', () => HttpResponse.json({ items: [] })))
    await renderApp('/incidents')
    await screen.findByText(/No incidents/)
    expect(screen.queryByRole('button', { name: 'Open incident' })).not.toBeInTheDocument()
  })
})

describe('incident detail', () => {
  const show = (d: object) => server.use(http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(d)))

  it('renders each event kind, oldest first, with author', async () => {
    mockIncidentSession(IREAD)
    show(
      detail({}, [
        event('detected', { state: 'down', reason: 'rule_met' }),
        event('confirmed'),
        event('opened', { title: 'Checkout is slow', impact: 'major', message: 'Users report errors', monitors: [M1] }),
        event('update', { progress: 'identified', message: 'Found the cause', impact: 'minor' }),
        event('acknowledged'),
        event('resolved', { message: 'All good', by: 'user' }),
        event('reopened', { message: 'Back again' }),
        event('merged', { into: OTHER }),
        event('scheduled', { title: 'DB upgrade', starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z' }),
        event('cancelled'),
      ]),
    )
    await renderApp(`/incidents/${INC}`)
    await screen.findByText('Found the cause')
    const text = screen.getAllByRole('listitem').map((i) => i.textContent ?? '')
    const find = (s: string) => text.findIndex((t) => t.includes(s))
    expect(find('Detected')).toBeGreaterThanOrEqual(0)
    expect(find('rule_met')).toBeGreaterThanOrEqual(0)
    expect(find('Confirmed')).toBeGreaterThan(find('Detected'))
    expect(find('Users report errors')).toBeGreaterThan(find('Confirmed'))
    expect(find('Found the cause')).toBeGreaterThan(find('Users report errors'))
    expect(find('identified')).toBeGreaterThanOrEqual(0)
    expect(find('Acknowledged')).toBeGreaterThanOrEqual(0)
    expect(find('All good')).toBeGreaterThanOrEqual(0)
    expect(find('Back again')).toBeGreaterThanOrEqual(0)
    expect(find('DB upgrade')).toBeGreaterThanOrEqual(0)
    expect(find('Cancelled')).toBeGreaterThanOrEqual(0)
    expect(text.filter((t) => t.includes('ada')).length).toBe(10)
    expect(screen.getByRole('link', { name: /merged into/i })).toHaveAttribute('href', `/incidents/${OTHER}`)
  })

  it('header has badges, affected monitors as links, and a merged_into link', async () => {
    mockIncidentSession(IREAD)
    show(detail({ lifecycle: 'merged', merged_into: OTHER, monitors: [M1, M2] }))
    await renderApp(`/incidents/${INC}`)
    expect(await screen.findByRole('link', { name: 'checkout-api' })).toHaveAttribute('href', `/monitors/${M1}`)
    expect(screen.getByRole('link', { name: 'search-api' })).toBeInTheDocument()
    expect(screen.getByText('merged')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: /surviving incident/i })).toHaveAttribute('href', `/incidents/${OTHER}`)
  })

  it('unknown monitors show a short id', async () => {
    mockIncidentSession(IREAD)
    show(detail({ monitors: ['11111111-2222-3333-4444-555555555555'] }))
    await renderApp(`/incidents/${INC}`)
    expect(await screen.findByRole('link', { name: '11111111' })).toBeInTheDocument()
  })

  const buttons = () => ['Acknowledge', 'Post update', 'Resolve', 'Reopen'].filter((n) => screen.queryByRole('button', { name: n }))

  it.each([
    ['provisional', ['Acknowledge', 'Post update', 'Resolve']],
    ['open', ['Acknowledge', 'Post update', 'Resolve']],
    ['resolved', ['Reopen']],
    ['merged', []],
  ])('lifecycle %s offers %j', async (lifecycle, expected) => {
    mockIncidentSession(IWRITE)
    show(detail({ lifecycle }))
    await renderApp(`/incidents/${INC}`)
    await screen.findByText('Checkout is slow')
    expect(buttons()).toEqual(expected)
  })

  it('no actions without incidents:write', async () => {
    mockIncidentSession(IREAD)
    show(detail())
    await renderApp(`/incidents/${INC}`)
    await screen.findByText('Checkout is slow')
    expect(buttons()).toEqual([])
  })

  it('a 409 on acknowledge shows the reason calmly', async () => {
    mockIncidentSession(IWRITE)
    show(detail())
    server.use(
      http.post(`/api/v1/incidents/${INC}/acknowledge`, () =>
        problem(409, 'incident-not-open', 'Conflict', { detail: 'The incident is already resolved.' }),
      ),
    )
    await renderApp(`/incidents/${INC}`)
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Acknowledge' }))
    expect(await screen.findByText('The incident is already resolved.')).toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('already resolved')
  })

  it('resolve sends the optional note', async () => {
    mockIncidentSession(IWRITE)
    show(detail())
    let body: unknown = 'unset'
    server.use(
      http.post(`/api/v1/incidents/${INC}/resolve`, async ({ request }) => {
        body = await request.json()
        return HttpResponse.json(detail({ lifecycle: 'resolved' }))
      }),
    )
    await renderApp(`/incidents/${INC}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Resolve' }))
    await user.type(screen.getByLabelText('Note (optional)'), 'fixed it')
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Resolve' }))
    await waitFor(() => expect(body).toEqual({ message: 'fixed it' }))
  })

  it('post update sends progress and message', async () => {
    mockIncidentSession(IWRITE)
    show(detail())
    let body: unknown
    server.use(
      http.post(`/api/v1/incidents/${INC}/updates`, async ({ request }) => {
        body = await request.json()
        return HttpResponse.json(detail())
      }),
    )
    await renderApp(`/incidents/${INC}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Post update' }))
    await user.selectOptions(screen.getByLabelText('Progress'), 'monitoring')
    await user.type(screen.getByLabelText('Message'), 'Watching')
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Post update' }))
    await waitFor(() => expect(body).toEqual({ progress: 'monitoring', message: 'Watching' }))
  })

  it('post update requires a message', async () => {
    mockIncidentSession(IWRITE)
    show(detail())
    await renderApp(`/incidents/${INC}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Post update' }))
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Post update' }))
    expect(await screen.findByText(/message is required/i)).toBeInTheDocument()
  })

  it.each([
    ['resolve', 'open', 'Resolve', 'Resolve', 'incident-not-open'],
    ['reopen', 'resolved', 'Reopen', 'Reopen', 'incident-not-resolved'],
    ['updates', 'open', 'Post update', 'Post update', 'incident-not-open'],
  ])('a 409 from %s closes the dialog and shows the calm notice', async (path, lifecycle, opener, submit, code) => {
    mockIncidentSession(IWRITE)
    show(detail({ lifecycle }))
    server.use(
      http.post(`/api/v1/incidents/${INC}/${path}`, () =>
        problem(409, code, 'Conflict', { detail: 'Not allowed in this state.' }),
      ),
    )
    await renderApp(`/incidents/${INC}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: opener }))
    if (path === 'updates') await user.type(screen.getByLabelText('Message'), 'hello')
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: submit }))
    expect(await screen.findByText('Not allowed in this state.')).toBeInTheDocument()
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(screen.getByRole('status')).toBeInTheDocument()
  })

  it('a poll that adds an event does not wipe a draft update', async () => {
    mockIncidentSession(IWRITE)
    let events: object[] = []
    server.use(http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(detail({}, events))))
    const { qc } = await renderApp(`/incidents/${INC}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Post update' }))
    await user.type(screen.getByLabelText('Message'), 'my draft')
    events = [event('update', { message: 'someone else', progress: 'identified' })]
    await qc.refetchQueries({ queryKey: ['incidents', 'detail', INC] })
    await screen.findByText('someone else')
    expect(screen.getByLabelText('Message')).toHaveValue('my draft')
  })

  it('a second update starts from the first update, not from the incident as it was', async () => {
    mockIncidentSession(IWRITE)
    let current = detail({ monitors: [M1], progress: 'investigating' })
    const bodies: { monitors?: string[]; progress: string; message: string }[] = []
    server.use(
      http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(current)),
      http.post(`/api/v1/incidents/${INC}/updates`, async ({ request }) => {
        const b = (await request.json()) as (typeof bodies)[number]
        bodies.push(b)
        current = detail({ monitors: b.monitors ?? current.monitors, progress: b.progress })
        return HttpResponse.json(current)
      }),
    )
    await renderApp(`/incidents/${INC}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Post update' }))
    let dialog = screen.getByRole('dialog')
    await user.selectOptions(within(dialog).getByLabelText('Progress'), 'identified')
    await user.click(await within(dialog).findByRole('checkbox', { name: 'search-api' }))
    await user.type(within(dialog).getByLabelText('Message'), 'first')
    await user.click(within(dialog).getByRole('button', { name: 'Post update' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    await user.click(screen.getByRole('button', { name: 'Post update' }))
    dialog = screen.getByRole('dialog')
    expect(within(dialog).getByLabelText('Progress')).toHaveValue('identified')
    await user.type(within(dialog).getByLabelText('Message'), 'second')
    await user.click(within(dialog).getByRole('button', { name: 'Post update' }))
    await waitFor(() => expect(bodies).toHaveLength(2))
    expect(bodies[0]).toMatchObject({ progress: 'identified', monitors: [M1, M2] })
    expect(bodies[1]).toEqual({ progress: 'identified', message: 'second' })
  })

  it('opening the update dialog shows the incident as it changed while it was closed', async () => {
    mockIncidentSession(IWRITE)
    let current = detail({ progress: 'investigating' })
    server.use(http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(current)))
    const { qc } = await renderApp(`/incidents/${INC}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Post update' }))
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    current = detail({ progress: 'monitoring', monitors: [M1, M2] })
    await qc.refetchQueries({ queryKey: ['incidents', 'detail', INC] })
    await user.click(screen.getByRole('button', { name: 'Post update' }))
    const dialog = screen.getByRole('dialog')
    expect(within(dialog).getByLabelText('Progress')).toHaveValue('monitoring')
    expect(await within(dialog).findByRole('checkbox', { name: 'search-api' })).toBeChecked()
  })

  it('hides Acknowledge once acknowledged', async () => {
    mockIncidentSession(IWRITE)
    show(detail({ acknowledged: { by: 'ada', at: '2026-12-07T08:05:00Z' } }))
    await renderApp(`/incidents/${INC}`)
    await screen.findByText('Checkout is slow')
    expect(buttons()).toEqual(['Post update', 'Resolve'])
  })

  it('promotes Post update after acknowledgement without moving keyboard focus', async () => {
    mockIncidentSession(IWRITE)
    let current = detail()
    server.use(
      http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(current)),
      http.post(`/api/v1/incidents/${INC}/acknowledge`, () => {
        current = detail({ acknowledged: { by: 'ada', at: '2026-12-07T08:05:00Z' } })
        return HttpResponse.json(current)
      }),
    )
    await renderApp(`/incidents/${INC}`)
    const acknowledge = await screen.findByRole('button', { name: 'Acknowledge' })
    expect(acknowledge).toHaveAttribute('data-variant', 'default')
    expect(screen.getByRole('button', { name: 'Resolve' })).toHaveAttribute('data-variant', 'outline')
    acknowledge.focus()
    await userEvent.setup().keyboard('{Enter}')
    await waitFor(() => expect(screen.getByRole('button', { name: 'Post update' })).toHaveAttribute('data-variant', 'default'))
    expect(screen.getByRole('button', { name: 'Post update' })).toBe(acknowledge)
    expect(acknowledge).toHaveFocus()
  })

  it('maintenance incidents have no actions, only a link to Maintenance', async () => {
    mockIncidentSession(IWRITE)
    show(detail({ kind: 'maintenance' }))
    await renderApp(`/incidents/${INC}`)
    await screen.findByText('Checkout is slow')
    expect(buttons()).toEqual([])
    // The nav has a Maintenance link too: this one is in the page body.
    expect(within(screen.getByText(/Managed under/)).getByRole('link', { name: 'Maintenance' })).toHaveAttribute('href', '/maintenance')
  })

  it('a maintenance window shows its phase and window, not the lifecycle or a resolved time', async () => {
    mockIncidentSession(IREAD)
    show(detail({ kind: 'maintenance', lifecycle: 'open', title: 'DB upgrade', impact: null, progress: null, phase: 'completed', window: { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z' } }))
    await renderApp(`/incidents/${INC}`)
    await screen.findByText('DB upgrade')
    expect(screen.getByText('completed')).toBeInTheDocument()
    expect(screen.queryByText('open')).not.toBeInTheDocument()
    expect(screen.queryByText(/Resolved:/)).not.toBeInTheDocument()
    expect(screen.getByText(/Window:/)).toBeInTheDocument()
    expect(document.querySelector('time[title="2026-12-08T02:00:00Z (UTC)"]')).not.toBeNull()
  })

  it('readers also get the link to Maintenance', async () => {
    mockIncidentSession(IREAD)
    show(detail({ kind: 'maintenance', phase: 'scheduled' }))
    await renderApp(`/incidents/${INC}`)
    await screen.findByText('Checkout is slow')
    expect(within(screen.getByText(/Managed under/)).getByRole('link', { name: 'Maintenance' })).toHaveAttribute('href', '/maintenance')
  })

  it('a merged incident and a missing one are calm status notices, not alerts', async () => {
    mockIncidentSession(IREAD)
    show(detail({ lifecycle: 'merged', merged_into: OTHER }))
    await renderApp(`/incidents/${INC}`)
    expect((await screen.findByText('This incident was merged')).closest('[role="status"]')).not.toBeNull()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('an incident the node does not know shows a status notice', async () => {
    mockIncidentSession(IREAD)
    server.use(http.get(`/api/v1/incidents/${INC}`, () => problem(404, 'not-found', 'Not found')))
    await renderApp(`/incidents/${INC}`)
    expect((await screen.findByText('Incident not found yet', {}, { timeout: 6000 })).closest('[role="status"]')).not.toBeNull()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  }, 10_000)

  it('keeps the stale incident when a refetch fails', async () => {
    mockIncidentSession(IREAD)
    let n = 0
    server.use(
      http.get(`/api/v1/incidents/${INC}`, () => {
        n++
        return n === 1 ? HttpResponse.json(detail()) : problem(503, 'unavailable', 'Service unavailable')
      }),
    )
    const { qc } = await renderApp(`/incidents/${INC}`)
    await screen.findByText('Checkout is slow')
    await qc.refetchQueries({ queryKey: ['incidents', 'detail', INC] })
    expect(await screen.findByText('Couldn’t refresh. Showing last known data.')).toBeInTheDocument()
    expect(screen.getByText('Checkout is slow')).toBeInTheDocument()
  })

  it('a 404 is retried before giving up', async () => {
    mockIncidentSession(IREAD)
    let n = 0
    server.use(
      http.get(`/api/v1/incidents/${INC}`, () => {
        n++
        return n < 2 ? problem(404, 'not-found', 'Not found') : HttpResponse.json(detail())
      }),
    )
    await renderApp(`/incidents/${INC}`)
    expect(await screen.findByText('Checkout is slow', {}, { timeout: 5000 })).toBeInTheDocument()
    expect(n).toBe(2)
  })
})

describe('open incident', () => {
  async function openForm() {
    mockIncidentSession(IWRITE)
    server.use(http.get('/api/v1/incidents', () => HttpResponse.json({ items: [] })))
    await renderApp('/incidents')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Open incident' }))
    return { user, dialog: screen.getByRole('dialog') }
  }

  it('validates title and monitors before posting', async () => {
    const { user, dialog } = await openForm()
    let posted = false
    server.use(http.post('/api/v1/incidents', () => ((posted = true), HttpResponse.json(detail()))))
    await user.click(within(dialog).getByRole('button', { name: 'Open incident' }))
    expect(await within(dialog).findByText(/title is required/i)).toBeInTheDocument()
    expect(within(dialog).getByText(/at least one monitor/i)).toBeInTheDocument()
    expect(posted).toBe(false)
  })

  it('posts the body and goes to the new incident', async () => {
    const { user, dialog } = await openForm()
    let body: unknown
    server.use(
      http.post('/api/v1/incidents', async ({ request }) => {
        body = await request.json()
        return HttpResponse.json(detail(), { status: 201 })
      }),
      http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(detail())),
    )
    await user.type(within(dialog).getByLabelText('Title'), 'Checkout is slow')
    await user.selectOptions(within(dialog).getByLabelText('Impact'), 'critical')
    await user.click(await within(dialog).findByRole('checkbox', { name: 'checkout-api' }))
    await user.click(within(dialog).getByRole('button', { name: 'Open incident' }))
    await waitFor(() => expect(body).toEqual({ title: 'Checkout is slow', impact: 'critical', monitors: [M1] }))
    expect(await screen.findByRole('heading', { name: 'Checkout is slow' })).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('maps a 422 onto the named field', async () => {
    const { user, dialog } = await openForm()
    server.use(
      http.post('/api/v1/incidents', () =>
        problem(422, 'validation-failed', 'Invalid', { errors: [{ path: 'title', message: 'contains control characters' }] }),
      ),
    )
    await user.type(within(dialog).getByLabelText('Title'), 'x')
    await user.click(await within(dialog).findByRole('checkbox', { name: 'checkout-api' }))
    await user.click(within(dialog).getByRole('button', { name: 'Open incident' }))
    expect(await within(dialog).findByText('contains control characters')).toBeInTheDocument()
  })
})
