import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { M1, M2, mockIncidentSession, mockMonitorNames, NODE } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'

const CH = '00000000-0000-0000-0000-0000000000e1'
const CH2 = '00000000-0000-0000-0000-0000000000e2'
const NREAD = ['notifications:read', 'monitors:read']
const NWRITE = ['notifications:read', 'notifications:write', 'monitors:read']
const LIST = '/api/v1/notification-channels'
const ONE = `/api/v1/notification-channels/${CH}`

const channel = (over: object = {}) => ({
  id: CH,
  name: 'Ops webhook',
  enabled: true,
  events: ['opened', 'resolved'],
  monitors: 'all',
  target: { type: 'webhook', url: 'https://hooks.example.com/in/abc', secret_ref: 'ops_signing' },
  deliverable_by: [NODE],
  etag: '00000000-0000-0000-0000-0000000000f1',
  created_at: '2026-12-07T08:00:00Z',
  updated_at: '2026-12-07T09:00:00Z',
  ...over,
})

function mockNodes() {
  server.use(
    http.get('/api/v1/nodes', () =>
      HttpResponse.json({ items: [{ id: NODE, name: 'node-alpha' }], next_cursor: null }),
    ),
  )
}

beforeEach(() => {
  // jsdom lacks pointer capture, which sonner's toast calls when a toast is clicked.
  Element.prototype.setPointerCapture ??= () => {}
  Element.prototype.releasePointerCapture ??= () => {}
  resetApiForTests()
  sessionStore.set(null)
  mockMonitorNames()
})

describe('channel list', () => {
  it('shows name, target summary, enabled, events, monitors, deliverable nodes and updated', async () => {
    mockIncidentSession(NREAD.concat('nodes:read'))
    mockNodes()
    server.use(
      http.get(LIST, () =>
        HttpResponse.json({
          items: [
            channel(),
            channel({
              id: CH2,
              name: 'Pager mail',
              enabled: false,
              events: ['opened'],
              monitors: [M1, M2],
              target: { type: 'email', to: ['a@example.com', 'b@example.com'] },
              deliverable_by: [],
            }),
          ],
        }),
      ),
    )
    await renderApp('/notifications/channels')
    expect(await screen.findByRole('link', { name: 'Ops webhook' })).toHaveAttribute('href', `/notifications/channels/${CH}`)
    for (const h of ['Name', 'Target', 'Status', 'Events', 'Monitors', 'Deliverable by', 'Updated']) {
      expect(screen.getByRole('columnheader', { name: h })).toBeInTheDocument()
    }
    const table = screen.getByRole('table')
    expect(within(table).getByText(/hooks\.example\.com \(signed with ops_signing\)/)).toBeInTheDocument()
    expect(within(table).getByText('2 recipients')).toBeInTheDocument()
    expect(within(table).getByText('All monitors')).toBeInTheDocument()
    expect(within(table).getByText('2 monitors')).toBeInTheDocument()
    expect(await within(table).findByText('node-alpha')).toBeInTheDocument()
    expect(within(table).getByText('No node')).toBeInTheDocument()
    expect(within(table).getByText('enabled')).toBeInTheDocument()
    expect(within(table).getByText('disabled')).toBeInTheDocument()
    // Read-only sessions get no write actions.
    expect(screen.queryByRole('button', { name: 'New channel' })).not.toBeInTheDocument()
  })

  it('a writer sees New channel', async () => {
    mockIncidentSession(NWRITE)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
    await renderApp('/notifications/channels')
    expect(await screen.findByRole('button', { name: 'New channel' })).toBeInTheDocument()
  })
})

async function openNew() {
  mockIncidentSession(NWRITE)
  server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
  await renderApp('/notifications/channels')
  const user = userEvent.setup()
  await user.click(await screen.findByRole('button', { name: 'New channel' }))
  await screen.findByRole('dialog')
  return user
}

const submit = (user: ReturnType<typeof userEvent.setup>) => user.click(screen.getByRole('button', { name: 'Create channel' }))

