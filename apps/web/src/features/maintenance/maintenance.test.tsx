import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { detail, event, incident, INC, IREAD, IWRITE, M1, M2, mockIncidentSession, mockMonitorNames } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'

// A fixed clock keeps the future/past rules deterministic; only Date is faked so timers keep working.
const NOW = new Date('2026-12-06T12:00:00Z')

const W2 = '00000000-0000-0000-0000-0000000000c2'
const W3 = '00000000-0000-0000-0000-0000000000c3'
const W4 = '00000000-0000-0000-0000-0000000000c4'
const win = (over: object = {}) =>
  incident({
    kind: 'maintenance',
    lifecycle: 'open',
    title: 'DB upgrade',
    impact: null,
    progress: null,
    phase: 'scheduled',
    window: { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z' },
    ...over,
  })
const winDetail = (over: object = {}, message = 'Read-only for an hour') =>
  detail(
    { kind: 'maintenance', title: 'DB upgrade', phase: 'scheduled', message, window: { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z' }, ...over },
    [event('scheduled', { title: 'DB upgrade', message, starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z', monitors: [M1] })],
  )

let listUrls: URL[]
let detailGets = 0
function mockList(items: object[]) {
  listUrls = []
  detailGets = 0
  server.use(
    http.get('/api/v1/incidents', ({ request }) => {
      listUrls.push(new URL(request.url))
      return HttpResponse.json({ items })
    }),
    http.get('/api/v1/incidents/:id', ({ params }) => {
      detailGets++
      return HttpResponse.json(winDetail({ id: params.id }))
    }),
  )
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  mockMonitorNames()
  vi.useFakeTimers({ toFake: ['Date'], now: NOW })
})
afterEach(() => vi.useRealTimers())

const setup = () => userEvent.setup({ advanceTimers: vi.advanceTimersByTime })

describe('maintenance list', () => {
  it('lists maintenance windows from every state with phase, window and monitors', async () => {
    mockIncidentSession(IREAD)
    mockList([
      win({ monitors: [M1, M2] }),
      win({ id: W2, title: 'Old work', phase: 'completed' }),
      win({ id: W3, title: 'Called off', phase: 'cancelled' }),
    ])
    await renderApp('/maintenance')
    expect(await screen.findByText('DB upgrade')).toBeInTheDocument()
    expect(listUrls[0].searchParams.get('kind')).toBe('maintenance')
    expect(listUrls[0].searchParams.get('state')).toBe('all')
    expect(listUrls[0].searchParams.get('order')).toBe('newest')
    for (const h of ['Phase', 'Title', 'Window', 'Monitors', 'Message']) {
      expect(screen.getByRole('columnheader', { name: h })).toBeInTheDocument()
    }
    expect(detailGets).toBe(0) // the list makes no per-row detail requests
    const table = screen.getByRole('table')
    expect(within(table).getByText('scheduled')).toBeInTheDocument()
    expect(within(table).getByText('completed')).toBeInTheDocument()
    expect(within(table).getByText('cancelled')).toBeInTheDocument()
    expect(within(table).getByText(/checkout-api, search-api/)).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'DB upgrade' })).toHaveAttribute('href', `/incidents/${INC}`)
    // The window is shown with the UTC instant in a tooltip.
    expect(table.querySelector('time[title="2026-12-08T01:00:00Z (UTC)"]')).not.toBeNull()
  })

  it('shows each window\'s message from the list item, with no detail requests, and no oldest-first note', async () => {
    mockIncidentSession(IREAD)
    mockList([win({ message: 'Read-only for an hour' }), win({ id: W2, title: 'Quiet one' })])
    await renderApp('/maintenance')
    expect(await screen.findByText('Read-only for an hour')).toBeInTheDocument()
    const row = screen.getByRole('link', { name: 'Quiet one' }).closest('tr')!
    expect(within(row).getByText('—', { selector: 'span' })).toBeInTheDocument()
    expect(detailGets).toBe(0)
    expect(screen.queryByText(/oldest first/i)).not.toBeInTheDocument()
  })

  it('read-only sessions get the list without any actions', async () => {
    mockIncidentSession(IREAD)
    mockList([win()])
    await renderApp('/maintenance')
    await screen.findByText('DB upgrade')
    expect(screen.queryByRole('button', { name: 'Schedule maintenance' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Edit / })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Cancel / })).not.toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Maintenance' })).toHaveAttribute('href', '/maintenance')
  })

  it('offers edit and cancel only while scheduled or in progress', async () => {
    mockIncidentSession(IWRITE)
    mockList([
      win({ title: 'Soon' }),
      win({ id: W2, title: 'Now', phase: 'in_progress' }),
      win({ id: W3, title: 'Done', phase: 'completed' }),
      win({ id: W4, title: 'Off', phase: 'cancelled' }),
    ])
    await renderApp('/maintenance')
    await screen.findByText('Soon')
    const names = (verb: string) => screen.queryAllByRole('button', { name: new RegExp(`^${verb} `) }).map((b) => b.getAttribute('aria-label'))
    // Edit appears once the monitor list has loaded (the form needs it), which can be after the windows render.
    await waitFor(() => expect(names('Edit')).toEqual(['Edit Soon', 'Edit Now']))
    expect(names('Cancel')).toEqual(['Cancel Soon', 'Cancel Now'])
  })
})

