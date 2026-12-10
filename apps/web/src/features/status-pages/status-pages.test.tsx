import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { M1, M2, mockIncidentSession, mockMonitorNames } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { validateStatusPageSearch } from './search'

const P1 = '00000000-0000-0000-0000-0000000000b1'
const P2 = '00000000-0000-0000-0000-0000000000b2'
const E1 = '00000000-0000-0000-0000-0000000000f1'
const E2 = '00000000-0000-0000-0000-0000000000f2'
const READ = ['status_pages:read', 'monitors:read']
const WRITE = ['status_pages:read', 'status_pages:write', 'monitors:read']
const LIST = '/api/v1/status-pages'
const ONE = `/api/v1/status-pages/${P1}`

const component = (over: object = {}) => ({
  id: '0123456789abcdef',
  monitor_id: M1,
  monitor_missing: false,
  monitor_name: 'checkout-api',
  name: 'Checkout',
  ...over,
})

const page = (over: object = {}) => ({
  id: P1,
  slug: 'acme',
  title: 'Acme status',
  description: 'Line one\nLine two',
  home_url: 'https://acme.example.com',
  public: true,
  uptime_days: 30,
  domains: ['status.acme.example.com'],
  sections: [{ name: 'Core', components: [component()] }],
  conflicts: [],
  problems: [],
  size: { bytes: 812, max_bytes: 4096 },
  urls: { path: '/acme', domains: ['https://status.acme.example.com/'] },
  live: null,
  etag: E1,
  created_at: '2026-12-07T08:00:00Z',
  updated_at: '2026-12-07T09:00:00Z',
  ...over,
})

const item = (over: object = {}) => ({
  id: P1,
  slug: 'acme',
  title: 'Acme status',
  public: true,
  domains: ['status.acme.example.com'],
  sections: 2,
  components: 5,
  conflicted: false,
  problems: 0,
  live: null,
  urls: { path: '/acme', domains: ['https://status.acme.example.com/'] },
  etag: E1,
  updated_at: '2026-12-07T09:00:00Z',
  ...over,
})

const BY_OVERALL = { operational: 3, degraded: 1, partial_outage: 0, major_outage: 2, maintenance: 0, unknown: 1 }
const SUMMARY = { total: 7, published: 4, drafts: 3, conflicted: 2, with_problems: 1, max: 200, by_overall: BY_OVERALL }

const PUBLIC = {
  page: { slug: 'acme', title: 'Acme status', description: null, home_url: null, uptime_days: 30 },
  overall: 'operational',
  sections: [{ name: 'Core', state: 'operational', components: [{ id: '0123456789abcdef', name: 'Checkout', state: 'operational' }] }],
  incidents: { active: [], recent: [] },
  maintenance: { active: [], upcoming: [] },
  announcements: [],
  status_etag: '0123456789abcdef',
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  mockMonitorNames()
  server.use(
    http.get(`${LIST}/summary`, () => HttpResponse.json(SUMMARY)),
    http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)),
  )
})

describe('validated search', () => {
  it('keeps recognised values and drops junk', () => {
    expect(validateStatusPageSearch({ public: true, conflicted: 'false', q: ' ops ', sort: 'title', order: 'desc' })).toEqual({
      public: true,
      conflicted: false,
      q: 'ops',
      sort: 'title',
      order: 'desc',
    })
    expect(validateStatusPageSearch({ public: 'maybe', conflicted: 3, q: '', sort: 'bogus', order: 'up', x: 1 })).toEqual({})
    expect(validateStatusPageSearch({ q: 'x'.repeat(101) })).toEqual({})
  })
})