describe('channel form', () => {
  it('creates a webhook channel with the default events and all monitors', async () => {
    let body: unknown
    let key: string | null = null
    server.use(
      http.post(LIST, async ({ request }) => {
        body = await request.json()
        key = request.headers.get('Idempotency-Key')
        return HttpResponse.json(channel(), { status: 201 })
      }),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'Ops webhook')
    await user.type(screen.getByLabelText('URL'), 'https://hooks.example.com/in/abc')
    await user.type(screen.getByLabelText(/Signing secret name/), 'ops_signing')
    await submit(user)
    await waitFor(() => expect(body).toBeDefined())
    expect(body).toEqual({
      name: 'Ops webhook',
      enabled: true,
      events: ['opened', 'resolved', 'reopened', 'maintenance'],
      monitors: 'all',
      target: { type: 'webhook', url: 'https://hooks.example.com/in/abc', secret_ref: 'ops_signing' },
    })
    expect(key).toBeTruthy()
  })

  it('omits an empty signing secret name', async () => {
    let body: { target?: object } = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(channel(), { status: 201 })
      }),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'W')
    await user.type(screen.getByLabelText('URL'), 'http://example.com/hook')
    await submit(user)
    await waitFor(() => expect(body.target).toEqual({ type: 'webhook', url: 'http://example.com/hook' }))
  })

  it('validates the webhook URL: scheme, credentials, length', async () => {
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'W')
    const url = screen.getByLabelText('URL')
    await user.type(url, 'ftp://example.com/x')
    await submit(user)
    expect(await screen.findByText('The URL must start with http:// or https://')).toBeInTheDocument()
    await user.clear(url)
    await user.type(url, 'https://user:pw@example.com/x')
    await submit(user)
    expect(await screen.findByText('The URL must not contain a username or password')).toBeInTheDocument()
    await user.clear(url)
    await user.click(url)
    await user.paste(`https://example.com/${'a'.repeat(2000)}`)
    await submit(user)
    expect(await screen.findByText('At most 2000 characters')).toBeInTheDocument()
  })

  it('validates the secret name pattern', async () => {
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'W')
    await user.type(screen.getByLabelText('URL'), 'https://example.com/x')
    await user.type(screen.getByLabelText(/Signing secret name/), 'Bad Name!')
    await submit(user)
    expect(
      await screen.findByText('Lowercase letters, digits, - and _; start with a letter or digit; at most 64 characters'),
    ).toBeInTheDocument()
  })

  it.each([
    'https://hooks.slack.com/services/T000/B000/XXXX',
    'https://discord.com/api/webhooks/123/abc',
    'https://discordapp.com/api/webhooks/123/abc',
  ])('warns that a Slack or Discord webhook URL (%s) is a secret, without blocking', async (url) => {
    const user = await openNew()
    await user.type(screen.getByLabelText('URL'), url)
    expect(await screen.findByRole('status')).toHaveTextContent(/is a secret/)
    expect(screen.getByRole('status')).toHaveTextContent(/Slack or Discord type/)
  })

  it('does not warn for an ordinary webhook URL', async () => {
    const user = await openNew()
    await user.type(screen.getByLabelText('URL'), 'https://hooks.example.com/in/abc')
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
  })

  it('slack and discord ask only for the NAME of a secret, never a URL or signing secret', async () => {
    let body: { target?: object } = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(channel(), { status: 201 })
      }),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'S')
    for (const kind of ['Slack', 'Discord']) {
      await user.click(screen.getByRole('radio', { name: kind }))
      expect(screen.queryByLabelText('URL')).not.toBeInTheDocument()
      expect(screen.queryByLabelText(/Signing secret/)).not.toBeInTheDocument()
      expect(screen.getByLabelText('Webhook URL secret name')).toBeInTheDocument()
      // Help text says where the secret lives and that its value is never entered here.
      expect(screen.getByText(/notifications\.secrets/)).toBeInTheDocument()
      expect(screen.getByText(/never entered here/)).toBeInTheDocument()
    }
    await submit(user)
    expect(await screen.findByText('A secret name is required')).toBeInTheDocument()
    await user.type(screen.getByLabelText('Webhook URL secret name'), 'team_discord')
    await submit(user)
    await waitFor(() => expect(body.target).toEqual({ type: 'discord', url_ref: 'team_discord' }))
  })

  it('email recipients: at least 1, at most 10, distinct, valid addresses', async () => {
    let body: { target?: object } = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(channel(), { status: 201 })
      }),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'Mail')
    await user.click(screen.getByRole('radio', { name: 'Email' }))
    const to = screen.getByLabelText('Recipients')
    await submit(user)
    expect(await screen.findByText('Add at least one recipient')).toBeInTheDocument()
    await user.type(to, 'nope')
    await submit(user)
    expect(await screen.findByText(/not an email address/)).toBeInTheDocument()
    await user.clear(to)
    await user.type(to, 'a@example.com, A@example.com')
    await submit(user)
    expect(await screen.findByText('Recipients must be distinct')).toBeInTheDocument()
    await user.clear(to)
    await user.click(to)
    await user.paste(Array.from({ length: 11 }, (_, i) => `u${i}@example.com`).join('\n'))
    await submit(user)
    expect(await screen.findByText('At most 10 recipients')).toBeInTheDocument()
    await user.clear(to)
    await user.click(to)
    await user.paste('a@example.com\nb@example.com, c@example.com')
    await submit(user)
    await waitFor(() =>
      expect(body.target).toEqual({ type: 'email', to: ['a@example.com', 'b@example.com', 'c@example.com'] }),
    )
  })

  it('selected monitors need at least one; picked ids are sent; events need at least one', async () => {
    let body: { monitors?: unknown; events?: unknown } = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(channel(), { status: 201 })
      }),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'W')
    await user.type(screen.getByLabelText('URL'), 'https://example.com/x')
    await user.click(screen.getByRole('radio', { name: 'Selected monitors' }))
    await submit(user)
    expect(await screen.findByText('Pick at least one monitor, or choose all monitors')).toBeInTheDocument()
    await user.click(await screen.findByRole('checkbox', { name: 'search-api' }))
    for (const e of ['opened', 'resolved', 'reopened', 'maintenance']) {
      await user.click(screen.getByRole('checkbox', { name: e }))
    }
    await submit(user)
    expect(await screen.findByText('Pick at least one event')).toBeInTheDocument()
    await user.click(screen.getByRole('checkbox', { name: 'acknowledged' }))
    await submit(user)
    await waitFor(() => expect(body.monitors).toEqual([M2]))
    expect(body.events).toEqual(['acknowledged'])
  })

  it('lists the announcement event with its help text, and sends it when picked', async () => {
    let body: { events?: unknown } = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(channel(), { status: 201 })
      }),
    )
    const user = await openNew()
    const box = screen.getByRole('checkbox', { name: 'announcement' })
    expect(box).not.toBeChecked()
    expect(box).toHaveAccessibleDescription(
      "Sent once, when an announcement with Notify on is published. A channel's monitor selection doesn't apply to announcements.",
    )
    await user.type(screen.getByLabelText('Name'), 'W')
    await user.type(screen.getByLabelText('URL'), 'https://example.com/x')
    await user.click(box)
    await submit(user)
    await waitFor(() => expect(body.events).toEqual(['opened', 'resolved', 'reopened', 'maintenance', 'announcement']))
  })

  it('maps a 422 onto the fields', async () => {
    server.use(
      http.post(LIST, () =>
        problem(422, 'validation-failed', 'Validation failed', { errors: [{ path: 'target.url', message: 'host not allowed' }] }),
      ),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'W')
    await user.type(screen.getByLabelText('URL'), 'https://example.com/x')
    await submit(user)
    expect(await screen.findByText('host not allowed')).toBeInTheDocument()
  })

  it('a disabled channel can be created (enabled toggle)', async () => {
    let body: { enabled?: boolean } = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(channel({ enabled: false }), { status: 201 })
      }),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Name'), 'W')
    await user.type(screen.getByLabelText('URL'), 'https://example.com/x')
    await user.click(screen.getByRole('checkbox', { name: 'Enabled' }))
    await submit(user)
    await waitFor(() => expect(body.enabled).toBe(false))
  })
})

