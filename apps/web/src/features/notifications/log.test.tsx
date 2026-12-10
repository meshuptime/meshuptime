import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { INC, mockIncidentSession, mockMonitorNames, NODE } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { logQuery, notificationTone } from './log-queries'
import { validateLogSearch } from './log-search'

const CH = '00000000-0000-0000-0000-0000000000e1'
const CH2 = '00000000-0000-0000-0000-0000000000e2'
const N1 = 'a'.repeat(32)
const N2 = 'b'.repeat(32)
const N3 = 'c'.repeat(32)
const READ = ['notifications:read', 'monitors:read']
const WRITE = ['notifications:read', 'notifications:write', 'monitors:read']
const LIST = '/api/v1/notifications'

const note = (over: object = {}) => ({
  id: N1,
  channel_id: CH,
  created_at: '2026-12-07T08:00:00Z',
  on: 'opened',
  state: 'delivered',
  attempts: 1,
  incident_id: INC,
  ...over,
})

function mockChannels() {
  const base = {
    enabled: true,
    events: ['opened'],
    monitors: 'all',
    target: { type: 'email', to: ['a@example.com'] },
    deliverable_by: [NODE],
    etag: 'e',
    created_at: '2026-12-07T08:00:00Z',
    updated_at: '2026-12-07T08:00:00Z',
  }
  server.use(
    http.get('/api/v1/notification-channels', () =>
      HttpResponse.json({ items: [{ ...base, id: CH, name: 'Ops mail' }, { ...base, id: CH2, name: 'Pager' }] }),
    ),
  )
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  mockMonitorNames()
  mockChannels()
})

describe('log search params', () => {
  it('keeps only a known state and a UUID channel', () => {
    expect(validateLogSearch({ state: 'failed', channel: CH })).toEqual({ state: 'failed', channel: CH })
    expect(validateLogSearch({ state: 'bogus', channel: 'nope', on: 'junk' })).toEqual({})
    expect(validateLogSearch({ state: ['failed'], channel: 7, on: ['test'] })).toEqual({})
  })

  it('keeps a UUID announcement only', () => {
    expect(validateLogSearch({ announcement: CH })).toEqual({ announcement: CH })
    expect(validateLogSearch({ announcement: 'nope' })).toEqual({})
    expect(validateLogSearch({ announcement: [CH] })).toEqual({})
  })

  it('keeps a known on value only', () => {
    for (const on of ['opened', 'resolved', 'reopened', 'acknowledged', 'updated', 'maintenance', 'test']) {
      expect(validateLogSearch({ on })).toEqual({ on })
    }
    expect(validateLogSearch({ on: 'TEST' })).toEqual({})
    expect(validateLogSearch({ on: '' })).toEqual({})
  })
})

describe('state tones', () => {
  it('pending muted, delivered ok, failed warn, dead down, suppressed muted', () => {
    expect(
      (['pending', 'delivered', 'failed', 'dead', 'suppressed'] as const).map((s) => notificationTone(s)),
    ).toEqual(['muted', 'ok', 'warn', 'down', 'muted'])
  })
})