describe('list', () => {
  it('sends the filters, sort and order from the URL and drops junk', async () => {
    mockIncidentSession(READ)
    const urls: URL[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        urls.push(new URL(request.url))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/status-pages?public=true&conflicted=false&q=ops&sort=title&order=desc&junk=1')
    await waitFor(() => expect(urls.length).toBeGreaterThan(0))
    const q = urls[0].searchParams
    expect(q.get('public')).toBe('true')
    expect(q.get('conflicted')).toBe('false')
    expect(q.get('q')).toBe('ops')
    expect(q.get('sort')).toBe('title')
    expect(q.get('order')).toBe('desc')
    expect(q.has('junk')).toBe(false)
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
    await renderApp('/status-pages?public=maybe&sort=bogus&order=up&q=')
    await waitFor(() => expect(urls.length).toBeGreaterThan(0))
    for (const k of ['public', 'conflicted', 'sort', 'order', 'q']) expect(urls[0].searchParams.has(k)).toBe(false)
  })

  it('shows the columns the API gives, with draft and conflicted badges', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(LIST, () =>
        HttpResponse.json({
          items: [
            item(),
            item({ id: P2, slug: 'beta', title: 'Beta', public: false, domains: [], sections: 1, components: 1, conflicted: true, problems: 3 }),
          ],
        }),
      ),
    )
    await renderApp('/status-pages')
    expect(await screen.findByRole('link', { name: 'acme' })).toHaveAttribute('href', `/status-pages/${P1}`)
    for (const h of ['Slug', 'Title', 'Status', 'Domains', 'Sections', 'Components', 'Conflicted', 'Problems', 'Updated']) {
      expect(screen.getByRole('columnheader', { name: h })).toBeInTheDocument()
    }
    const table = screen.getByRole('table')
    expect(within(table).getByText('Published')).toBeInTheDocument()
    expect(within(table).getByText('Draft')).toBeInTheDocument()
    expect(within(table).getByText('status.acme.example.com')).toBeInTheDocument()
    expect(within(table).getByText('Conflicted', { selector: 'span' })).toBeInTheDocument()
    expect(within(table).getByText('5')).toBeInTheDocument()
    expect(within(table).getByText('3')).toBeInTheDocument()
  })

  it('the summary strip shows exactly the API numbers', async () => {
    mockIncidentSession(READ)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [item()] })))
    await renderApp('/status-pages')
    expect(await screen.findByTestId('sp-total')).toHaveTextContent('7')
    expect(screen.getByTestId('sp-published')).toHaveTextContent('4')
    expect(screen.getByTestId('sp-drafts')).toHaveTextContent('3')
    expect(screen.getByTestId('sp-conflicted')).toHaveTextContent('2')
    expect(screen.getByTestId('sp-problems')).toHaveTextContent('1')
    expect(screen.getByTestId('sp-max')).toHaveTextContent('200')
  })
})

describe('scope gating', () => {
  it('a reader sees no write actions', async () => {
    mockIncidentSession(READ)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
    await renderApp('/status-pages')
    await screen.findByText('No status pages yet.')
    await screen.findByTestId('sp-total')
    expect(screen.queryByRole('button', { name: 'New status page' })).not.toBeInTheDocument()
  })

  it('a writer sees New status page', async () => {
    mockIncidentSession(WRITE)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
    await renderApp('/status-pages')
    expect(await screen.findByRole('button', { name: 'New status page' })).toBeInTheDocument()
    await screen.findByTestId('sp-total')
  })

  it('without status_pages:read nothing is requested', async () => {
    mockIncidentSession(['monitors:read'])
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
      http.get(ONE, () => {
        calls++
        return HttpResponse.json(page())
      }),
    )
    const first = await renderApp('/status-pages')
    expect(await screen.findByText(/status_pages:read/)).toBeInTheDocument()
    first.unmount()
    await renderApp(`/status-pages/${P1}`)
    expect(await screen.findByText(/status_pages:read/)).toBeInTheDocument()
    expect(calls).toBe(0)
  })

  it('a reader sees no Edit or Delete on the detail', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page())))
    await renderApp(`/status-pages/${P1}`)
    await screen.findByRole('heading', { name: 'Acme status' })
    expect(screen.queryByRole('button', { name: 'Edit' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Delete' })).not.toBeInTheDocument()
  })
})

