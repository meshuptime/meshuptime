import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { mockIncidentSession } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'

const A1 = '00000000-0000-0000-0000-0000000000e1'
const P1 = '00000000-0000-0000-0000-0000000000b1'
const P2 = '00000000-0000-0000-0000-0000000000b2'
const E1 = '00000000-0000-0000-0000-0000000000f1'
const E2 = '00000000-0000-0000-0000-0000000000f2'
const READ = ['announcements:read', 'status_pages:read']
const WRITE = ['announcements:read', 'announcements:write', 'status_pages:read']
const LIST = '/api/v1/announcements'
const ONE = `${LIST}/${A1}`
const PAGES = '/api/v1/status-pages'

const announcement = (over: object = {}) => ({
  id: A1,
  title: 'Planned DB work',
  body: 'Line one\nLine two',
  severity: 'warning',
  pages: 'all',
  page_labels: [],
  published: true,
  state: 'active',
  starts_at: '2026-12-07T08:00:00Z',
  ends_at: '2026-12-08T08:00:00Z',
  notify: true,
  problems: [],
  etag: E1,
  created_at: '2026-12-07T07:00:00Z',
  updated_at: '2026-12-07T07:30:00Z',
  ...over,
})

const pageItem = (id: string, slug: string, title: string) => ({
  id, slug, title, public: true, domains: [], sections: 1, components: 1, conflicted: false, problems: 0,
  urls: { path: `/${slug}`, domains: [] }, etag: E1, updated_at: '2026-12-07T09:00:00Z',
})

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  server.use(
    http.get(`${LIST}/summary`, () =>
      HttpResponse.json({ total: 1, draft: 0, scheduled: 0, active: 1, expired: 0, max: 500 }),
    ),
    http.get(PAGES, () => HttpResponse.json({ items: [pageItem(P1, 'acme', 'Acme status'), pageItem(P2, 'beta', 'Beta status')] })),
  )
})

const listOf = (...items: object[]) => server.use(http.get(LIST, () => HttpResponse.json({ items })))
const utc = (local: string) => new Date(local).toISOString().replace(/\.\d{3}Z$/, 'Z')