describe('channel detail', () => {
  function mockOne(c = channel()) {
    server.use(http.get(ONE, () => HttpResponse.json(c)))
  }

  it('shows the configuration with node names, and no warning when a node can deliver', async () => {
    mockIncidentSession(NREAD.concat('nodes:read'))
    mockNodes()
    mockOne()
    await renderApp(`/notifications/channels/${CH}`)
    expect(await screen.findByRole('heading', { name: 'Ops webhook' })).toBeInTheDocument()
    expect(screen.getByText('https://hooks.example.com/in/abc')).toBeInTheDocument()
    expect(screen.getByText('ops_signing')).toBeInTheDocument()
    expect(await screen.findByText('node-alpha')).toBeInTheDocument()
    expect(screen.queryByText(/No node can deliver/)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Send test' })).not.toBeInTheDocument()
  })

  it('warns, naming the secret, when no node can deliver', async () => {
    mockIncidentSession(NREAD)
    mockOne(channel({ deliverable_by: [], target: { type: 'slack', url_ref: 'team_slack' } }))
    await renderApp(`/notifications/channels/${CH}`)
    expect(
      await screen.findByText(
        'No node can deliver this channel yet: set the secret named team_slack on the nodes that should deliver it.',
      ),
    ).toBeInTheDocument()
  })

  it('warns honestly about SMTP for an email channel nobody can deliver', async () => {
    mockIncidentSession(NREAD)
    mockOne(channel({ deliverable_by: [], target: { type: 'email', to: ['a@example.com'] } }))
    await renderApp(`/notifications/channels/${CH}`)
    expect(await screen.findByText(/no node has SMTP configured/)).toBeInTheDocument()
  })

  it('resolves unknown nodes to short ids', async () => {
    mockIncidentSession(NREAD)
    mockOne(channel({ deliverable_by: ['abcdef12-0000-0000-0000-000000000000'] }))
    await renderApp(`/notifications/channels/${CH}`)
    expect(await screen.findByText('abcdef12')).toBeInTheDocument()
  })

  it('a channel the node does not know says it may be deleted or still replicating, as a status', async () => {
    mockIncidentSession(NREAD)
    server.use(http.get(ONE, () => problem(404, 'not-found', 'Not found')))
    await renderApp(`/notifications/channels/${CH}`)
    const note = await screen.findByRole('status', {}, { timeout: 6000 })
    expect(note).toHaveTextContent(/may have been deleted/)
    expect(note).toHaveTextContent(/still be replicating/)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  }, 10_000)

  it('retries a 404 (replication lag) and then shows the channel', async () => {
    mockIncidentSession(NREAD)
    let gets = 0
    server.use(
      http.get(ONE, () => (++gets === 1 ? problem(404, 'not-found', 'Not found') : HttpResponse.json(channel()))),
    )
    await renderApp(`/notifications/channels/${CH}`)
    expect(await screen.findByRole('heading', { name: 'Ops webhook' }, { timeout: 4000 })).toBeInTheDocument()
    expect(gets).toBe(2)
  })

  it('Edit sends PUT with If-Match: the etag, and prefills the form', async () => {
    mockIncidentSession(NWRITE)
    mockOne()
    let ifMatch: string | null = null
    let body: { name?: string } = {}
    server.use(
      http.put(ONE, async ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        body = (await request.json()) as typeof body
        return HttpResponse.json(channel({ name: 'Renamed', etag: '00000000-0000-0000-0000-0000000000f2' }))
      }),
    )
    await renderApp(`/notifications/channels/${CH}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    const name = await screen.findByLabelText('Name')
    expect(name).toHaveValue('Ops webhook')
    expect(screen.getByLabelText('URL')).toHaveValue('https://hooks.example.com/in/abc')
    expect(screen.getByLabelText(/Signing secret name/)).toHaveValue('ops_signing')
    await user.clear(name)
    await user.type(name, 'Renamed')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(ifMatch).toBe('00000000-0000-0000-0000-0000000000f1'))
    expect(body).toMatchObject({ name: 'Renamed', monitors: 'all', events: ['opened', 'resolved'] })
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('a 412 on PUT shows the stale banner with Reload and never overwrites', async () => {
    mockIncidentSession(NWRITE)
    let gets = 0
    let puts = 0
    server.use(
      http.get(ONE, () => HttpResponse.json(channel({ name: ++gets > 1 ? 'Theirs' : 'Ops webhook' }))),
      http.put(ONE, () => {
        puts++
        return problem(412, 'precondition-failed', 'Precondition failed')
      }),
    )
    await renderApp(`/notifications/channels/${CH}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    await user.type(await screen.findByLabelText('Name'), ' x')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(await screen.findByText('This channel changed elsewhere')).toBeInTheDocument()
    expect(puts).toBe(1)
    await user.click(screen.getByRole('button', { name: 'Reload' }))
    expect(await screen.findByRole('heading', { name: 'Theirs' })).toBeInTheDocument()
    expect(screen.queryByText('This channel changed elsewhere')).not.toBeInTheDocument()
    expect(puts).toBe(1)
  })

  it('Delete confirms, then sends DELETE with If-Match and goes back to the list', async () => {
    mockIncidentSession(NWRITE)
    mockOne()
    let ifMatch: string | null = null
    server.use(
      http.delete(ONE, ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return new HttpResponse(null, { status: 204 })
      }),
      http.get(LIST, () => HttpResponse.json({ items: [] })),
    )
    const { router } = await renderApp(`/notifications/channels/${CH}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    await user.click(await screen.findByRole('button', { name: 'Delete channel' }))
    await waitFor(() => expect(ifMatch).toBe('00000000-0000-0000-0000-0000000000f1'))
    await waitFor(() => expect(router.state.location.pathname).toBe('/notifications/channels'))
  })

  it('a 412 on DELETE shows the stale banner and stays', async () => {
    mockIncidentSession(NWRITE)
    mockOne()
    server.use(http.delete(ONE, () => problem(412, 'precondition-failed', 'Precondition failed')))
    const { router } = await renderApp(`/notifications/channels/${CH}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    await user.click(await screen.findByRole('button', { name: 'Delete channel' }))
    expect(await screen.findByText('This channel changed elsewhere')).toBeInTheDocument()
    expect(router.state.location.pathname).toBe(`/notifications/channels/${CH}`)
  })

  it('Delete sends the etag from when the dialog opened, not a newer refetched one', async () => {
    mockIncidentSession(NWRITE)
    let gets = 0
    let ifMatch: string | null = null
    server.use(
      http.get(ONE, () =>
        HttpResponse.json(
          channel({ etag: ++gets > 1 ? '00000000-0000-0000-0000-0000000000f9' : '00000000-0000-0000-0000-0000000000f1' }),
        ),
      ),
      http.delete(ONE, ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return problem(412, 'precondition-failed', 'Precondition failed')
      }),
    )
    const { qc } = await renderApp(`/notifications/channels/${CH}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    await screen.findByRole('button', { name: 'Delete channel' })
    await qc.refetchQueries({ queryKey: ['channels', 'detail', CH] }) // a focus refetch while the dialog is open
    expect(gets).toBe(2)
    await user.click(screen.getByRole('button', { name: 'Delete channel' }))
    expect(await screen.findByText('This channel changed elsewhere')).toBeInTheDocument()
    expect(ifMatch).toBe('00000000-0000-0000-0000-0000000000f1')
  })

  it('Send test queues a notification and the toast navigates in-app to the log filtered to the channel and the test', async () => {
    mockIncidentSession(NWRITE)
    mockOne()
    let posted = false
    server.use(
      http.post(`${ONE}/test`, () => {
        posted = true
        return HttpResponse.json({ notification_id: '00000000-0000-0000-0000-0000000000b1' }, { status: 202 })
      }),
    )
    const { router } = await renderApp(`/notifications/channels/${CH}`)
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Send test' }))
    const link = await screen.findByRole('link', { name: 'View in the notification log' })
    expect(screen.getByText('Test queued')).toBeInTheDocument()
    expect(screen.getByText(/It shows first in this channel’s log, newest first/)).toBeInTheDocument()
    expect(screen.queryByText(/end of this channel/)).not.toBeInTheDocument()
    expect(posted).toBe(true)
    expect(link).toHaveAttribute('href', `/notifications?channel=${CH}&on=test`)
    server.use(http.get('/api/v1/notifications', () => HttpResponse.json({ items: [] })))
    await userEvent.setup().click(link)
    await waitFor(() => expect(router.state.location.pathname).toBe('/notifications'))
    expect(router.state.location.search).toEqual({ channel: CH, on: 'test' })
  })

  it('a failed test shows the problem', async () => {
    mockIncidentSession(NWRITE)
    mockOne()
    server.use(http.post(`${ONE}/test`, () => problem(503, 'unavailable', 'Local storage unavailable')))
    await renderApp(`/notifications/channels/${CH}`)
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Send test' }))
    expect(await screen.findByText('Local storage unavailable')).toBeInTheDocument()
  })
})