describe('notification log', () => {
  it('renders columns: channel name, on, state, attempts, last detail, incident link', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(LIST, () =>
        HttpResponse.json({
          items: [
            note({ state: 'failed', attempts: 3, last_detail: 'connection refused' }),
            note({ id: N2, channel_id: CH2, on: 'test', incident_id: undefined }),
            note({ id: N3, channel_id: '00000000-0000-0000-0000-0000000000ff' }),
          ],
        }),
      ),
    )
    await renderApp('/notifications')
    const link = await screen.findByRole('link', { name: 'Ops mail' })
    expect(link).toHaveAttribute('href', `/notifications/channels/${CH}`)
    expect(screen.getByRole('link', { name: 'Pager' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: '00000000' })).toBeInTheDocument() // unknown channel: short id
    expect(within(screen.getByRole('table')).getByText('failed')).toBeInTheDocument()
    expect(screen.getByText('connection refused')).toBeInTheDocument()
    const rows = screen.getAllByRole('row')
    expect(within(rows[1]).getByRole('link', { name: `Incident ${INC.slice(0, 8)}` })).toHaveAttribute('href', `/incidents/${INC}`)
    expect(within(rows[2]).queryByRole('link', { name: /^Incident/ })).not.toBeInTheDocument()
    expect(within(rows[2]).getByText('test')).toBeInTheDocument()
  })

  it('shows next attempt only for pending; "due now" when it is not in the future', async () => {
    vi.useFakeTimers({ toFake: ['Date'], now: new Date('2026-12-07T08:03:00Z') })
    try {
      mockIncidentSession(READ)
      server.use(
        http.get(LIST, () =>
          HttpResponse.json({
            items: [
              // at creation
              note({ state: 'pending', next_attempt_at: '2026-12-07T08:00:00Z' }),
              // future
              note({ id: N2, state: 'pending', next_attempt_at: '2026-12-07T08:05:00Z' }),
              // not pending
              note({ id: N3, state: 'delivered', next_attempt_at: '2026-12-07T08:05:00Z' }),
              // a retried one: old created_at, next attempt after it but already past
              note({ id: 'd'.repeat(32), state: 'pending', created_at: '2026-12-07T07:00:00Z', next_attempt_at: '2026-12-07T08:01:00Z' }),
            ],
          }),
        ),
      )
      await renderApp('/notifications')
      await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(5))
      const rows = screen.getAllByRole('row')
      const later = new Date('2026-12-07T08:05:00Z').toLocaleString()
      expect(within(rows[1]).getByText('due now')).toBeInTheDocument()
      expect(within(rows[2]).queryByText('due now')).not.toBeInTheDocument()
      expect(within(rows[2]).getByText(later)).toBeInTheDocument()
      expect(within(rows[3]).queryByText(later)).not.toBeInTheDocument()
      expect(within(rows[4]).getByText('due now')).toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it('says the log is the last 7 days, newest first, and no longer claims oldest first', async () => {
    mockIncidentSession(READ)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
    await renderApp('/notifications')
    expect(await screen.findByText('Last 7 days, newest first.')).toBeInTheDocument()
    expect(screen.queryByText(/oldest first|last page/i)).not.toBeInTheDocument()
  })

  it('requests order=newest on every page, with each cursor from the same order', async () => {
    mockIncidentSession(READ)
    const seen: URLSearchParams[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        const q = new URL(request.url).searchParams
        seen.push(q)
        return HttpResponse.json(q.has('cursor') ? { items: [note({ id: N2 })] } : { items: [note()], next_cursor: 'c1' })
      }),
    )
    await renderApp('/notifications')
    await userEvent.setup().click(await screen.findByRole('button', { name: /load more/i }))
    // A background refetch may add requests, so assert the invariants rather than an exact request count.
    await waitFor(() => expect(seen.some((q) => q.get('cursor') === 'c1')).toBe(true))
    const pairs = seen.map((q) => [q.get('order'), q.get('cursor')])
    expect(pairs.every(([order]) => order === 'newest')).toBe(true)
    expect(pairs[0]).toEqual(['newest', null])
    expect(pairs).toContainEqual(['newest', 'c1'])
  })

  it('keeps order and the filters in the query key, so a changed filter starts from the first page', () => {
    expect(logQuery({ on: 'test' }).queryKey).toEqual(['notifications', 'log', 'newest', null, null, 'test', null])
    expect(logQuery({}).queryKey).not.toEqual(logQuery({ on: 'test' }).queryKey)
  })

  it('links the incident by short id with an accessible label', async () => {
    mockIncidentSession(READ)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [note()] })))
    await renderApp('/notifications')
    const link = await screen.findByRole('link', { name: `Incident ${INC.slice(0, 8)}` })
    expect(link).toHaveTextContent(INC.slice(0, 8))
    expect(link).toHaveAttribute('href', `/incidents/${INC}`)
  })

  it('links an announcement notification by short id, and the announcement filter reaches the API', async () => {
    mockIncidentSession(READ)
    const seen: URLSearchParams[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        seen.push(new URL(request.url).searchParams)
        return HttpResponse.json({
          items: [note({ on: 'announcement', incident_id: undefined, announcement_id: CH2 })],
        })
      }),
    )
    await renderApp(`/notifications?announcement=${CH2}&on=announcement`)
    const link = await screen.findByRole('link', { name: `Announcement ${CH2.slice(0, 8)}` })
    expect(link).toHaveAttribute('href', `/announcements/${CH2}`)
    expect(link).toHaveTextContent(CH2.slice(0, 8))
    expect(screen.getByRole('link', { name: `Filtered by announcement ${CH2.slice(0, 8)}` })).toHaveAttribute('href', `/announcements/${CH2}`)
    expect(seen[0].get('announcement')).toBe(CH2)
    expect(screen.getByLabelText('On')).toHaveValue('announcement')
    expect(within(screen.getByLabelText('On')).getByRole('option', { name: 'announcement' })).toBeInTheDocument()
  })

  it('Clear announcement filter drops it from the URL and the next request', async () => {
    mockIncidentSession(READ)
    const seen: URLSearchParams[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        seen.push(new URL(request.url).searchParams)
        return HttpResponse.json({ items: [] })
      }),
    )
    const { router } = await renderApp(`/notifications?announcement=${CH2}&state=failed`)
    await waitFor(() => expect(seen.at(-1)?.get('announcement')).toBe(CH2))
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Clear announcement filter' }))
    await waitFor(() => expect(router.state.location.search).not.toHaveProperty('announcement'))
    expect(router.state.location.search).toMatchObject({ state: 'failed' })
    await waitFor(() => expect(seen.at(-1)?.has('announcement')).toBe(false))
    expect(screen.queryByRole('button', { name: 'Clear announcement filter' })).not.toBeInTheDocument()
  })

  it('makes the full last detail reachable without hover', async () => {
    mockIncidentSession(READ)
    const long = 'connection refused: '.repeat(10).trim()
    server.use(http.get(LIST, () => HttpResponse.json({ items: [note({ state: 'failed', last_detail: long })] })))
    await renderApp('/notifications')
    const summary = await screen.findByText('Show full detail')
    expect(summary.closest('details')).not.toBeNull()
    expect(within(summary.closest('details') as HTMLElement).getByText(long)).toBeInTheDocument()
  })

  it('keeps the channel filter visible before names load, showing the short id', async () => {
    mockIncidentSession(READ)
    let listed = false
    server.use(
      http.get('/api/v1/notification-channels', () => problem(500, 'internal', 'boom')),
      http.get(LIST, () => {
        listed = true
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp(`/notifications?channel=${CH}`)
    const select = await screen.findByLabelText('Channel')
    expect(select).toHaveValue(CH)
    expect(within(select).getByRole('option', { name: CH.slice(0, 8) })).toBeInTheDocument()
    // End only once this test's own list request has been answered, so it cannot land in the next test.
    await waitFor(() => expect(listed).toBe(true))
    expect(await screen.findByText('No notifications match these filters.')).toBeInTheDocument()
  })

  it('filters become query params, the URL drives them, and a junk `on` is dropped', async () => {
    mockIncidentSession(READ)
    const seen: URLSearchParams[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        seen.push(new URL(request.url).searchParams)
        return HttpResponse.json({ items: [] })
      }),
    )
    const { router } = await renderApp(`/notifications?state=failed&channel=${CH}&on=test`)
    await waitFor(() => expect(seen.length).toBeGreaterThan(0))
    expect(seen[0].get('state')).toBe('failed')
    expect(seen[0].get('channel')).toBe(CH)
    expect(seen[0].get('on')).toBe('test')
    expect(screen.getByLabelText('On')).toHaveValue('test')
    expect(await screen.findByText('No notifications match these filters.')).toBeInTheDocument()
    await userEvent.setup().selectOptions(screen.getByLabelText('State'), 'dead')
    await waitFor(() => expect(router.state.location.search).toMatchObject({ state: 'dead', channel: CH }))
    await waitFor(() => expect(seen.at(-1)?.get('state')).toBe('dead'))
    await userEvent.setup().selectOptions(screen.getByLabelText('On'), 'resolved')
    await waitFor(() => expect(seen.at(-1)?.get('on')).toBe('resolved'))
    expect(router.state.location.search).toMatchObject({ state: 'dead', channel: CH, on: 'resolved' })
    await userEvent.setup().selectOptions(screen.getByLabelText('On'), '')
    await waitFor(() => expect(seen.at(-1)?.has('on')).toBe(false))
  })

  it('never sends a junk `on` (or other junk params) from the URL', async () => {
    mockIncidentSession(READ)
    const seen: URLSearchParams[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        seen.push(new URL(request.url).searchParams)
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/notifications?foo=bar&state=bogus&on=junk')
    await waitFor(() => expect(seen.length).toBeGreaterThan(0))
    expect(seen[0].has('on')).toBe(false)
    expect([...seen[0].keys()].sort()).toEqual(['limit', 'order'])
    expect(screen.getByLabelText('On')).toHaveValue('')
  })

  it('polls every 10 seconds', () => {
    expect(logQuery({}).refetchInterval).toBe(10_000)
  })

  it('links to the channels page', async () => {
    mockIncidentSession(READ)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
    await renderApp('/notifications')
    expect(await screen.findByRole('link', { name: 'Manage channels' })).toHaveAttribute('href', '/notifications/channels')
  })

  it('the channels page links to the log', async () => {
    mockIncidentSession(READ)
    server.use(http.get('/api/v1/notification-channels', () => HttpResponse.json({ items: [] })))
    await renderApp('/notifications/channels')
    expect(await screen.findByRole('link', { name: 'View delivery log' })).toHaveAttribute('href', '/notifications')
  })
})

