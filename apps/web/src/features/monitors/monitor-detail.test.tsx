import { focusManager } from '@tanstack/react-query'
import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { expectNoSecretInMutations } from '../../../test/secrets'
import { ID, mockSession, monitor, node, NODE_A, NODE_C, problem, READ, rev, schedule, spec, WRITE } from '../../../test/monitors'
import { server } from '../../../test/msw'

const URL_ = `/api/v1/monitors/${ID}`
const getMonitor = (m: object = monitor(), etag = '"00000000-0000-0000-0000-000000000101"') =>
  http.get(URL_, () => HttpResponse.json(m, { headers: { ETag: etag } }))
const revisions = (items: object[] = [{ ...rev(1), author_principal: 'user:ada', spec: spec('web') }]) =>
  http.get(`${URL_}/revisions`, () => HttpResponse.json({ items }))
const emptyList = () => http.get('/api/v1/monitors', () => HttpResponse.json({ items: [] }))

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  server.use(http.get(`${URL_}/schedule`, () => HttpResponse.json(schedule())))
})

async function editName(name: string) {
  const user = userEvent.setup()
  await user.click(await screen.findByRole('button', { name: 'Edit' }))
  const field = screen.getByLabelText('Name')
  await user.clear(field)
  await user.type(field, name)
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
}

