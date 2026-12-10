import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { NAV } from '@/components/nav'
import { renderApp } from '../../../test/app'
import { mockIncidentSession } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { validateAnnouncementSearch } from './search'

const A1 = '00000000-0000-0000-0000-0000000000e1'
const A2 = '00000000-0000-0000-0000-0000000000e2'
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
  id,
  slug,
  title,
  public: true,
  domains: [],
  sections: 1,
  components: 1,
  conflicted: false,
  problems: 0,
  urls: { path: `/${slug}`, domains: [] },
  etag: E1,
  updated_at: '2026-12-07T09:00:00Z',
})

const SUMMARY = { total: 9, draft: 2, scheduled: 1, active: 4, expired: 2, max: 500 }

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  server.use(
    http.get(`${LIST}/summary`, () => HttpResponse.json(SUMMARY)),
    http.get(PAGES, () => HttpResponse.json({ items: [pageItem(P1, 'acme', 'Acme status'), pageItem(P2, 'beta', 'Beta status')] })),
  )
})

const listOf = (...items: object[]) => server.use(http.get(LIST, () => HttpResponse.json({ items })))

describe('validated search', () => {
  it('keeps recognised values, in the API order, and drops junk', () => {
    expect(validateAnnouncementSearch({ state: ['expired', 'draft', 'bogus', 'draft'], page: P1, order: 'oldest' })).toEqual({
      state: ['draft', 'expired'],
      page: P1,
      order: 'oldest',
    })
    expect(validateAnnouncementSearch({ state: 'active,scheduled' })).toEqual({ state: ['scheduled', 'active'] })
    expect(validateAnnouncementSearch({ state: 'active' })).toEqual({ state: ['active'] })
    expect(validateAnnouncementSearch({ state: 'nope', page: 'not-a-uuid', order: 'up', x: 1 })).toEqual({})
    expect(validateAnnouncementSearch({ state: [], page: 5 })).toEqual({})
  })
})

describe('nav', () => {
  it('has Announcements behind announcements:read', () => {
    expect(NAV.find((n) => n.label === 'Announcements')).toMatchObject({ to: '/announcements', scope: 'announcements:read' })
  })
})