describe('detail', () => {
  it('shows fields, urls, size, sections and components as the API gives them', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(ONE, () =>
        HttpResponse.json(
          page({
            sections: [
              {
                name: 'Core',
                components: [
                  component(),
                  component({ id: '1111111111111111', monitor_id: M2, monitor_name: null, name: 'Hidden one' }),
                  component({ id: '2222222222222222', monitor_id: '00000000-0000-0000-0000-0000000000a9', monitor_missing: true, monitor_name: null, name: 'Gone one' }),
                ],
              },
            ],
          }),
        ),
      ),
    )
    await renderApp(`/status-pages/${P1}`)
    expect(await screen.findByRole('heading', { name: 'Acme status' })).toBeInTheDocument()
    expect(screen.getByText('Published')).toBeInTheDocument()
    expect(screen.getByText('812 of 4096 bytes')).toBeInTheDocument()
    expect(screen.getByText('/acme')).toBeInTheDocument()
    expect(screen.getByText('https://status.acme.example.com/')).toBeInTheDocument()
    expect(screen.getByText(/Line one/)).toBeInTheDocument()
    expect(screen.getByText('Core')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'checkout-api' })).toHaveAttribute('href', `/monitors/${M1}`)
    expect(screen.getByText('Hidden one')).toBeInTheDocument()
    // With monitors:read a null name is an unnamed monitor: a short-id link. Missing comes first.
    expect(screen.getByRole('link', { name: '00000000' })).toHaveAttribute('href', `/monitors/${M2}`)
    expect(screen.queryByText('not visible')).not.toBeInTheDocument()
    expect(screen.getByText('monitor missing')).toBeInTheDocument()
  })

  it('without monitors:read a null monitor_name is "not visible"', async () => {
    mockIncidentSession(['status_pages:read'])
    server.use(
      http.get(ONE, () => HttpResponse.json(page({ sections: [{ name: 'Core', components: [component({ monitor_name: null })] }] }))),
    )
    await renderApp(`/status-pages/${P1}`)
    expect(await screen.findByText('not visible')).toBeInTheDocument()
  })

  it('shows conflicts with a link to the owner page, and problems', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(ONE, () =>
        HttpResponse.json(
          page({
            public: false,
            conflicts: [{ field: 'slug', value: 'acme', owner_id: P2 }],
            problems: [{ code: 'monitor-missing', path: 'sections.0.components.0.monitor_id', message: 'The monitor is gone' }],
          }),
        ),
      ),
    )
    await renderApp(`/status-pages/${P1}`)
    expect(await screen.findByText('Draft')).toBeInTheDocument()
    expect(screen.getByText(/loses its slug/)).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'the page that owns it' })).toHaveAttribute('href', `/status-pages/${P2}`)
    expect(screen.getByText('The monitor is gone')).toBeInTheDocument()
    expect(screen.getByText('sections.0.components.0.monitor_id')).toBeInTheDocument()
  })
})

// ---- the form -------------------------------------------------------------------------------------------------

type User = ReturnType<typeof userEvent.setup>

async function openNew() {
  mockIncidentSession(WRITE)
  server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
  await renderApp('/status-pages')
  const user = userEvent.setup()
  await user.click(await screen.findByRole('button', { name: 'New status page' }))
  await screen.findByRole('dialog')
  return user
}

const create = (user: User) => user.click(screen.getByRole('button', { name: 'Create status page' }))

async function fillMinimal(user: User, over: { slug?: string } = {}) {
  await user.type(screen.getByLabelText('Slug'), over.slug ?? 'acme')
  await user.type(screen.getByLabelText('Title'), 'Acme status')
  await user.type(screen.getByLabelText('Section 1 name'), 'Core')
  await user.selectOptions(screen.getByLabelText('Section 1 component 1 monitor'), M1)
}