describe('monitor detail', () => {
  it('PUT sends If-Match with the ETag from GET', async () => {
    mockSession(WRITE)
    let ifMatch: string | null = null
    let body: unknown
    server.use(
      getMonitor(monitor(), '"etag-from-header"'),
      revisions(),
      http.put(URL_, async ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        body = await request.json()
        return HttpResponse.json(monitor({ name: 'renamed' }), { headers: { ETag: '"etag2"' } })
      }),
    )
    await renderApp(`/monitors/${ID}`)
    await editName('renamed')
    await waitFor(() => expect(ifMatch).toBe('"etag-from-header"'))
    expect(body).toMatchObject({ name: 'renamed', check: { type: 'tcp', host: 'example.com', port: 22 } })
  })

  it('412 shows "This monitor changed elsewhere" with a Reload action', async () => {
    mockSession(WRITE)
    let gets = 0
    server.use(
      http.get(URL_, () => {
        gets++
        return HttpResponse.json(monitor({ name: gets > 1 ? 'theirs' : 'web' }), { headers: { ETag: `"e${gets}"` } })
      }),
      revisions(),
      http.put(URL_, () => problem(412, 'precondition-failed', 'Precondition failed')),
    )
    await renderApp(`/monitors/${ID}`)
    await editName('mine')
    expect(await screen.findByText('This monitor changed elsewhere')).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: 'Reload' }))
    expect(await screen.findByRole('heading', { name: 'theirs' })).toBeInTheDocument()
    expect(screen.queryByText('This monitor changed elsewhere')).toBeNull()
  })

  it('conflicts[] renders the banner listing each RevisionRef; choosing one PUTs its config with If-Match', async () => {
    mockSession(WRITE)
    const a = rev(2)
    const b = rev(3)
    let ifMatch: string | null = null
    let body: unknown
    server.use(
      getMonitor(monitor({ conflicts: [a, b] }), '"cur"'),
      revisions([
        { ...rev(1), author_principal: 'user:ada', spec: spec('web') },
        { ...a, author_principal: 'user:bob', spec: spec('from-a') },
        { ...b, author_principal: 'user:cy', spec: null, spec_version: 9 },
      ]),
      http.put(URL_, async ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        body = await request.json()
        return HttpResponse.json(monitor())
      }),
    )
    await renderApp(`/monitors/${ID}`)
    const banner = await screen.findByRole('region', { name: 'Conflicting revisions' })
    expect(within(banner).getAllByRole('listitem')).toHaveLength(2)
    expect(within(banner).getByText(a.id)).toBeInTheDocument()
    expect(within(banner).getByText(b.id)).toBeInTheDocument()
    const buttons = await within(banner).findAllByRole('button', { name: /^Use this revision/ })
    await waitFor(() => expect(buttons[0]).toBeEnabled())
    expect(buttons[1]).toBeDisabled() // no readable spec
    expect(within(banner).getByText(/cannot read this revision/i)).toBeInTheDocument()
    await userEvent.setup().click(buttons[0])
    await waitFor(() => expect(ifMatch).toBe('"cur"'))
    expect(body).toEqual(spec('from-a'))
  })

  it('keeping the current revision PUTs the current config with If-Match', async () => {
    mockSession(WRITE)
    let ifMatch: string | null = null
    let body: unknown
    server.use(
      getMonitor(monitor({ conflicts: [rev(2)] }), '"cur"'),
      revisions(),
      http.put(URL_, async ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        body = await request.json()
        return HttpResponse.json(monitor())
      }),
    )
    await renderApp(`/monitors/${ID}`)
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Keep current' }))
    await waitFor(() => expect(ifMatch).toBe('"cur"'))
    expect(body).toEqual(spec('web'))
  })

  it.each(['unsupported', 'unreadable'])('status %s renders read-only (no Edit/Delete)', async (status) => {
    mockSession(WRITE)
    server.use(
      getMonitor({
        id: ID, status, read_only: true, revision: rev(1), conflicts: [], created_at: '2026-12-06T08:00:00Z',
        unreadable_reason: 'newer spec version',
      }),
      revisions(),
    )
    await renderApp(`/monitors/${ID}`)
    expect(await screen.findByText(/read-only on this node/i)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull()
  })

  it('without monitors:write there is no Edit or Delete', async () => {
    mockSession(READ)
    server.use(getMonitor(), revisions())
    await renderApp(`/monitors/${ID}`)
    await screen.findByRole('heading', { name: 'web' })
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull()
  })

  it('delete asks for confirmation, then navigates to /monitors', async () => {
    mockSession(WRITE)
    let ifMatch: string | null = null
    server.use(
      getMonitor(monitor(), '"cur"'),
      revisions(),
      emptyList(),
      http.delete(URL_, ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return new HttpResponse(null, { status: 204 })
      }),
    )
    const { router } = await renderApp(`/monitors/${ID}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    expect(ifMatch).toBeNull()
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Delete monitor' }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/monitors'))
    expect(ifMatch).toBe('"cur"')
  })

  it('410 monitor-deleted shows "This monitor was deleted" with a link back to the list', async () => {
    mockSession(WRITE)
    server.use(
      http.get(URL_, () => problem(410, 'monitor-deleted', 'Monitor deleted')),
      http.get(`${URL_}/revisions`, () => problem(410, 'monitor-deleted', 'Monitor deleted')),
    )
    await renderApp(`/monitors/${ID}`)
    expect(await screen.findByText('This monitor was deleted')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Back to monitors' })).toHaveAttribute('href', '/monitors')
  })

  it('lists revisions with kind, author and time', async () => {
    mockSession(READ)
    server.use(getMonitor(), revisions([{ ...rev(1), author_principal: 'user:ada', spec: spec('web') }]))
    await renderApp(`/monitors/${ID}`)
    expect(await screen.findByText('user:ada')).toBeInTheDocument()
    expect(screen.getByText('create')).toBeInTheDocument()
  })

  describe('http monitors without body_contains', () => {
    const httpSpec = (name: string) => ({
      ...spec(name),
      check: { type: 'http', url: 'https://example.com', method: 'get', expected_status: [], headers: {}, follow_redirects: true },
    })

    it('Keep current PUTs no body_contains: ""', async () => {
      mockSession(WRITE)
      let body: { check: Record<string, unknown> } | undefined
      server.use(
        getMonitor(monitor({ ...httpSpec('web'), conflicts: [rev(2)] }), '"cur"'),
        revisions(),
        http.put(URL_, async ({ request }) => {
          body = (await request.json()) as typeof body
          return HttpResponse.json(monitor())
        }),
      )
      await renderApp(`/monitors/${ID}`)
      await userEvent.setup().click(await screen.findByRole('button', { name: 'Keep current' }))
      await waitFor(() => expect(body).toBeDefined())
      expect(body!.check.body_contains ?? null).toBeNull()
      expect(body!.check.body_contains).not.toBe('')
    })

    it('Use this revision PUTs no body_contains: ""', async () => {
      mockSession(WRITE)
      const a = rev(2)
      let body: { check: Record<string, unknown> } | undefined
      server.use(
        getMonitor(monitor({ ...httpSpec('web'), conflicts: [a] }), '"cur"'),
        revisions([{ ...a, author_principal: 'user:bob', spec: { ...httpSpec('from-a'), check: { ...httpSpec('x').check, body_contains: '' } } }]),
        http.put(URL_, async ({ request }) => {
          body = (await request.json()) as typeof body
          return HttpResponse.json(monitor())
        }),
      )
      await renderApp(`/monitors/${ID}`)
      const btn = await screen.findByRole('button', { name: /^Use this revision/ })
      await waitFor(() => expect(btn).toBeEnabled())
      await userEvent.setup().click(btn)
      await waitFor(() => expect(body).toBeDefined())
      expect(body!.check.body_contains).not.toBe('')
    })
  })

  it('a 422 from Keep current is shown with its field errors while the form is closed', async () => {
    mockSession(WRITE)
    server.use(
      getMonitor(monitor({ conflicts: [rev(2)] }), '"cur"'),
      revisions(),
      http.put(URL_, () =>
        problem(422, 'validation-failed', 'Validation failed', { errors: [{ path: 'check.host', message: 'host is invalid' }] }),
      ),
    )
    await renderApp(`/monitors/${ID}`)
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Keep current' }))
    expect(await screen.findByText('Validation failed')).toBeInTheDocument()
    expect(screen.getByText(/host is invalid/)).toBeInTheDocument()
  })
})

describe('schedule card', () => {
  const sched = (body: object, status = 200) => http.get(`${URL_}/schedule`, () => HttpResponse.json(body, { status }))

  it('shows rotation order, last run and next owners', async () => {
    mockSession(READ)
    server.use(getMonitor(), revisions(), sched(schedule()))
    await renderApp(`/monitors/${ID}`)
    const card = (await screen.findByText('Schedule')).closest('[data-slot="card"]') as HTMLElement
    expect(await within(card).findByRole('list', { name: 'Rotation' })).toBeInTheDocument()
    const order = within(within(card).getByRole('list', { name: 'Rotation' })).getAllByRole('listitem').map((li) => li.textContent)
    expect(order).toEqual([
      expect.stringContaining('alpha'),
      expect.stringContaining('bravo'),
      expect.stringContaining('charlie'),
    ])
    const last = within(card).getByText(/Last run/).closest('p')
    expect(last).toHaveTextContent(/bravo, up,/)
    const next = within(card).getAllByRole('row').slice(1).map((r) => r.textContent)
    expect(next).toHaveLength(4)
    expect(next[0]).toContain('Now')
    expect(next[0]).toContain('charlie')
    expect(next[1]).toContain('alpha')
    expect(next[2]).toContain('bravo')
    expect(next[3]).toContain('charlie')
  })

  it('says when no node can run the monitor', async () => {
    mockSession(READ)
    server.use(getMonitor(), revisions(), sched(schedule({ rank: [], windows: [], last_run: null })))
    await renderApp(`/monitors/${ID}`)
    expect(await screen.findByText('No node can run this monitor right now.')).toBeInTheDocument()
  })

  it('notes an unsettled rank', async () => {
    mockSession(READ)
    server.use(getMonitor(), revisions(), sched(schedule({ settled: false })))
    await renderApp(`/monitors/${ID}`)
    expect(await screen.findByText(/still learning which nodes are alive/)).toBeInTheDocument()
  })

  it('lists assigned nodes for multi-runner modes instead of owners', async () => {
    mockSession(READ)
    server.use(
      getMonitor(),
      revisions(),
      sched(
        schedule({
          mode: 'all_eligible',
          assigned: [NODE_A, NODE_C],
          rank: [node(NODE_A, 'alpha'), node(NODE_C, 'charlie')],
          windows: [{ start: '2026-12-06T10:00:00Z', owner: null }],
          last_run: null,
        }),
      ),
    )
    await renderApp(`/monitors/${ID}`)
    const list = await screen.findByRole('list', { name: 'Assigned nodes' })
    const card = list.closest('[data-slot="card"]') as HTMLElement
    expect(within(list).getAllByRole('listitem').map((li) => li.textContent)).toEqual(['alpha', 'charlie'])
    expect(screen.queryByRole('list', { name: 'Rotation' })).toBeNull()
    expect(within(card).queryByRole('table')).toBeNull()
    expect(within(card).queryByText(/Last run/)).toBeNull()
  })

  it('is not shown for a heartbeat monitor, which has no Run on either', async () => {
    mockSession(READ)
    let asked = false
    server.use(
      getMonitor(monitor({ check: { type: 'heartbeat', grace_seconds: 60 } })),
      revisions(),
      http.get(`${URL_}/schedule`, () => {
        asked = true
        return HttpResponse.json(schedule())
      }),
    )
    await renderApp(`/monitors/${ID}`)
    expect(await screen.findByText('Grace')).toBeInTheDocument()
    expect(await screen.findByText('Revisions')).toBeInTheDocument()
    expect(screen.queryByText('Run on')).toBeNull()
    expect(screen.queryByText('Schedule')).toBeNull()
    expect(asked).toBe(false)
  })

  it('shows a problem when the schedule is unavailable', async () => {
    mockSession(READ)
    server.use(getMonitor(), revisions(), http.get(`${URL_}/schedule`, () => problem(503, 'storage-unavailable', 'Storage unavailable')))
    await renderApp(`/monitors/${ID}`)
    expect(await screen.findByText('Storage unavailable')).toBeInTheDocument()
  })
})

describe('stale edits and failed refetches', () => {
  it('Save after a focus refetch sends the ETag the edit started from, and a 412 shows the reload banner', async () => {
    mockSession(WRITE)
    let gets = 0
    let ifMatch: string | null = null
    server.use(
      http.get(URL_, () => {
        gets++
        return HttpResponse.json(monitor({ name: gets > 1 ? 'theirs' : 'web' }), { headers: { ETag: `"e${gets}"` } })
      }),
      revisions(),
      http.put(URL_, ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return ifMatch === '"e1"' ? problem(412, 'precondition-failed', 'Precondition failed') : HttpResponse.json(monitor())
      }),
    )
    await renderApp(`/monitors/${ID}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    const field = screen.getByLabelText('Name')
    await user.clear(field)
    await user.type(field, 'mine')
    act(() => focusManager.setFocused(false))
    act(() => focusManager.setFocused(true))
    await screen.findByRole('heading', { name: 'theirs' })
    expect(screen.getByDisplayValue('mine')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(ifMatch).not.toBeNull())
    expect(ifMatch).toBe('"e1"')
    expect(await screen.findByText('This monitor changed elsewhere')).toBeInTheDocument()
  })

  it('a failed background refetch keeps the open edit form and shows an error', async () => {
    mockSession(WRITE)
    let gets = 0
    server.use(
      http.get(URL_, () => {
        gets++
        return gets === 1
          ? HttpResponse.json(monitor(), { headers: { ETag: '"e1"' } })
          : problem(503, 'storage-unavailable', 'Local storage unavailable')
      }),
      revisions([]),
    )
    await renderApp(`/monitors/${ID}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    const field = screen.getByLabelText('Name')
    await user.clear(field)
    await user.type(field, 'my unsaved draft')
    act(() => focusManager.setFocused(false))
    act(() => focusManager.setFocused(true))
    expect(await screen.findAllByText('Local storage unavailable')).not.toHaveLength(0)
    expect(screen.getByDisplayValue('my unsaved draft')).toBeInTheDocument()
  })

  describe('heartbeat ping token', () => {
    const hb = () => monitor({ check: { type: 'heartbeat', grace_seconds: 60 } })
    const mockHb = (session: string[], extra: Parameters<typeof server.use> = []) => {
      mockSession(session)
      server.use(
        ...extra,
        getMonitor(hb()),
        revisions([]),
        http.get(`${URL_}/health`, () => HttpResponse.json({ monitor_id: ID, name: 'web', monitor_type: 'heartbeat', revision_id: 'r', state: 'unknown', reason: 'awaiting_first_ping', counted: 0, failing: 0, probes: [] })),
        http.get(`${URL_}/uptime`, () => problem(409, 'not-applicable', 'Not applicable')),
        http.get(`${URL_}/observations`, () => problem(409, 'not-applicable', 'Not applicable')),
      )
    }

    it('confirms, then POSTs, then shows the URL and curl line once, with no token in the mutation cache', async () => {
      let posts = 0
      mockHb(WRITE, [
        http.post(`${URL_}/heartbeat-token`, () => {
          posts++
          return HttpResponse.json({ token: 'HB-SECRET-777', ping_path: '/api/v1/ping/HB-SECRET-777' }, { status: 201 })
        }),
      ])
      const { qc } = await renderApp(`/monitors/${ID}`)
      const user = userEvent.setup()
      await user.click(await screen.findByRole('button', { name: 'Issue ping token' }))
      expect(posts).toBe(0)
      expect(screen.getByText(/previous token stops working/)).toBeInTheDocument()
      await user.click(screen.getByRole('button', { name: 'Issue token' }))
      const url = `${window.location.origin}/api/v1/ping/HB-SECRET-777`
      expect(await screen.findByText(url)).toBeInTheDocument()
      expect(screen.getByText(`curl -fsS -X POST ${url}`)).toBeInTheDocument()
      expect(posts).toBe(1)
      expectNoSecretInMutations(qc, 'HB-SECRET-777')
      expect(qc.getMutationCache().getAll().filter((m) => m.state.data != null)).toHaveLength(0)
      // Closable only after confirming the copy; afterwards the secret is gone.
      expect(screen.getByRole('button', { name: 'Done' })).toBeDisabled()
      await user.click(screen.getByLabelText("I've copied it"))
      await user.click(screen.getByRole('button', { name: 'Done' }))
      expect(screen.queryByText(url)).toBeNull()
    })

    it('cancelling the confirm does not issue a token', async () => {
      let posts = 0
      mockHb(WRITE, [http.post(`${URL_}/heartbeat-token`, () => (posts++, HttpResponse.json({ token: 't', ping_path: '/p' }, { status: 201 })))])
      await renderApp(`/monitors/${ID}`)
      const user = userEvent.setup()
      await user.click(await screen.findByRole('button', { name: 'Issue ping token' }))
      await user.click(screen.getByRole('button', { name: 'Cancel' }))
      expect(posts).toBe(0)
    })

    it('is not offered for non-heartbeat monitors', async () => {
      mockSession(WRITE)
      server.use(getMonitor(), revisions([]))
      await renderApp(`/monitors/${ID}`)
      await screen.findByRole('button', { name: 'Edit' })
      expect(screen.queryByRole('button', { name: 'Issue ping token' })).toBeNull()
    })

    it('is not offered without monitors:write', async () => {
      mockHb(READ)
      await renderApp(`/monitors/${ID}`)
      await screen.findByText('Configuration')
      expect(screen.queryByRole('button', { name: 'Issue ping token' })).toBeNull()
    })
  })
})