describe('list', () => {
  it('sends state (comma-separated), page and order from the URL, and the same page to the summary', async () => {
    mockIncidentSession(READ)
    const urls: URL[] = []
    const sums: URL[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [] })
      }),
      http.get(`${LIST}/summary`, ({ request }) => {
        sums.push(new URL(request.url))
        return HttpResponse.json(SUMMARY)
      }),
    )
    await renderApp(`/announcements?state=${encodeURIComponent('["expired","draft","bogus"]')}&page=${P1}&order=oldest&junk=1`)
    await waitFor(() => expect(urls.length).toBeGreaterThan(0))
    await waitFor(() => expect(sums.length).toBeGreaterThan(0))
    const q = urls[0].searchParams
    expect(q.get('state')).toBe('draft,expired')
    expect(q.get('page')).toBe(P1)
    expect(q.get('order')).toBe('oldest')
    expect(q.has('junk')).toBe(false)
    expect(sums[0].searchParams.get('page')).toBe(P1)
  })

  it('omits unrecognised params', async () => {
    mockIncidentSession(READ)
    const urls: URL[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/announcements?state=nope&page=zzz&order=up')
    await waitFor(() => expect(urls.length).toBeGreaterThan(0))
    for (const k of ['state', 'page', 'order']) expect(urls[0].searchParams.has(k)).toBe(false)
  })

  it('toggling a state filter puts it in the request', async () => {
    mockIncidentSession(READ)
    const urls: URL[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('checkbox', { name: 'Active' }))
    await user.click(screen.getByRole('checkbox', { name: 'Draft' }))
    await waitFor(() => expect(urls.some((u) => u.searchParams.get('state') === 'draft,active')).toBe(true))
  })

  it('shows the columns, with the API state, pages labels and window', async () => {
    mockIncidentSession(READ)
    listOf(
      announcement(),
      announcement({
        id: A2,
        title: 'Beta only',
        state: 'scheduled',
        severity: 'critical',
        pages: [P1, P2],
        page_labels: [
          { id: P1, slug: 'acme', title: 'Acme status' },
          { id: P2, slug: 'beta', title: 'Beta status' },
        ],
        starts_at: null,
        ends_at: null,
        notify: false,
      }),
    )
    await renderApp('/announcements')
    expect(await screen.findByText('Planned DB work')).toBeInTheDocument()
    for (const h of ['Severity', 'Title', 'State', 'Pages', 'Window', 'Notify']) {
      expect(screen.getByRole('columnheader', { name: h })).toBeInTheDocument()
    }
    const table = screen.getByRole('table')
    expect(within(table).getByText('Active')).toBeInTheDocument()
    expect(within(table).getByText('Scheduled')).toBeInTheDocument()
    expect(within(table).getByText('All pages')).toBeInTheDocument()
    expect(within(table).getByRole('link', { name: 'Acme status' })).toHaveAttribute('href', `/status-pages/${P1}`)
    expect(within(table).getByRole('link', { name: 'Beta status' })).toHaveAttribute('href', `/status-pages/${P2}`)
    expect(within(table).getByText('warning')).toBeInTheDocument()
    expect(within(table).getByText('critical')).toBeInTheDocument()
  })

  it('page_labels null is "not visible"; all is "All pages"', async () => {
    mockIncidentSession(['announcements:read'])
    listOf(announcement({ pages: [P1], page_labels: null }), announcement({ id: A2, title: 'Everyone', pages: 'all', page_labels: null }))
    await renderApp('/announcements')
    expect(await screen.findByText('not visible')).toBeInTheDocument()
    expect(screen.getByText('All pages')).toBeInTheDocument()
  })

  it('shows problems as the API gives them', async () => {
    mockIncidentSession(READ)
    listOf(
      announcement({
        pages: [P1, P2],
        page_labels: [{ id: P1, slug: 'acme', title: 'Acme status' }],
        problems: [{ code: 'page-missing', path: 'pages.1', message: 'The page no longer exists' }],
      }),
    )
    await renderApp('/announcements')
    expect(await screen.findByText('The page no longer exists')).toBeInTheDocument()
    expect(screen.getByText('page-missing')).toBeInTheDocument()
    expect(screen.getByText('pages.1')).toBeInTheDocument()
  })

  it('the summary strip shows exactly the API numbers, max included', async () => {
    mockIncidentSession(READ)
    listOf(announcement())
    await renderApp('/announcements')
    expect(await screen.findByTestId('an-total')).toHaveTextContent('9')
    expect(screen.getByTestId('an-draft')).toHaveTextContent('2')
    expect(screen.getByTestId('an-scheduled')).toHaveTextContent('1')
    expect(screen.getByTestId('an-active')).toHaveTextContent('4')
    expect(screen.getByTestId('an-expired')).toHaveTextContent('2')
    expect(screen.getByTestId('an-max')).toHaveTextContent('500')
  })
})

describe('scope gating', () => {
  it('a reader sees no write actions', async () => {
    mockIncidentSession(READ)
    listOf(announcement())
    await renderApp('/announcements')
    await screen.findByText('Planned DB work')
    await screen.findByTestId('an-total')
    expect(screen.queryByRole('button', { name: 'New announcement' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Edit/ })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Expire/ })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Delete/ })).not.toBeInTheDocument()
  })

  it('a writer sees New announcement and the row actions', async () => {
    mockIncidentSession(WRITE)
    listOf(announcement())
    await renderApp('/announcements')
    expect(await screen.findByRole('button', { name: 'New announcement' })).toBeInTheDocument()
    expect(await screen.findByRole('button', { name: 'Edit Planned DB work' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Expire Planned DB work' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Delete Planned DB work' })).toBeInTheDocument()
  })

  it('without announcements:read nothing is requested', async () => {
    mockIncidentSession(['status_pages:read'])
    let calls = 0
    server.use(
      http.get(LIST, () => {
        calls++
        return HttpResponse.json({ items: [] })
      }),
      http.get(`${LIST}/summary`, () => {
        calls++
        return HttpResponse.json(SUMMARY)
      }),
    )
    await renderApp('/announcements')
    expect(await screen.findByText(/announcements:read/)).toBeInTheDocument()
    expect(calls).toBe(0)
  })

  it('a writer without status_pages:read gets a note, no page requests, and can still announce to all pages', async () => {
    mockIncidentSession(['announcements:read', 'announcements:write'])
    listOf()
    let pageCalls = 0
    let body: Record<string, unknown> = {}
    server.use(
      http.get(PAGES, () => {
        pageCalls++
        return HttpResponse.json({ items: [] })
      }),
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(announcement(), { status: 201 })
      }),
    )
    await renderApp('/announcements')
    expect(await screen.findByText(/Picking specific pages needs status_pages:read/)).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'New announcement' }))
    await screen.findByRole('dialog')
    expect(screen.getByLabelText('Selected pages')).toBeDisabled()
    expect(screen.getByLabelText('All pages')).toBeChecked()
    await user.type(screen.getByLabelText('Title'), 'Hello')
    await user.type(screen.getByLabelText('Body'), 'World')
    await user.click(screen.getByRole('button', { name: 'Create announcement' }))
    await waitFor(() => expect(body.pages).toBe('all'))
    expect(pageCalls).toBe(0)
  })
})