describe('schedule', () => {
  async function openForm() {
    mockIncidentSession(IWRITE)
    mockList([])
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Schedule maintenance' }))
    return { user, dialog: await screen.findByRole('dialog') }
  }

  async function fill(user: ReturnType<typeof setup>, dialog: HTMLElement, starts: string, ends: string) {
    await user.type(within(dialog).getByLabelText('Title'), 'DB upgrade')
    await user.click(await within(dialog).findByRole('checkbox', { name: 'checkout-api' }))
    await setTimes(user, dialog, starts, ends)
  }
  async function setTimes(user: ReturnType<typeof setup>, dialog: HTMLElement, starts: string, ends: string) {
    for (const [label, value] of [['Starts', starts], ['Ends', ends]]) {
      const input = within(dialog).getByLabelText(label)
      await user.clear(input)
      await user.type(input, value)
    }
  }

  it('validates before posting', async () => {
    const { user, dialog } = await openForm()
    let posted = false
    server.use(http.post('/api/v1/maintenance', () => ((posted = true), HttpResponse.json(winDetail()))))
    await user.click(within(dialog).getByRole('button', { name: 'Schedule' }))
    expect(await within(dialog).findByText(/title is required/i)).toBeInTheDocument()
    expect(within(dialog).getByText(/at least one monitor/i)).toBeInTheDocument()
    expect(posted).toBe(false)
  })

  it('posts RFC 3339 UTC instants and omits an empty message', async () => {
    const { user, dialog } = await openForm()
    let body: Record<string, unknown> | undefined
    server.use(
      http.post('/api/v1/maintenance', async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>
        return HttpResponse.json(winDetail(), { status: 201 })
      }),
      http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(winDetail())),
    )
    await fill(user, dialog, '2026-12-08T09:00', '2026-12-08T10:30')
    await user.click(within(dialog).getByRole('button', { name: 'Schedule' }))
    await waitFor(() => expect(body).toBeDefined())
    const utc = (local: string) => new Date(local).toISOString().replace('.000Z', 'Z') // the runtime zone's reading of the input
    expect(body).toEqual({
      title: 'DB upgrade',
      monitors: [M1],
      starts_at: utc('2026-12-08T09:00'),
      ends_at: utc('2026-12-08T10:30'),
    })
    expect(body!.starts_at).toMatch(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/)
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('rejects an end before the start, beyond 30 days or in the past', async () => {
    const { user, dialog } = await openForm()
    let posted = false
    server.use(http.post('/api/v1/maintenance', () => ((posted = true), HttpResponse.json(winDetail()))))
    const submit = () => user.click(within(dialog).getByRole('button', { name: 'Schedule' }))

    await fill(user, dialog, '2026-12-08T10:00', '2026-12-08T09:00')
    await submit()
    expect(await within(dialog).findByText(/after the start/i)).toBeInTheDocument()

    await setTimes(user, dialog, '2026-12-08T10:00', '2027-02-01T09:00')
    await submit()
    expect(await within(dialog).findByText(/at most 30 days/i)).toBeInTheDocument()

    await setTimes(user, dialog, '2026-12-01T09:00', '2026-12-01T10:00')
    await submit()
    expect(await within(dialog).findByText(/in the future/i)).toBeInTheDocument()
    expect(posted).toBe(false)
  })

  it('limits the message to 1500 characters', async () => {
    const { user, dialog } = await openForm()
    await fill(user, dialog, '2026-12-08T09:00', '2026-12-08T10:00')
    const box = within(dialog).getByLabelText('Message (optional)')
    // Typing 1501 characters one by one is slow; paste is a single event.
    await user.click(box)
    await user.paste('x'.repeat(1501))
    await user.click(within(dialog).getByRole('button', { name: 'Schedule' }))
    expect(await within(dialog).findByText(/at most 1500/i)).toBeInTheDocument()
  })

  it('maps a 422 onto the named field', async () => {
    const { user, dialog } = await openForm()
    server.use(
      http.post('/api/v1/maintenance', () =>
        problem(422, 'validation-failed', 'Invalid', { errors: [{ path: 'title', message: 'contains control characters' }] }),
      ),
    )
    await fill(user, dialog, '2026-12-08T09:00', '2026-12-08T10:00')
    await user.click(within(dialog).getByRole('button', { name: 'Schedule' }))
    expect(await within(dialog).findByText('contains control characters')).toBeInTheDocument()
  })
})