describe('form', () => {
  it('creates a page and sends the spec', async () => {
    let body: Record<string, unknown> = {}
    let key: string | null = null
    server.use(
      http.post(LIST, async ({ request }) => {
        body = (await request.json()) as typeof body
        key = request.headers.get('Idempotency-Key')
        return HttpResponse.json(page(), { status: 201 })
      }),
    )
    const user = await openNew()
    await fillMinimal(user)
    // The display name defaults to the monitor's name when empty.
    expect(screen.getByLabelText('Section 1 component 1 name')).toHaveValue('checkout-api')
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 1'), 'Status.Acme.example.com')
    await create(user)
    await waitFor(() => expect(body.slug).toBe('acme'))
    expect(key).toBeTruthy()
    expect(body).toMatchObject({
      slug: 'acme',
      title: 'Acme status',
      public: false,
      domains: ['Status.Acme.example.com'],
      sections: [{ name: 'Core', components: [{ monitor_id: M1, name: 'checkout-api' }] }],
    })
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('mirrors the limits before sending', async () => {
    let posts = 0
    server.use(
      http.post(LIST, () => {
        posts++
        return HttpResponse.json(page(), { status: 201 })
      }),
    )
    const user = await openNew()
    await user.type(screen.getByLabelText('Slug'), 'admin')
    await user.type(screen.getByLabelText('Home URL'), 'ftp://x.example.com')
    await user.clear(screen.getByLabelText('Uptime days'))
    await user.type(screen.getByLabelText('Uptime days'), '91')
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 1'), 'localhost')
    await create(user)
    expect(await screen.findByText('That slug is reserved')).toBeInTheDocument()
    expect(screen.getByText('A title is required')).toBeInTheDocument()
    expect(screen.getByText('The URL must start with http:// or https://')).toBeInTheDocument()
    expect(screen.getByText('Between 0 and 90')).toBeInTheDocument()
    expect(screen.getByText('Not a valid hostname')).toBeInTheDocument()
    expect(screen.getByText('Give the section a name')).toBeInTheDocument()
    expect(screen.getByText('Pick a monitor')).toBeInTheDocument()
    expect(posts).toBe(0)
  })

  it('refuses the same monitor twice on a page', async () => {
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByRole('button', { name: 'Add component to section 1' }))
    await user.selectOptions(screen.getByLabelText('Section 1 component 2 monitor'), M1)
    await create(user)
    expect(await screen.findByText('Each monitor can appear once on a page')).toBeInTheDocument()
  })

  it('limits domains to five', async () => {
    const user = await openNew()
    for (let i = 0; i < 5; i++) await user.click(screen.getByRole('button', { name: 'Add domain' }))
    expect(screen.getAllByLabelText(/^Domain \d$/)).toHaveLength(5)
    expect(screen.getByRole('button', { name: 'Add domain' })).toBeDisabled()
  })

  it('maps 422 nested paths onto the right fields, after a reorder too', async () => {
    server.use(
      http.post(LIST, () =>
        problem(422, 'validation-failed', 'Validation failed', {
          errors: [
            { path: 'title', message: 'title too long' },
            { path: 'domains.0', message: 'bad host' },
            { path: 'sections.0.components.0.name', message: 'name taken here' },
            { path: 'sections.1.name', message: 'section name clash' },
            { path: 'sections.1.components.0.monitor_id', message: 'monitor not live' },
            { path: 'page', message: 'the page is 5000 bytes; at most 4096' },
          ],
        }),
      ),
    )
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 1'), 'a.example.com')
    await user.click(screen.getByRole('button', { name: 'Add section' }))
    await user.type(screen.getByLabelText('Section 2 name'), 'Second')
    await user.selectOptions(screen.getByLabelText('Section 2 component 1 monitor'), M2)
    // Reorder: the second section moves to the top, so the server's section 0 is "Second".
    await user.click(screen.getByRole('button', { name: 'Move section 2 up' }))
    expect(screen.getByLabelText('Section 1 name')).toHaveValue('Second')
    await create(user)
    expect(await screen.findByText('title too long')).toBeInTheDocument()
    const boxOf = (label: string) => screen.getByLabelText(label).closest<HTMLElement>('[data-slot="field"]')!
    expect(within(boxOf('Domain 1')).getByText('bad host')).toBeInTheDocument()
    expect(within(screen.getByRole('alert')).getByText('the page is 5000 bytes; at most 4096')).toBeInTheDocument()
    expect(screen.getByText('Some fields need attention: see above.')).toBeInTheDocument()
    expect(screen.getByLabelText('Title')).toHaveFocus()
    expect(within(boxOf('Section 1 component 1 name')).getByText('name taken here')).toBeInTheDocument()
    expect(within(boxOf('Section 2 name')).getByText('section name clash')).toBeInTheDocument()
    expect(within(boxOf('Section 2 component 1 monitor')).getByText('monitor not live')).toBeInTheDocument()
    expect(screen.getByLabelText('Section 1 name')).toHaveValue('Second')
    expect(screen.getByLabelText('Section 2 name')).toHaveValue('Core')
  })

  it('maps 422 onto the right component after a component reorder', async () => {
    server.use(
      http.post(LIST, () =>
        problem(422, 'validation-failed', 'Validation failed', {
          errors: [{ path: 'sections.0.components.0.name', message: 'first component clash' }],
        }),
      ),
    )
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByRole('button', { name: 'Add component to section 1' }))
    await user.selectOptions(screen.getByLabelText('Section 1 component 2 monitor'), M2)
    await user.click(screen.getByRole('button', { name: 'Move component 2 of section 1 up' }))
    expect(screen.getByLabelText('Section 1 component 1 name')).toHaveValue('search-api')
    await create(user)
    const msg = await screen.findByText('first component clash')
    expect(msg.closest('[data-slot="field"]')).toContainElement(screen.getByLabelText('Section 1 component 1 name'))
    expect(screen.getByLabelText('Section 1 component 1 name')).toHaveFocus()
  })

  it('disables the whole form while a save is in flight', async () => {
    server.use(
      http.post(LIST, async () => {
        await new Promise((r) => setTimeout(r, 200))
        return HttpResponse.json(page(), { status: 201 })
      }),
    )
    const user = await openNew()
    await fillMinimal(user)
    await create(user)
    await waitFor(() => expect(screen.getByLabelText('Title')).toBeDisabled())
    expect(screen.getByRole('button', { name: 'Move section 1 down' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Add section' })).toBeDisabled()
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  })

  it('hints that a blank uptime means 90', async () => {
    await openNew()
    expect(screen.getByText(/Leave blank for the default of 90/)).toBeInTheDocument()
  })

  it('a 409 slug-taken shows its detail on the slug field', async () => {
    server.use(
      http.post(LIST, () => problem(409, 'slug-taken', 'Slug taken', { detail: 'the slug "acme" is taken by another page' })),
    )
    const user = await openNew()
    await fillMinimal(user)
    await create(user)
    const slug = screen.getByLabelText('Slug').closest<HTMLElement>('[data-slot="field"]')!
    expect(await within(slug).findByText('the slug "acme" is taken by another page')).toBeInTheDocument()
  })

  it.each([
    ['a.example.com', 'aa.example.com', 'aa.example.com'],
    ['status.example.com', 'example.com', 'example.com'],
    ['example.com', 'status.example.com', 'status.example.com'],
  ])('a domain-taken for rows %s and %s names only the whole-name row', async (first, second, taken) => {
    server.use(
      http.post(LIST, () => problem(409, 'domain-taken', 'Domain taken', { detail: `the domain ${taken} is taken by another page` })),
    )
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 1'), first)
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 2'), second)
    await create(user)
    const rows = [1, 2].map((n) => screen.getByLabelText(`Domain ${n}`).closest<HTMLElement>('[data-slot="field"]')!)
    const hit = [first, second].indexOf(taken)
    await within(rows[hit]).findByText(/is taken by another page/)
    expect(within(rows[1 - hit]).queryByText(/is taken/)).not.toBeInTheDocument()
  })

  it('a 409 domain-taken shows its detail on the domain field', async () => {
    server.use(
      http.post(LIST, () => problem(409, 'domain-taken', 'Domain taken', { detail: 'the domain b.example.com is taken by another page' })),
    )
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 1'), 'a.example.com')
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 2'), 'b.example.com')
    await create(user)
    const d2 = screen.getByLabelText('Domain 2').closest<HTMLElement>('[data-slot="field"]')!
    expect(await within(d2).findByText('the domain b.example.com is taken by another page')).toBeInTheDocument()
    const d1 = screen.getByLabelText('Domain 1').closest<HTMLElement>('[data-slot="field"]')!
    expect(within(d1).queryByText(/is taken/)).not.toBeInTheDocument()
  })

  it('a 409 limit-reached is a calm notice', async () => {
    server.use(
      http.post(LIST, () => problem(409, 'limit-reached', 'Limit reached', { detail: 'An install has at most 200 status pages' })),
    )
    const user = await openNew()
    await fillMinimal(user)
    await create(user)
    const notice = await screen.findByRole('status')
    expect(within(notice).getByText('An install has at most 200 status pages')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('can reorder and remove sections', async () => {
    const user = await openNew()
    await fillMinimal(user)
    await user.click(screen.getByRole('button', { name: 'Add section' }))
    await user.type(screen.getByLabelText('Section 2 name'), 'Second')
    await user.click(screen.getByRole('button', { name: 'Move section 1 down' }))
    expect(screen.getByLabelText('Section 1 name')).toHaveValue('Second')
    await user.click(screen.getByRole('button', { name: 'Remove section 1' }))
    expect(screen.getByLabelText('Section 1 name')).toHaveValue('Core')
    expect(screen.queryByLabelText('Section 2 name')).not.toBeInTheDocument()
    // The last section can't be removed.
    expect(screen.getByRole('button', { name: 'Remove section 1' })).toBeDisabled()
  })
})

describe('writer without monitors:read', () => {
  it('sees a note instead of New, and nothing pages through monitors', async () => {
    mockIncidentSession(['status_pages:read', 'status_pages:write'])
    let monitorCalls = 0
    server.use(
      http.get(LIST, () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/monitors', () => {
        monitorCalls++
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/status-pages')
    expect(await screen.findByText(/Editing needs monitors:read to pick monitors/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'New status page' })).not.toBeInTheDocument()
    expect(monitorCalls).toBe(0)
  })

  it('on the detail: a note, no Edit, but Delete stays', async () => {
    mockIncidentSession(['status_pages:read', 'status_pages:write'])
    server.use(http.get(ONE, () => HttpResponse.json(page())))
    await renderApp(`/status-pages/${P1}`)
    expect(await screen.findByText(/Editing needs monitors:read to pick monitors/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Delete' })).toBeInTheDocument()
  })

  it('a failed monitor list shows the note with a retry, and the retry enables New', async () => {
    mockIncidentSession(WRITE)
    let calls = 0
    server.use(
      http.get(LIST, () => HttpResponse.json({ items: [] })),
      http.get('/api/v1/monitors', () => (++calls === 1 ? problem(503, 'unavailable', 'Unavailable') : HttpResponse.json({ items: [] }))),
    )
    await renderApp('/status-pages')
    const user = userEvent.setup()
    expect(await screen.findByText(/Couldn’t load the monitor list/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'New status page' })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(screen.getByRole('button', { name: 'New status page' })).toBeEnabled())
  })
})

describe('edit and delete', () => {
  it('Edit prefills and sends PUT with If-Match from the opened version', async () => {
    mockIncidentSession(WRITE)
    let gets = 0
    let ifMatch: string | null = null
    let body: Record<string, unknown> = {}
    server.use(
      http.get(ONE, () => HttpResponse.json(page({ etag: ++gets > 1 ? E2 : E1 }))),
      http.put(ONE, async ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        body = (await request.json()) as typeof body
        return HttpResponse.json(page({ title: 'Renamed', etag: E2 }))
      }),
    )
    const { qc } = await renderApp(`/status-pages/${P1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    const title = await screen.findByLabelText('Title')
    expect(title).toHaveValue('Acme status')
    expect(screen.getByLabelText('Slug')).toHaveValue('acme')
    expect(screen.getByLabelText('Uptime days')).toHaveValue(30)
    expect(screen.getByLabelText('Domain 1')).toHaveValue('status.acme.example.com')
    expect(screen.getByLabelText('Section 1 component 1 name')).toHaveValue('Checkout')
    await qc.refetchQueries({ queryKey: ['status-pages', 'detail', P1] }) // a focus refetch while the form is open
    await user.clear(title)
    await user.type(title, 'Renamed')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(ifMatch).toBe(E1))
    expect(body).toMatchObject({ title: 'Renamed', slug: 'acme', uptime_days: 30 })
  })

  it('a 412 shows the stale banner and Reload brings the latest', async () => {
    mockIncidentSession(WRITE)
    let gets = 0
    let puts = 0
    server.use(
      http.get(ONE, () => HttpResponse.json(page(++gets > 1 ? { title: 'Theirs', etag: E2 } : {}))),
      http.put(ONE, () => {
        puts++
        return problem(412, 'precondition-failed', 'Precondition failed')
      }),
    )
    await renderApp(`/status-pages/${P1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    await user.type(await screen.findByLabelText('Title'), ' x')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(await screen.findByText('This status page changed elsewhere')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Reload' }))
    expect(await screen.findByRole('heading', { name: 'Theirs' })).toBeInTheDocument()
    expect(screen.queryByText('This status page changed elsewhere')).not.toBeInTheDocument()
    expect(puts).toBe(1)
  })

  it('Delete says it is final, sends If-Match from when the dialog opened, and returns to the list', async () => {
    mockIncidentSession(WRITE)
    let gets = 0
    let ifMatch: string | null = null
    server.use(
      http.get(ONE, () => HttpResponse.json(page({ etag: ++gets > 1 ? E2 : E1 }))),
      http.delete(ONE, ({ request }) => {
        ifMatch = request.headers.get('If-Match')
        return new HttpResponse(null, { status: 204 })
      }),
      http.get(LIST, () => HttpResponse.json({ items: [] })),
    )
    const { router, qc } = await renderApp(`/status-pages/${P1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    expect(await screen.findByText(/deletion is final/i)).toBeInTheDocument()
    await qc.refetchQueries({ queryKey: ['status-pages', 'detail', P1] })
    await user.click(screen.getByRole('button', { name: 'Delete status page' }))
    await waitFor(() => expect(ifMatch).toBe(E1))
    await waitFor(() => expect(router.state.location.pathname).toBe('/status-pages'))
  })

  it('a 412 on delete shows the stale banner', async () => {
    mockIncidentSession(WRITE)
    server.use(
      http.get(ONE, () => HttpResponse.json(page())),
      http.delete(ONE, () => problem(412, 'precondition-failed', 'Precondition failed')),
    )
    await renderApp(`/status-pages/${P1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Delete' }))
    await user.click(await screen.findByRole('button', { name: 'Delete status page' }))
    expect(await screen.findByText('This status page changed elsewhere')).toBeInTheDocument()
  })
})