// ---- the form -------------------------------------------------------------------------------------------------

type User = ReturnType<typeof userEvent.setup>

async function openNew() {
  mockIncidentSession(WRITE)
  listOf()
  await renderApp('/announcements')
  const user = userEvent.setup()
  const btn = await screen.findByRole('button', { name: 'New announcement' })
  await waitFor(() => expect(btn).toBeEnabled())
  await user.click(btn)
  await screen.findByRole('dialog')
  return user
}

const submit = (user: User) => user.click(screen.getByRole('button', { name: 'Create announcement' }))

async function fillMinimal(user: User) {
  await user.type(screen.getByLabelText('Title'), 'Planned DB work')
  await user.type(screen.getByLabelText('Body'), 'We will be down')
}

const utc = (local: string) => new Date(local).toISOString().replace(/\.\d{3}Z$/, 'Z')

describe('form', () => {
  it('creates an announcement to all pages with a UTC window and the notify flag', async () => {
    let body: Record<string, unknown> = {}
    let key: string | null = null
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        key = request.headers.get('Idempotency-Key')
        return HttpResponse.json(announcement(), { status: 201 })
      }),
    )
    const user = await openNew()
    await fillMinimal(user)
    await user.selectOptions(screen.getByLabelText('Severity'), 'critical')
    await user.click(screen.getByLabelText('Published'))
    await user.click(screen.getByLabelText('Notify when first published'))
    fireEvent.change(screen.getByLabelText('Starts (optional)'), { target: { value: '2026-12-08T10:00' } })
    fireEvent.change(screen.getByLabelText('Ends (optional)'), { target: { value: '2026-12-08T12:30' } })
    await submit(user)
    await waitFor(() => expect(body.title).toBe('Planned DB work'))
    expect(key).toBeTruthy()
    expect(body).toEqual({
      title: 'Planned DB work',
      body: 'We will be down',
      severity: 'critical',
      pages: 'all',
      published: true,
      notify: true,
      starts_at: utc('2026-12-08T10:00'),
      ends_at: utc('2026-12-08T12:30'),
    })
  })

  it('sends an empty window as null and defaults to a draft that does not notify', async () => {
    let body: Record<string, unknown> = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(announcement(), { status: 201 })
      }),
    )
    const user = await openNew()
    await fillMinimal(user)
    await submit(user)
    await waitFor(() => expect(body.title).toBe('Planned DB work'))
    expect(body).toMatchObject({ published: false, notify: false, severity: 'info', starts_at: null, ends_at: null })
  })

  it('sends the picked pages in the order they were picked', async () => {
    let body: Record<string, unknown> = {}
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(announcement(), { status: 201 })
      }),
    )
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByLabelText('Selected pages'))
    await user.click(await screen.findByLabelText('Beta status (beta)'))
    await user.click(screen.getByLabelText('Acme status (acme)'))
    await submit(user)
    await waitFor(() => expect(body.pages).toEqual([P2, P1]))
  })

  it('validates what the API validates, before the round trip', async () => {
    let posts = 0
    server.use(
      http.post(LIST, () => {
        posts++
        return HttpResponse.json(announcement(), { status: 201 })
      }),
    )
    const user = await openNew()
    await submit(user)
    expect(await screen.findByText('A title is required')).toBeInTheDocument()
    expect(screen.getByText('A body is required')).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'x'.repeat(121) } })
    fireEvent.change(screen.getByLabelText('Body'), { target: { value: 'y'.repeat(2001) } })
    await user.click(screen.getByLabelText('Selected pages'))
    fireEvent.change(screen.getByLabelText('Starts (optional)'), { target: { value: '2026-12-08T12:00' } })
    fireEvent.change(screen.getByLabelText('Ends (optional)'), { target: { value: '2026-12-08T10:00' } })
    await submit(user)
    expect(await screen.findByText('At most 120 characters')).toBeInTheDocument()
    expect(screen.getByText('At most 2000 characters')).toBeInTheDocument()
    expect(screen.getByText('Pick at least one page')).toBeInTheDocument()
    expect(screen.getByText('The end must be after the start')).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Ends (optional)'), { target: { value: '2028-12-08T10:00' } })
    await submit(user)
    expect(await screen.findByText('A window lasts at most 366 days')).toBeInTheDocument()
    expect(posts).toBe(0)
  })

  it('maps 422 paths: pages.N to the picked page row, title/body/starts_at/ends_at to fields, announcement to a notice', async () => {
    server.use(
      http.post(LIST, () =>
        problem(422, 'validation-failed', 'Validation failed', {
          errors: [
            { path: 'title', message: 'title refused' },
            { path: 'body', message: 'body refused' },
            { path: 'starts_at', message: 'starts refused' },
            { path: 'ends_at', message: 'ends refused' },
            { path: 'pages.0', message: 'not a live page' },
            { path: 'announcement', message: 'the announcement is 5000 bytes; at most 4096' },
          ],
        }),
      ),
    )
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByLabelText('Selected pages'))
    await user.click(await screen.findByLabelText('Beta status (beta)'))
    await user.click(screen.getByLabelText('Acme status (acme)'))
    fireEvent.change(screen.getByLabelText('Starts (optional)'), { target: { value: '2026-12-08T10:00' } })
    fireEvent.change(screen.getByLabelText('Ends (optional)'), { target: { value: '2026-12-08T12:00' } })
    await submit(user)
    expect(await screen.findByText('title refused')).toBeInTheDocument()
    const boxOf = (label: string) => screen.getByLabelText(label).closest<HTMLElement>('[data-slot="field"]')!
    expect(within(boxOf('Body')).getByText('body refused')).toBeInTheDocument()
    expect(within(boxOf('Starts (optional)')).getByText('starts refused')).toBeInTheDocument()
    expect(within(boxOf('Ends (optional)')).getByText('ends refused')).toBeInTheDocument()
    // pages.0 is the first page sent: Beta, picked first.
    expect(within(boxOf('Beta status (beta)')).getByText('not a live page')).toBeInTheDocument()
    expect(within(boxOf('Acme status (acme)')).queryByText('not a live page')).not.toBeInTheDocument()
    expect(within(screen.getByRole('alert')).getByText('the announcement is 5000 bytes; at most 4096')).toBeInTheDocument()
  })

  it('a 409 limit-reached is a calm notice', async () => {
    server.use(http.post(LIST, () => problem(409, 'limit-reached', 'Limit reached', { detail: 'An install has at most 500 announcements' })))
    const user = await openNew()
    await fillMinimal(user)
    await submit(user)
    const notice = await screen.findByRole('status')
    expect(within(notice).getByText('An install has at most 500 announcements')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('a listed page that no longer exists stays visible when editing, so it can be dropped', async () => {
    mockIncidentSession(WRITE)
    const P3 = '00000000-0000-0000-0000-0000000000b3'
    const doc = announcement({
      pages: [P1, P3],
      page_labels: [{ id: P1, slug: 'acme', title: 'Acme status' }],
      problems: [{ code: 'page-missing', path: 'pages.1', message: 'gone' }],
    })
    listOf(doc)
    server.use(http.get(ONE, () => HttpResponse.json(doc)))
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit Planned DB work' }))
    expect(await screen.findByLabelText('Acme status (acme)')).toBeChecked()
    expect(screen.getByLabelText('Missing page 00000000')).toBeChecked()
  })
})

describe('edit, expire and delete', () => {
  it('Edit prefills from a fresh read and sends PUT with If-Match from the opened version', async () => {
    mockIncidentSession(WRITE)
    listOf(announcement())
    let gets = 0
    let ifMatch: string | null = null
    let body: Record<string, unknown> = {}
    server.use(
      http.get(ONE, () => HttpResponse.json(announcement({ etag: ++gets > 1 ? E2 : E1, title: 'Fresh title' }))),
      http.put(ONE, async ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        body = (await request.json()) as typeof body
        return HttpResponse.json(announcement({ title: 'Renamed', etag: E2 }))
      }),
    )
    const { qc } = await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit Planned DB work' }))
    const title = await screen.findByLabelText('Title')
    expect(title).toHaveValue('Fresh title')
    expect(screen.getByLabelText('Body')).toHaveValue('Line one\nLine two')
    expect(screen.getByLabelText('Severity')).toHaveValue('warning')
    expect(screen.getByLabelText('All pages')).toBeChecked()
    expect(screen.getByLabelText('Published')).toBeChecked()
    expect(screen.getByLabelText('Starts (optional)')).not.toHaveValue('')
    await qc.refetchQueries({ queryKey: ['announcements', 'detail', A1] }) // a focus refetch while the form is open
    await user.clear(title)
    await user.type(title, 'Renamed')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(ifMatch).toBe(E1))
    expect(body).toMatchObject({ title: 'Renamed', pages: 'all', starts_at: '2026-12-07T08:00:00Z' })
  })

  it('a 412 shows the stale banner and Reload clears it', async () => {
    mockIncidentSession(WRITE)
    listOf(announcement())
    let puts = 0
    server.use(
      http.get(ONE, () => HttpResponse.json(announcement())),
      http.put(ONE, () => {
        puts++
        return problem(412, 'precondition-failed', 'Precondition failed')
      }),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit Planned DB work' }))
    await user.type(await screen.findByLabelText('Title'), ' x')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(await screen.findByText('This announcement changed elsewhere')).toBeInTheDocument()
    expect(puts).toBe(1)
    await user.click(screen.getByRole('button', { name: 'Reload' }))
    await waitFor(() => expect(screen.queryByText('This announcement changed elsewhere')).not.toBeInTheDocument())
  })

  it('Expire confirms, then POSTs with no If-Match', async () => {
    mockIncidentSession(WRITE)
    listOf(announcement({ etag: E1 }))
    let calls = 0
    let headers: Headers | null = null
    server.use(
      http.post(`${ONE}/expire`, ({ request }) => {
        calls++
        headers = request.headers
        return HttpResponse.json(announcement({ state: 'expired', etag: E2 }))
      }),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Expire Planned DB work' }))
    expect(calls).toBe(0)
    await user.click(await screen.findByRole('button', { name: 'Expire announcement' }))
    await waitFor(() => expect(calls).toBe(1))
    expect(headers!.has('If-Match')).toBe(false)
  })

  it('a 409 announcement-not-live is a calm notice and refreshes the list', async () => {
    mockIncidentSession(WRITE)
    let lists = 0
    server.use(
      http.get(LIST, () => {
        lists++
        return HttpResponse.json({ items: [announcement(lists > 1 ? { state: 'expired' } : {})] })
      }),
      http.post(`${ONE}/expire`, () => problem(409, 'announcement-not-live', 'Not live', { detail: 'The announcement is not live' })),
    )
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Expire Planned DB work' }))
    await user.click(await screen.findByRole('button', { name: 'Expire announcement' }))
    const notice = await screen.findByRole('status')
    expect(within(notice).getByText('The announcement is not live')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    await waitFor(() => expect(lists).toBeGreaterThan(1))
  })

  it('Expire is offered only while the API says scheduled or active', async () => {
    mockIncidentSession(WRITE)
    listOf(announcement({ title: 'Old one', state: 'expired' }), announcement({ id: A2, title: 'Draft one', state: 'draft', published: false }))
    await renderApp('/announcements')
    await screen.findByText('Old one')
    expect(screen.queryByRole('button', { name: /^Expire/ })).not.toBeInTheDocument()
  })

  it('Delete says it is final and sends If-Match from when the dialog opened', async () => {
    mockIncidentSession(WRITE)
    let lists = 0
    let ifMatch: string | null = null
    server.use(
      http.get(LIST, () => HttpResponse.json({ items: [announcement({ etag: ++lists > 1 ? E2 : E1 })] })),
      http.delete(ONE, ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return new HttpResponse(null, { status: 204 })
      }),
    )
    const { qc } = await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete Planned DB work' }))
    expect(await screen.findByText(/deletion is final/i)).toBeInTheDocument()
    await qc.refetchQueries({ queryKey: ['announcements', 'list'] })
    await user.click(screen.getByRole('button', { name: 'Delete announcement' }))
    await waitFor(() => expect(ifMatch).toBe(E1))
  })

  it('a 412 on delete shows the stale banner', async () => {
    mockIncidentSession(WRITE)
    listOf(announcement())
    server.use(http.delete(ONE, () => problem(412, 'precondition-failed', 'Precondition failed')))
    await renderApp('/announcements')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete Planned DB work' }))
    await user.click(await screen.findByRole('button', { name: 'Delete announcement' }))
    expect(await screen.findByText('This announcement changed elsewhere')).toBeInTheDocument()
  })
})

describe('on the status page detail', () => {
  const pageDoc = {
    id: P1,
    slug: 'acme',
    title: 'Acme status',
    description: '',
    public: true,
    uptime_days: 90,
    domains: [],
    sections: [{ name: 'Core', components: [] }],
    conflicts: [],
    problems: [],
    size: { bytes: 1, max_bytes: 4096 },
    urls: { path: '/acme', domains: [] },
    etag: E1,
    created_at: '2026-12-07T08:00:00Z',
    updated_at: '2026-12-07T09:00:00Z',
  }

  it('lists the announcements shown on the page, newest first, with a link to the filtered list', async () => {
    mockIncidentSession(READ)
    const urls: URL[] = []
    server.use(
      http.get(`${PAGES}/${P1}`, () => HttpResponse.json(pageDoc)),
      http.get(LIST, ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [announcement()] })
      }),
    )
    await renderApp(`/status-pages/${P1}`)
    expect(await screen.findByRole('heading', { name: 'Announcements on this page' })).toBeInTheDocument()
    expect(await screen.findByText('Planned DB work')).toBeInTheDocument()
    expect(screen.getByText('Active')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'All announcements for this page' })).toHaveAttribute('href', `/announcements?page=${P1}`)
    const q = urls[0].searchParams
    expect(q.get('page')).toBe(P1)
    expect(q.get('order')).toBe('newest')
    expect(Number(q.get('limit'))).toBeLessThanOrEqual(10)
  })

  it('is absent, and requests nothing, without announcements:read', async () => {
    mockIncidentSession(['status_pages:read'])
    let calls = 0
    server.use(
      http.get(`${PAGES}/${P1}`, () => HttpResponse.json(pageDoc)),
      http.get(LIST, () => {
        calls++
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp(`/status-pages/${P1}`)
    await screen.findByRole('heading', { name: 'Acme status' })
    expect(screen.queryByRole('heading', { name: 'Announcements on this page' })).not.toBeInTheDocument()
    expect(calls).toBe(0)
  })

  it('deleting a status page refreshes announcement views (their problems may change)', async () => {
    mockIncidentSession(['status_pages:read', 'status_pages:write', 'announcements:read'])
    let lists = 0
    server.use(
      http.get(`${PAGES}/${P1}`, () => HttpResponse.json(pageDoc)),
      http.delete(`${PAGES}/${P1}`, () => new HttpResponse(null, { status: 204 })),
      http.get(LIST, () => {
        lists++
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp(`/status-pages/${P1}`)
    const user = userEvent.setup()
    await screen.findByRole('heading', { name: 'Announcements on this page' })
    await waitFor(() => expect(lists).toBeGreaterThan(0))
    const before = lists
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    await user.click(await screen.findByRole('button', { name: 'Delete status page' }))
    await waitFor(() => expect(lists).toBeGreaterThan(before))
  })
})