describe('reschedule', () => {
  it('prefills from the window, sends every field with PUT, and keeps the instants', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    let body: Record<string, unknown> | undefined
    server.use(
      http.put(`/api/v1/maintenance/${INC}`, async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>
        return HttpResponse.json(winDetail())
      }),
    )
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Edit DB upgrade' }))
    const dialog = await screen.findByRole('dialog')
    expect(await within(dialog).findByDisplayValue('Read-only for an hour')).toBeInTheDocument()
    expect(within(dialog).getByLabelText('Title')).toHaveValue('DB upgrade')
    const p = (n: number) => String(n).padStart(2, '0')
    const d = new Date('2026-12-08T01:00:00Z')
    expect(within(dialog).getByLabelText('Starts')).toHaveValue(
      `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}`,
    )
    expect(within(dialog).getByRole('checkbox', { name: 'checkout-api' })).toBeChecked()
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(body).toBeDefined())
    expect(body).toEqual({
      title: 'DB upgrade',
      monitors: [M1],
      starts_at: '2026-12-08T01:00:00Z',
      ends_at: '2026-12-08T02:00:00Z',
      message: 'Read-only for an hour',
    })
  })

  it('an untouched start and end keep the API instants exactly (seconds, fractions); a touched one is the new minute', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    const window = { starts_at: '2026-12-08T01:00:30Z', ends_at: '2026-12-08T02:00:00.250Z' }
    server.use(http.get(`/api/v1/incidents/${INC}`, () => HttpResponse.json(winDetail({ window }))))
    const bodies: Record<string, unknown>[] = []
    server.use(
      http.put(`/api/v1/maintenance/${INC}`, async ({ request }) => {
        bodies.push((await request.json()) as Record<string, unknown>)
        return HttpResponse.json(winDetail({ window }))
      }),
    )
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Edit DB upgrade' }))
    let dialog = await screen.findByRole('dialog')
    await within(dialog).findByDisplayValue('Read-only for an hour')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(bodies.length).toBe(1))
    expect(bodies[0]).toMatchObject(window)
    await user.click(await screen.findByRole('button', { name: 'Edit DB upgrade' }))
    dialog = await screen.findByRole('dialog')
    await within(dialog).findByDisplayValue('Read-only for an hour')
    fireEvent.change(within(dialog).getByLabelText('Ends'), { target: { value: '2026-12-08T05:00' } })
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(bodies.length).toBe(2))
    expect(bodies[1].starts_at).toBe(window.starts_at)
    expect(bodies[1].ends_at).toBe(new Date('2026-12-08T05:00').toISOString().replace(/\.\d{3}Z$/, 'Z'))
  })

  it('a reschedule that cleared the message prefills empty and sends no message', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    const times = { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z', monitors: [M1] }
    server.use(
      http.get(`/api/v1/incidents/${INC}`, () =>
        HttpResponse.json(
          detail({ kind: 'maintenance', title: 'DB upgrade', phase: 'scheduled', window: times }, [
            event('scheduled', { title: 'DB upgrade', message: 'Old text', ...times }),
            event('scheduled', { title: 'DB upgrade', ...times }), // the latest one has no message
          ]),
        ),
      ),
    )
    let body: Record<string, unknown> | undefined
    server.use(
      http.put(`/api/v1/maintenance/${INC}`, async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>
        return HttpResponse.json(winDetail())
      }),
    )
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Edit DB upgrade' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByLabelText('Title')
    expect(within(dialog).getByLabelText('Message (optional)')).toHaveValue('')
    expect(screen.queryByDisplayValue('Old text')).not.toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(body).toBeDefined())
    expect(body).not.toHaveProperty('message')
  })

  it('prefills the message the API reports on the detail, not one derived from the events', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    const times = { starts_at: '2026-12-08T01:00:00Z', ends_at: '2026-12-08T02:00:00Z', monitors: [M1] }
    server.use(
      http.get(`/api/v1/incidents/${INC}`, () =>
        HttpResponse.json(
          detail({ kind: 'maintenance', title: 'DB upgrade', phase: 'scheduled', window: times, message: 'From the API' }, [
            event('scheduled', { title: 'DB upgrade', ...times }),
          ]),
        ),
      ),
    )
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Edit DB upgrade' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByLabelText('Title')
    expect(within(dialog).getByLabelText('Message (optional)')).toHaveValue('From the API')
  })

  it('prefills every field from the fresh detail, not the list row', async () => {
    mockIncidentSession(IWRITE)
    mockList([win({ title: 'Stale title', monitors: [M2] })])
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Edit Stale title' }))
    const dialog = await screen.findByRole('dialog')
    // The detail (DB upgrade, monitors [M1]) is what the API holds now.
    expect(await within(dialog).findByDisplayValue('DB upgrade')).toBeInTheDocument()
    expect(within(dialog).getByRole('checkbox', { name: 'checkout-api' })).toBeChecked()
    expect(within(dialog).getByRole('checkbox', { name: 'search-api' })).not.toBeChecked()
  })

  it('a 409 maintenance-ended explains itself and refreshes the list', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    server.use(
      http.put(`/api/v1/maintenance/${INC}`, () => problem(409, 'maintenance-ended', 'Conflict', { detail: 'window ended' })),
    )
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Edit DB upgrade' }))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByDisplayValue('Read-only for an hour')
    const before = listUrls.length
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    expect(await within(dialog).findByText(/already ended or was cancelled/i)).toBeInTheDocument()
    await waitFor(() => expect(listUrls.length).toBeGreaterThan(before))
  })
})