describe('detail page', () => {
  const BODY = 'First line\nSecond line with <b>bold</b> & <script>alert(1)</script>\nsee https://example.com/a'

  it('shows every field; the body is plain text with its line breaks, nothing parsed or linked', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(ONE, () =>
        HttpResponse.json(
          announcement({
            body: BODY,
            pages: [P1],
            page_labels: [{ id: P1, slug: 'acme', title: 'Acme status' }],
            problems: [{ code: 'page-missing', path: 'pages.1', message: 'The page no longer exists' }],
            notify: false,
            published: false,
            state: 'draft',
          }),
        ),
      ),
    )
    const { container } = await renderApp(`/announcements/${A1}`)
    expect(await screen.findByRole('heading', { name: 'Planned DB work' })).toBeInTheDocument()
    const body = screen.getByTestId('an-body')
    expect(body.textContent).toBe(BODY)
    expect(body).toHaveClass('whitespace-pre-wrap')
    expect(body.querySelector('b, script, a')).toBeNull()
    expect(container.querySelector('script')).toBeNull()
    expect(screen.queryByRole('link', { name: /example\.com/ })).not.toBeInTheDocument()
    expect(screen.getByText('warning')).toBeInTheDocument()
    expect(screen.getByText('Draft')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Acme status' })).toHaveAttribute('href', `/status-pages/${P1}`)
    expect(screen.getByText('No (a draft, shown nowhere)')).toBeInTheDocument()
    expect(screen.getByText('The page no longer exists')).toBeInTheDocument()
    expect(screen.getByText('pages.1')).toBeInTheDocument()
    for (const l of ['Pages', 'Published', 'Window', 'Notify', 'Created', 'Updated']) expect(screen.getByText(l)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Expire' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Delete' })).not.toBeInTheDocument()
  })

  it('shows when it was notified, and links to its notifications with notifications:read', async () => {
    mockIncidentSession([...READ, 'notifications:read'])
    server.use(http.get(ONE, () => HttpResponse.json(announcement({ notified_at: '2026-12-07T08:05:00Z' }))))
    await renderApp(`/announcements/${A1}`)
    expect(await screen.findByText('Notified at publication')).toBeInTheDocument()
    expect(screen.getByText(/deliveries are in the notification log/i)).toBeInTheDocument()
    expect(screen.queryByText(/Not notified/)).not.toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'View notifications' })).toHaveAttribute('href', `/notifications?announcement=${A1}`)
  })

  it('says why nothing was notified, and hides the link without notifications:read', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(announcement({ notify: false }))))
    const first = await renderApp(`/announcements/${A1}`)
    expect(await screen.findByText('Not notified (Notify is off)')).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'View notifications' })).not.toBeInTheDocument()
    first.unmount()
    server.use(http.get(ONE, () => HttpResponse.json(announcement({ notify: true }))))
    resetApiForTests()
    await renderApp(`/announcements/${A1}`)
    expect(
      await screen.findByText("Not notified: Notify was turned on after it was published; edits don't notify"),
    ).toBeInTheDocument()
    expect(screen.queryByText(/Not notified yet/)).not.toBeInTheDocument()
  })

  it('a draft with Notify on says it is sent when published', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(announcement({ notify: true, published: false, state: 'draft' }))))
    await renderApp(`/announcements/${A1}`)
    expect(await screen.findByText("Not notified yet: sent when it's published with Notify on")).toBeInTheDocument()
  })

  it('pages: all, withheld labels, and a list with no live page left', async () => {
    mockIncidentSession(['announcements:read'])
    server.use(http.get(ONE, () => HttpResponse.json(announcement({ pages: 'all', page_labels: null }))))
    const first = await renderApp(`/announcements/${A1}`)
    expect(await screen.findByText('All pages')).toBeInTheDocument()
    first.unmount()
    server.use(http.get(ONE, () => HttpResponse.json(announcement({ pages: [P1], page_labels: null }))))
    resetApiForTests()
    const second = await renderApp(`/announcements/${A1}`)
    expect(await screen.findByText('not visible')).toBeInTheDocument()
    second.unmount()
    server.use(http.get(ONE, () => HttpResponse.json(announcement({ pages: [P1, P2], page_labels: [] }))))
    resetApiForTests()
    await renderApp(`/announcements/${A1}`)
    expect(await screen.findByText(/pages missing/)).toBeInTheDocument()
  })

  it('without announcements:read nothing is requested', async () => {
    mockIncidentSession(['status_pages:read'])
    let calls = 0
    server.use(
      http.get(ONE, () => {
        calls++
        return HttpResponse.json(announcement())
      }),
    )
    await renderApp(`/announcements/${A1}`)
    expect(await screen.findByText(/announcements:read/)).toBeInTheDocument()
    expect(calls).toBe(0)
  })

  it('retries a 404 (a just-created one may still be replicating) before giving up', async () => {
    mockIncidentSession(READ)
    let gets = 0
    server.use(http.get(ONE, () => (++gets <= 1 ? problem(404, 'not-found', 'Not found') : HttpResponse.json(announcement()))))
    await renderApp(`/announcements/${A1}`)
    expect(await screen.findByRole('heading', { name: 'Planned DB work' }, { timeout: 6000 })).toBeInTheDocument()
    expect(gets).toBeGreaterThanOrEqual(2) // at least the 404 and the retry that found it; a refetch may add more
  }, 10_000)

  it('a persistent 404 is a status notice, not an alert', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => problem(404, 'not-found', 'Not found')))
    await renderApp(`/announcements/${A1}`)
    expect(await screen.findByRole('status', {}, { timeout: 6000 })).toHaveTextContent('Announcement not found yet')
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  }, 10_000)

  it('a writer can Edit; the PUT carries the If-Match of the version read when the form opened', async () => {
    mockIncidentSession(WRITE)
    let gets = 0
    let ifMatch: string | null = null
    server.use(
      http.get(ONE, () => HttpResponse.json(announcement({ etag: ++gets > 1 ? E2 : E1 }))),
      http.put(ONE, async ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return HttpResponse.json(announcement({ title: 'Renamed', etag: E2 }))
      }),
    )
    await renderApp(`/announcements/${A1}`)
    const user = userEvent.setup()
    const edit = await screen.findByRole('button', { name: 'Edit' })
    await waitFor(() => expect(edit).toBeEnabled())
    await user.click(edit)
    await user.type(await screen.findByLabelText('Title'), ' x')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    // The page read E1; opening the form re-read the announcement (E2), and that is the version the PUT names.
    await waitFor(() => expect(ifMatch).toBe(E2))
  })

  it('Expire sends no If-Match and the page then shows the API state', async () => {
    mockIncidentSession(WRITE)
    let expired = false
    let headers: Headers | null = null
    server.use(
      http.get(ONE, () => HttpResponse.json(announcement(expired ? { state: 'expired' } : {}))),
      http.post(`${ONE}/expire`, ({ request }) => {
        headers = request.headers
        expired = true
        return HttpResponse.json(announcement({ state: 'expired' }))
      }),
    )
    await renderApp(`/announcements/${A1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Expire' }))
    await user.click(await screen.findByRole('button', { name: 'Expire announcement' }))
    expect(await screen.findByText('Expired')).toBeInTheDocument()
    expect(headers!.has('If-Match')).toBe(false)
    expect(screen.queryByRole('button', { name: 'Expire' })).not.toBeInTheDocument()
  })

  it('Expire answering 409 announcement-not-live is a calm notice', async () => {
    mockIncidentSession(WRITE)
    server.use(
      http.get(ONE, () => HttpResponse.json(announcement())),
      http.post(`${ONE}/expire`, () => problem(409, 'announcement-not-live', 'Not live', { detail: 'The announcement is not live' })),
    )
    await renderApp(`/announcements/${A1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Expire' }))
    await user.click(await screen.findByRole('button', { name: 'Expire announcement' }))
    expect(within(await screen.findByRole('status')).getByText('The announcement is not live')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('Delete sends If-Match from when the dialog opened and returns to the list', async () => {
    mockIncidentSession(WRITE)
    let gets = 0
    let ifMatch: string | null = null
    server.use(
      http.get(ONE, () => HttpResponse.json(announcement({ etag: ++gets > 1 ? E2 : E1 }))),
      http.delete(ONE, ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return new HttpResponse(null, { status: 204 })
      }),
      http.get(LIST, () => HttpResponse.json({ items: [] })),
    )
    const { router, qc } = await renderApp(`/announcements/${A1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    expect(await screen.findByText(/deletion is final/i)).toBeInTheDocument()
    await qc.refetchQueries({ queryKey: ['announcements', 'detail', A1] })
    await user.click(screen.getByRole('button', { name: 'Delete announcement' }))
    await waitFor(() => expect(ifMatch).toBe(E1))
    await waitFor(() => expect(router.state.location.pathname).toBe('/announcements'))
  })

  it('a 412 on delete shows the stale banner and stays on the page', async () => {
    mockIncidentSession(WRITE)
    server.use(
      http.get(ONE, () => HttpResponse.json(announcement())),
      http.delete(ONE, () => problem(412, 'precondition-failed', 'Precondition failed')),
    )
    const { router } = await renderApp(`/announcements/${A1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    await user.click(await screen.findByRole('button', { name: 'Delete announcement' }))
    expect(await screen.findByText('This announcement changed elsewhere')).toBeInTheDocument()
    expect(router.state.location.pathname).toBe(`/announcements/${A1}`)
  })

  it('the list title and the status page section link to it', async () => {
    mockIncidentSession(READ)
    listOf(announcement())
    const first = await renderApp('/announcements')
    expect(await screen.findByRole('link', { name: 'Planned DB work' })).toHaveAttribute('href', `/announcements/${A1}`)
    first.unmount()
    server.use(
      http.get(`${PAGES}/${P1}`, () =>
        HttpResponse.json({
          id: P1, slug: 'acme', title: 'Acme status', description: '', public: true, uptime_days: 90, domains: [],
          sections: [{ name: 'Core', components: [] }], conflicts: [], problems: [], size: { bytes: 1, max_bytes: 4096 },
          urls: { path: '/acme', domains: [] }, etag: E1, created_at: '2026-12-07T08:00:00Z', updated_at: '2026-12-07T09:00:00Z',
        }),
      ),
    )
    resetApiForTests()
    await renderApp(`/status-pages/${P1}`)
    expect(await screen.findByRole('link', { name: 'Planned DB work' })).toHaveAttribute('href', `/announcements/${A1}`)
  })
})

describe('fix round 1', () => {
  it('expire confirm text is accurate for scoped and scheduled announcements', async () => {
    mockIncidentSession(WRITE)
    listOf(announcement({ pages: [P1], page_labels: [{ id: P1, slug: 'acme', title: 'Acme status' }], state: 'scheduled' }))
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Expire Planned DB work' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByText(/stops showing on its status pages and won’t start later/)).toBeInTheDocument()
    expect(within(dialog).queryByText(/every page/)).not.toBeInTheDocument()
  })

  it('the body help text says the status pages make addresses links', async () => {
    mockIncidentSession(WRITE)
    listOf()
    await renderApp('/announcements')
    const user = userEvent.setup()
    const btn = await screen.findByRole('button', { name: 'New announcement' })
    await waitFor(() => expect(btn).toBeEnabled())
    await user.click(btn)
    expect(await screen.findByText(/become links on the status pages/)).toBeInTheDocument()
  })

  it('an untouched start and end go back exactly as the API had them; a touched one is the new minute', async () => {
    mockIncidentSession(WRITE)
    const doc = announcement({ starts_at: '2026-12-07T08:00:30Z', ends_at: '2026-12-08T08:00:00.123Z' })
    listOf(doc)
    const bodies: Record<string, unknown>[] = []
    server.use(
      http.get(ONE, () => HttpResponse.json(doc)),
      http.put(ONE, async ({ request }) => {
        bodies.push((await request.json()) as Record<string, unknown>)
        return HttpResponse.json(doc)
      }),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit Planned DB work' }))
    await user.type(await screen.findByLabelText('Title'), ' x')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(bodies.length).toBe(1))
    expect(bodies[0]).toMatchObject({ starts_at: '2026-12-07T08:00:30Z', ends_at: '2026-12-08T08:00:00.123Z' })
    await user.click(await screen.findByRole('button', { name: 'Edit Planned DB work' }))
    fireEvent.change(await screen.findByLabelText('Ends (optional)'), { target: { value: '2026-12-09T10:00' } })
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(bodies.length).toBe(2))
    expect(bodies[1]).toMatchObject({ starts_at: '2026-12-07T08:00:30Z', ends_at: utc('2026-12-09T10:00') })
  })

  it('a server error on notify is listed, not lost', async () => {
    mockIncidentSession(WRITE)
    listOf()
    server.use(
      http.post(LIST, () =>
        problem(422, 'validation-failed', 'Validation failed', { errors: [{ path: 'notify', message: 'notify refused' }] }),
      ),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    const btn = await screen.findByRole('button', { name: 'New announcement' })
    await waitFor(() => expect(btn).toBeEnabled())
    await user.click(btn)
    await user.type(await screen.findByLabelText('Title'), 'Hello')
    await user.type(screen.getByLabelText('Body'), 'World')
    await user.click(screen.getByRole('button', { name: 'Create announcement' }))
    expect(await screen.findByText(/notify refused/)).toBeInTheDocument()
    expect(screen.getByText('notify', { selector: 'span' })).toBeInTheDocument()
  })

  it('a writer without status_pages:read edits an announcement that lists pages: not visible, sent back unchanged', async () => {
    mockIncidentSession(['announcements:read', 'announcements:write'])
    const doc = announcement({ pages: [P1, P2], page_labels: null })
    listOf(doc)
    let body: Record<string, unknown> = {}
    let ifMatch: string | null = null
    server.use(
      http.get(ONE, () => HttpResponse.json(doc)),
      http.put(ONE, async ({ request }) => {
        body = (await request.json()) as typeof body
        ifMatch = request.headers.get('If-Match')
        return HttpResponse.json(doc)
      }),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit Planned DB work' }))
    await screen.findByLabelText('Title')
    expect(screen.getByLabelText('Selected pages')).toBeChecked()
    expect(screen.getAllByLabelText('Page 00000000 (not visible)')).toHaveLength(2)
    await user.type(screen.getByLabelText('Title'), ' x')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(ifMatch).toBe(E1))
    expect(body.pages).toEqual([P1, P2])
  })

  it('a successful expire updates the row state from the API', async () => {
    mockIncidentSession(WRITE)
    let expired = false
    server.use(
      http.get(LIST, () => HttpResponse.json({ items: [announcement(expired ? { state: 'expired' } : {})] })),
      http.post(`${ONE}/expire`, () => {
        expired = true
        return HttpResponse.json(announcement({ state: 'expired' }))
      }),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    const table = await screen.findByRole('table')
    expect(await within(table).findByText('Active')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Expire Planned DB work' }))
    await user.click(await screen.findByRole('button', { name: 'Expire announcement' }))
    await waitFor(() => expect(within(screen.getByRole('table')).getByText('Expired')).toBeInTheDocument())
    expect(within(screen.getByRole('table')).queryByText('Active')).not.toBeInTheDocument()
  })
})