describe('retry', () => {
  it('is offered only for failed and dead', async () => {
    mockIncidentSession(WRITE)
    server.use(
      http.get(LIST, () =>
        HttpResponse.json({
          items: [
            note({ state: 'failed' }),
            note({ id: N2, state: 'dead', created_at: '2026-12-07T09:30:00Z' }),
            note({ id: N3, state: 'pending' }),
            note({ id: 'd'.repeat(32), state: 'delivered' }),
            note({ id: 'e'.repeat(32), state: 'suppressed' }),
          ],
        }),
      ),
    )
    await renderApp('/notifications')
    await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(6))
    const retries = screen.getAllByRole('button', { name: /^Retry notification for / })
    expect(retries).toHaveLength(2)
    // Each button names its own row, so a screen reader can tell them apart.
    expect(new Set(retries.map((b) => b.getAttribute('aria-label'))).size).toBe(2)
    expect(screen.getByRole('columnheader', { name: 'Actions' })).toBeInTheDocument()
  })

  it('is hidden without notifications:write', async () => {
    mockIncidentSession(READ)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [note({ state: 'failed' })] })))
    await renderApp('/notifications')
    await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(2))
    expect(screen.queryByRole('button', { name: /^Retry notification for / })).not.toBeInTheDocument()
  })

  it('POSTs the retry and refreshes the log', async () => {
    mockIncidentSession(WRITE)
    let retried = false
    server.use(
      http.get(LIST, () => HttpResponse.json({ items: [note({ state: retried ? 'pending' : 'failed' })] })),
      http.post(`${LIST}/${N1}/retry`, () => {
        retried = true
        return HttpResponse.json(note({ state: 'pending' }))
      }),
    )
    await renderApp('/notifications')
    await userEvent.setup().click(await screen.findByRole('button', { name: /^Retry notification for / }))
    // In the table: the State filter has a "pending" option too, which would match at once, before the refetch lands.
    expect(await within(screen.getByRole('table')).findByText('pending')).toBeInTheDocument()
    expect(retried).toBe(true)
    expect(screen.queryByRole('button', { name: /^Retry notification for / })).not.toBeInTheDocument()
  })

  it('a 409 shows its reason calmly and refreshes', async () => {
    mockIncidentSession(WRITE)
    server.use(
      http.get(LIST, () => HttpResponse.json({ items: [note({ state: 'failed' })] })),
      http.post(`${LIST}/${N1}/retry`, () =>
        problem(409, 'notification-not-failed', 'Notification not failed', { detail: 'Only failed or dead notifications can be retried' }),
      ),
    )
    await renderApp('/notifications')
    await userEvent.setup().click(await screen.findByRole('button', { name: /^Retry notification for / }))
    expect(await screen.findByText('Only failed or dead notifications can be retried')).toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('That isn’t possible right now')
  })
})