describe('cancel', () => {
  it('Cancel is offered even when the monitor list cannot load (only Edit needs it)', async () => {
    mockIncidentSession(['incidents:read', 'incidents:write'])
    mockList([win()])
    server.use(http.get('/api/v1/monitors', () => problem(403, 'forbidden', 'Forbidden', { detail: 'needs monitors:read' })))
    await renderApp('/maintenance')
    expect(await screen.findByRole('button', { name: 'Cancel DB upgrade' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit DB upgrade' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Schedule maintenance' })).not.toBeInTheDocument()
  })

  it('asks for confirmation, then posts the cancel', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    let cancelled = false
    server.use(
      http.post(`/api/v1/maintenance/${INC}/cancel`, () => {
        cancelled = true
        return HttpResponse.json(winDetail({ phase: 'cancelled' }))
      }),
    )
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Cancel DB upgrade' }))
    const dialog = await screen.findByRole('dialog')
    expect(cancelled).toBe(false)
    await user.click(within(dialog).getByRole('button', { name: 'Cancel window' }))
    await waitFor(() => expect(cancelled).toBe(true))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('declining the confirm does nothing', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    let cancelled = false
    server.use(http.post(`/api/v1/maintenance/${INC}/cancel`, () => ((cancelled = true), HttpResponse.json(winDetail()))))
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Cancel DB upgrade' }))
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(cancelled).toBe(false)
  })

  it('a 409 maintenance-ended shows a clear message and refetches', async () => {
    mockIncidentSession(IWRITE)
    mockList([win()])
    server.use(http.post(`/api/v1/maintenance/${INC}/cancel`, () => problem(409, 'maintenance-ended', 'Conflict')))
    await renderApp('/maintenance')
    const user = setup()
    await user.click(await screen.findByRole('button', { name: 'Cancel DB upgrade' }))
    const before = listUrls.length
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel window' }))
    expect(await screen.findByText(/already ended or was cancelled/i)).toBeInTheDocument()
    await waitFor(() => expect(listUrls.length).toBeGreaterThan(before))
  })
})
