import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { M1, mockIncidentSession, mockMonitorNames } from '../../../test/incidents'
import { problem } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { setLivePollingForTests } from './queries'
import { validateStatusPageSearch } from './search'

const P1 = '00000000-0000-0000-0000-0000000000b1'
const P2 = '00000000-0000-0000-0000-0000000000b2'
const E1 = '00000000-0000-0000-0000-0000000000f1'
const READ = ['status_pages:read', 'monitors:read']
const WRITE = ['status_pages:read', 'status_pages:write', 'monitors:read']
const LIST = '/api/v1/status-pages'
const ONE = `${LIST}/${P1}`

const LIVE = {
  // Disagrees with any derivation from the counts: the console must show the API's word.
  overall: 'maintenance',
  components: { operational: 4, degraded: 3, outage: 2, maintenance: 1, unknown: 6 },
  active_incidents: 7,
  active_maintenance: 8,
  upcoming_maintenance: 9,
  active_announcements: 5,
  status_etag: 'aaaaaaaaaaaaaaaa',
  summary_etag: 'W/"abc"',
}

const page = (over: object = {}) => ({
  id: P1,
  slug: 'acme',
  title: 'Acme status',
  description: '',
  home_url: null,
  public: true,
  uptime_days: 30,
  domains: ['status.acme.example.com'],
  sections: [
    {
      name: 'Core',
      components: [{ id: '0123456789abcdef', monitor_id: M1, monitor_missing: false, monitor_name: 'checkout-api', name: 'Checkout' }],
    },
  ],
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
  domains: [],
  sections: 1,
  components: 1,
  conflicted: false,
  problems: 0,
  live: null,
  urls: { path: '/acme', domains: [] },
  etag: E1,
  updated_at: '2026-12-07T09:00:00Z',
  ...over,
})

const BY_OVERALL = { operational: 11, degraded: 12, partial_outage: 13, major_outage: 14, maintenance: 15, unknown: 16 }
const SUMMARY = { total: 7, published: 4, drafts: 3, conflicted: 2, with_problems: 1, max: 200, by_overall: BY_OVERALL }

const upd = { at: '2026-12-07T09:30:00Z', message: 'We are on it <b>now</b>', status: 'investigating' }
const PUBLIC = {
  page: { slug: 'acme', title: 'Acme public title', description: 'Line <u>one</u>\nLine two', home_url: 'https://acme.example.com/<x>', uptime_days: 45 },
  // Disagrees with its worst section (degraded): the console must show the API's word.
  overall: 'operational',
  sections: [
    {
      name: 'Core',
      state: 'degraded',
      components: [
        { id: '0123456789abcdef', name: 'Checkout', state: 'degraded', uptime: { days: [], percent: 99.5 } },
        { id: '1123456789abcdef', name: 'Search', state: 'operational' },
      ],
    },
  ],
  incidents: {
    active: [
      {
        id: P2,
        title: 'Checkout is slow',
        components: ['Checkout'],
        impact: 'minor',
        resolved_at: null,
        started_at: '2026-12-07T09:00:00Z',
        status: 'investigating',
        updates: [upd],
      },
    ],
    recent: [],
  },
  maintenance: {
    active: [
      { id: P2, title: 'DB upgrade', components: ['Search'], phase: 'in_progress', starts_at: '2026-12-07T08:00:00Z', ends_at: '2026-12-07T10:00:00Z', updates: [] },
    ],
    upcoming: [
      { id: P1, title: 'Network window', components: [], phase: 'scheduled', starts_at: '2026-12-08T08:00:00Z', ends_at: '2026-12-08T09:00:00Z', updates: [] },
    ],
  },
  announcements: [
    { id: P2, title: 'Holiday hours', body: 'Reduced <i>support</i>', severity: 'info', starts_at: '2026-12-07T06:00:00Z', ends_at: '2026-12-09T06:00:00Z', updated_at: '2026-12-07T09:00:00Z' },
  ],
  status_etag: '0123456789abcdef',
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  mockMonitorNames()
  server.use(http.get(`${LIST}/summary`, () => HttpResponse.json(SUMMARY)))
})

describe('live on the list', () => {
  it('shows the API overall state, and "not computed yet" for null', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(LIST, () =>
        HttpResponse.json({ items: [item({ live: LIVE }), item({ id: P2, slug: 'beta', title: 'Beta', live: null })] }),
      ),
    )
    await renderApp('/status-pages')
    await screen.findByRole('link', { name: 'acme' })
    const table = screen.getByRole('table')
    expect(screen.getByRole('columnheader', { name: 'Overall' })).toBeInTheDocument()
    expect(within(table).getByText('maintenance')).toBeInTheDocument()
    expect(within(table).getByText('Computing…')).toBeInTheDocument()
  })
})

describe('by_overall and the overall filter', () => {
  it('the summary strip shows the API by_overall counts', async () => {
    mockIncidentSession(READ)
    server.use(http.get(LIST, () => HttpResponse.json({ items: [] })))
    await renderApp('/status-pages')
    for (const [k, v] of Object.entries(BY_OVERALL)) expect(await screen.findByTestId(`sp-overall-${k}`)).toHaveTextContent(String(v))
  })

  it('validates overall against the enum', () => {
    expect(validateStatusPageSearch({ overall: 'major_outage' })).toEqual({ overall: 'major_outage' })
    expect(validateStatusPageSearch({ overall: 'on_fire' })).toEqual({})
  })

  it('sends overall from the URL and refetches when the filter changes', async () => {
    mockIncidentSession(READ)
    const seen: (string | null)[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        seen.push(new URL(request.url).searchParams.get('overall'))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/status-pages?overall=degraded')
    await waitFor(() => expect(seen).toContain('degraded'))
    expect(screen.getByLabelText('Overall')).toHaveValue('degraded')
    await userEvent.setup().selectOptions(screen.getByLabelText('Overall'), 'unknown')
    await waitFor(() => expect(seen).toContain('unknown'))
  })

  it('drops an unknown overall from the request', async () => {
    mockIncidentSession(READ)
    const seen: URL[] = []
    server.use(
      http.get(LIST, ({ request }) => {
        seen.push(new URL(request.url))
        return HttpResponse.json({ items: [] })
      }),
    )
    await renderApp('/status-pages?overall=on_fire')
    await waitFor(() => expect(seen.length).toBeGreaterThan(0))
    expect(seen[0].searchParams.has('overall')).toBe(false)
  })
})

describe('live on the detail', () => {
  it('shows the overall state, counts by state and active items', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(ONE, () => HttpResponse.json(page({ live: LIVE }))),
      http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)),
    )
    await renderApp(`/status-pages/${P1}`)
    const live = await screen.findByRole('region', { name: 'Live state' })
    expect(within(live).getByText('maintenance')).toBeInTheDocument()
    expect(within(live).getByTestId('live-components-outage')).toHaveTextContent('2')
    expect(within(live).getByTestId('live-components-degraded')).toHaveTextContent('3')
    expect(within(live).getByTestId('live-components-operational')).toHaveTextContent('4')
    expect(within(live).getByTestId('live-components-maintenance')).toHaveTextContent('1')
    expect(within(live).getByTestId('live-components-unknown')).toHaveTextContent('6')
    expect(within(live).getByTestId('live-incidents')).toHaveTextContent('7')
    expect(within(live).getByTestId('live-maintenance-active')).toHaveTextContent('8')
    expect(within(live).getByTestId('live-maintenance-upcoming')).toHaveTextContent('9')
    expect(within(live).getByTestId('live-announcements')).toHaveTextContent('5')
  })

  it('says "Computing…" when live is null', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page({ live: null }))), http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)))
    await renderApp(`/status-pages/${P1}`)
    const live = await screen.findByRole('region', { name: 'Live state' })
    expect(within(live).getByText(/Computing…/)).toBeInTheDocument()
    expect(within(live).getByTitle("The board hasn't computed this version yet")).toBeInTheDocument()
    expect(within(live).queryByTestId('live-incidents')).not.toBeInTheDocument()
  })
})

describe('preview section', () => {
  it('renders the PublicSummary read-only, with text as text', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page())), http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)))
    await renderApp(`/status-pages/${P1}`)
    const sec = await screen.findByRole('region', { name: 'What the public page shows now (preview)' })
    expect(await within(sec).findByText('Checkout is slow')).toBeInTheDocument()
    expect(within(sec).getByText('Search')).toBeInTheDocument()
    expect(within(sec).getByText('DB upgrade')).toBeInTheDocument()
    expect(within(sec).getByText('Network window')).toBeInTheDocument()
    expect(within(sec).getByText('Holiday hours')).toBeInTheDocument()
    // markup in operator text stays text
    expect(within(sec).getByText('Reduced <i>support</i>')).toBeInTheDocument()
    expect(within(sec).getByText(/We are on it <b>now<\/b>/)).toBeInTheDocument()
    expect(sec.querySelector('b, i')).toBeNull()
    expect(within(sec).getByTestId('preview-overall')).toHaveTextContent('operational')
  })

  it('renders the public page fields, uptime, start times and announcement windows as text', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page())), http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)))
    await renderApp(`/status-pages/${P1}`)
    const sec = await screen.findByRole('region', { name: 'What the public page shows now (preview)' })
    expect(await within(sec).findByText('Acme public title')).toBeInTheDocument()
    expect(within(sec).getByText(/Line <u>one<\/u>/)).toBeInTheDocument()
    expect(within(sec).getByText('https://acme.example.com/<x>')).toBeInTheDocument()
    expect(within(sec).queryByRole('link')).not.toBeInTheDocument()
    expect(within(sec).getByTestId('preview-uptime-days')).toHaveTextContent('45')
    expect(within(sec).getByText(/99\.5%/)).toBeInTheDocument()
    expect(within(sec).getByTestId('incident-started')).toBeInTheDocument()
    expect(within(sec).getByTestId('announcement-window')).toBeInTheDocument()
    expect(sec.querySelector('u')).toBeNull()
  })

  it('previews a draft too', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page({ public: false }))), http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)))
    await renderApp(`/status-pages/${P1}`)
    const sec = await screen.findByRole('region', { name: 'What the public page shows now (preview)' })
    expect(await within(sec).findByText('Checkout is slow')).toBeInTheDocument()
    expect(screen.getByText('Draft')).toBeInTheDocument()
  })

  it('shows an error when the preview fails, leaving the rest of the page', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(ONE, () => HttpResponse.json(page())),
      http.get(`${ONE}/preview`, () => problem(500, 'internal', 'Preview broke', { detail: 'the board is down' })),
    )
    await renderApp(`/status-pages/${P1}`)
    const sec = await screen.findByRole('region', { name: 'What the public page shows now (preview)' })
    expect(await within(sec).findByText(/the board is down/)).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Acme status' })).toBeInTheDocument()
  })
})

// ---- the form ---------------------------------------------------------------------------------------------------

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

async function fill(user: User) {
  await user.type(screen.getByLabelText('Slug'), 'acme')
  await user.type(screen.getByLabelText('Title'), 'Acme status')
  await user.type(screen.getByLabelText('Section 1 name'), 'Core')
  await user.selectOptions(screen.getByLabelText('Section 1 component 1 monitor'), M1)
}

const field = (label: string) => screen.getByLabelText(label).closest<HTMLElement>('[data-slot="field"]')!
const createBtn = (user: User) => user.click(screen.getByRole('button', { name: 'Create status page' }))

describe('Preview changes', () => {
  it('previews without saving, showing summary, size, problems and conflict warnings', async () => {
    let previewBody: Record<string, unknown> = {}
    let previewUrl: URL | null = null
    let writes = 0
    server.use(
      http.post(`${LIST}/preview`, async ({ request }) => {
        previewBody = (await request.json()) as typeof previewBody
        previewUrl = new URL(request.url)
        return HttpResponse.json({
          summary: PUBLIC,
          problems: [{ code: 'monitor-missing', path: 'sections.0.components.0.monitor_id', message: 'The monitor is gone' }],
          size: { bytes: 900, max_bytes: 4096 },
          conflicts: [
            { field: 'slug', value: 'acme', owner_id: P2 },
            { field: 'domain', value: 'b.example.com', owner_id: P2 },
          ],
        })
      }),
      http.post(LIST, () => {
        writes++
        return HttpResponse.json(page(), { status: 201 })
      }),
    )
    const user = await openNew()
    await fill(user)
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 1'), 'a.example.com')
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 2'), 'B.example.com')
    await user.click(screen.getByRole('button', { name: 'Preview changes' }))
    const out = await screen.findByRole('region', { name: 'Preview of your changes (not saved)' })
    expect(within(out).getByText('Checkout is slow')).toBeInTheDocument()
    expect(within(out).getByText(/900 of 4096 bytes/)).toBeInTheDocument()
    expect(within(out).getByText('The monitor is gone')).toBeInTheDocument()
    expect(within(out).getByText('monitor-missing')).toBeInTheDocument()
    expect(within(field('Slug')).getByText(/owned by another page/)).toBeInTheDocument()
    expect(within(field('Domain 2')).getByText(/owned by another page/)).toBeInTheDocument()
    expect(within(field('Domain 1')).queryByText(/owned by another page/)).not.toBeInTheDocument()
    expect(previewBody).toMatchObject({ slug: 'acme', sections: [{ name: 'Core', components: [{ monitor_id: M1 }] }] })
    expect(previewUrl!.searchParams.has('id')).toBe(false)
    expect(writes).toBe(0)
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })

  it('keeps a domain warning on its domain when an earlier row is removed', async () => {
    server.use(
      http.post(`${LIST}/preview`, () =>
        HttpResponse.json({
          summary: PUBLIC,
          problems: [],
          size: { bytes: 1, max_bytes: 4096 },
          conflicts: [{ field: 'domain', value: 'b.example.com', owner_id: P2 }],
        }),
      ),
    )
    const user = await openNew()
    await fill(user)
    for (const [i, d] of ['a.example.com', 'b.example.com'].entries()) {
      await user.click(screen.getByRole('button', { name: 'Add domain' }))
      await user.type(screen.getByLabelText(`Domain ${i + 1}`), d)
    }
    await user.click(screen.getByRole('button', { name: 'Preview changes' }))
    await within(field('Domain 2')).findByText(/owned by another page/)
    await user.click(screen.getByRole('button', { name: 'Remove domain 1' }))
    // b.example.com is now row 1: the warning follows it, or is gone, and never lands on a different domain.
    expect(screen.getByLabelText('Domain 1')).toHaveValue('b.example.com')
    expect(within(field('Domain 1')).getByText(/“b.example.com” is owned by another page/)).toBeInTheDocument()
  })

  it('sends ?id= when editing', async () => {
    mockIncidentSession(WRITE)
    let url: URL | null = null
    server.use(
      http.get(ONE, () => HttpResponse.json(page())),
      http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)),
      http.post(`${LIST}/preview`, ({ request }) => {
        url = new URL(request.url)
        return HttpResponse.json({ summary: PUBLIC, problems: [], size: { bytes: 1, max_bytes: 4096 }, conflicts: [] })
      }),
    )
    await renderApp(`/status-pages/${P1}`)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Edit' }))
    await screen.findByLabelText('Title')
    await user.click(screen.getByRole('button', { name: 'Preview changes' }))
    await screen.findByRole('region', { name: 'Preview of your changes (not saved)' })
    expect(url!.searchParams.get('id')).toBe(P1)
  })

  it('maps a 422 onto the fields, as save does', async () => {
    server.use(
      http.post(`${LIST}/preview`, () =>
        problem(422, 'validation-failed', 'Invalid', {
          errors: [{ path: 'sections.0.components.0.monitor_id', message: 'No such monitor' }],
        }),
      ),
    )
    const user = await openNew()
    await fill(user)
    await user.click(screen.getByRole('button', { name: 'Preview changes' }))
    expect(await within(field('Section 1 component 1 monitor')).findByText('No such monitor')).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Preview of your changes (not saved)' })).not.toBeInTheDocument()
  })
})

describe('structured 409 conflicts', () => {
  it('puts slug-taken on the slug field from conflicts[]', async () => {
    server.use(
      http.post(LIST, () =>
        problem(409, 'slug-taken', 'Slug taken', { detail: 'unrelated text', conflicts: [{ path: 'slug', value: 'acme' }] }),
      ),
    )
    const user = await openNew()
    await fill(user)
    await createBtn(user)
    expect(await within(field('Slug')).findByText(/“acme” is taken by another page/)).toBeInTheDocument()
  })

  it('puts domain-taken on each listed row, including domains.1', async () => {
    server.use(
      http.post(LIST, () =>
        problem(409, 'domain-taken', 'Domain taken', {
          detail: 'the domain b.example.com is taken by another page',
          conflicts: [
            { path: 'domains.1', value: 'b.example.com' },
            { path: 'domains.2', value: 'c.example.com' },
          ],
        }),
      ),
    )
    const user = await openNew()
    await fill(user)
    for (const [i, d] of ['a.example.com', 'b.example.com', 'c.example.com'].entries()) {
      await user.click(screen.getByRole('button', { name: 'Add domain' }))
      await user.type(screen.getByLabelText(`Domain ${i + 1}`), d)
    }
    await createBtn(user)
    expect(await within(field('Domain 2')).findByText(/“b.example.com” is taken by another page/)).toBeInTheDocument()
    expect(within(field('Domain 3')).getByText(/“c.example.com” is taken by another page/)).toBeInTheDocument()
    expect(within(field('Domain 1')).queryByText(/is taken/)).not.toBeInTheDocument()
  })

  it('both slug and domains in one 409 each get their field', async () => {
    server.use(
      http.post(LIST, () =>
        problem(409, 'slug-taken', 'Slug taken', {
          detail: 'the slug "acme" is taken by another page',
          conflicts: [
            { path: 'slug', value: 'acme' },
            { path: 'domains.0', value: 'a.example.com' },
          ],
        }),
      ),
    )
    const user = await openNew()
    await fill(user)
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    await user.type(screen.getByLabelText('Domain 1'), 'a.example.com')
    await createBtn(user)
    expect(await within(field('Slug')).findByText(/is taken/)).toBeInTheDocument()
    expect(within(field('Domain 1')).getByText(/is taken/)).toBeInTheDocument()
  })

  it('falls back to detail matching when conflicts is absent', async () => {
    server.use(
      http.post(LIST, () => problem(409, 'domain-taken', 'Domain taken', { detail: 'the domain b.example.com is taken by another page' })),
    )
    const user = await openNew()
    await fill(user)
    for (const [i, d] of ['a.example.com', 'b.example.com'].entries()) {
      await user.click(screen.getByRole('button', { name: 'Add domain' }))
      await user.type(screen.getByLabelText(`Domain ${i + 1}`), d)
    }
    await createBtn(user)
    expect(await within(field('Domain 2')).findByText('the domain b.example.com is taken by another page')).toBeInTheDocument()
    expect(within(field('Domain 1')).queryByText(/is taken/)).not.toBeInTheDocument()
  })
})

describe('live null polls until computed', () => {
  // Fake clock, so the explicit waits below (`sleep`) are exact. shouldAdvanceTime keeps findBy*/waitFor working, but
  // it lets the clock follow real time too, so a loaded machine can still burn a short bound during a findBy*: tests
  // that need polling to succeed therefore use a generous bound.
  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    setLivePollingForTests({ intervalMs: 20, maxMs: 1000 })
  })
  afterEach(() => {
    setLivePollingForTests()
    vi.useRealTimers()
  })
  const sleep = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms))

  it('list: null shows Computing…, then the badge appears after a refetch', async () => {
    mockIncidentSession(READ)
    let n = 0
    server.use(
      http.get(LIST, () => HttpResponse.json({ items: [item({ live: ++n >= 3 ? LIVE : null })] })),
    )
    await renderApp('/status-pages')
    const table = await screen.findByRole('table')
    expect(await within(table).findByText('Computing…')).toBeInTheDocument()
    expect(await within(table).findByText('maintenance')).toBeInTheDocument()
    expect(within(table).queryByText('Computing…')).not.toBeInTheDocument()
  })

  it('list: one null and one non-null item polls until the null one fills in', async () => {
    mockIncidentSession(READ)
    let n = 0
    server.use(
      http.get(LIST, () => {
        const filled = ++n >= 3
        return HttpResponse.json({
          items: [item({ live: LIVE }), item({ id: P2, slug: 'beta', title: 'Beta', live: filled ? { ...LIVE, overall: 'degraded' } : null })],
        })
      }),
    )
    await renderApp('/status-pages')
    const table = await screen.findByRole('table')
    expect(await within(table).findByText('Computing…')).toBeInTheDocument()
    expect(await within(table).findByText('degraded')).toBeInTheDocument()
  })

  it('polls again when live goes null, non-null, null again', async () => {
    mockIncidentSession(READ)
    let mode: 'null' | 'live' = 'null'
    server.use(
      http.get(ONE, () => HttpResponse.json(page({ live: mode === 'null' ? null : LIVE }))),
      http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)),
    )
    const { qc } = await renderApp(`/status-pages/${P1}`)
    const live = await screen.findByRole('region', { name: 'Live state' })
    expect(within(live).getByText(/Computing…/)).toBeInTheDocument()
    mode = 'live'
    await within(live).findByTestId('live-incidents')
    await sleep(1100) // longer than the bound: a timestamp that was never cleared would have expired
    mode = 'null'
    await qc.invalidateQueries({ queryKey: ['status-pages'] })
    await within(live).findByText(/Computing…/)
    mode = 'live'
    expect(await within(live).findByTestId('live-incidents')).toHaveTextContent('7')
  })

  it('after the bound shows "Not computed yet" instead of Computing…', async () => {
    setLivePollingForTests({ intervalMs: 20, maxMs: 300 }) // a bound passing early on a loaded machine is fine here
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page({ live: null }))), http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)))
    await renderApp(`/status-pages/${P1}`)
    const live = await screen.findByRole('region', { name: 'Live state' })
    expect(within(live).getByText(/Computing…/)).toBeInTheDocument()
    expect(await within(live).findByText(/Not computed yet/)).toBeInTheDocument()
    expect(within(live).queryByText(/Computing…/)).not.toBeInTheDocument()
    expect(within(live).getByTitle("The board hasn't computed this version yet")).toBeInTheDocument()
  })

  it('a save after the bound polls again', async () => {
    setLivePollingForTests({ intervalMs: 20, maxMs: 1000 }) // typing in the dialog must not eat the new bound
    mockIncidentSession(WRITE)
    let gets = 0
    let saved = false
    let getsAfterSave = 0
    server.use(
      http.get(ONE, () => {
        gets++
        if (!saved) return HttpResponse.json(page({ live: null }))
        return HttpResponse.json(page({ title: 'Renamed', live: ++getsAfterSave >= 3 ? LIVE : null, etag: 'e2' }))
      }),
      http.put(ONE, () => {
        saved = true
        return HttpResponse.json(page({ title: 'Renamed', live: null, etag: 'e2' }))
      }),
      http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)),
    )
    await renderApp(`/status-pages/${P1}`)
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    const live = await screen.findByRole('region', { name: 'Live state' })
    await within(live).findByText(/Not computed yet/) // past the bound
    await sleep(150) // the query's own bound starts a moment after the badge's timer
    const stopped = gets
    await sleep(150)
    expect(gets).toBe(stopped)
    await user.click(screen.getByRole('button', { name: 'Edit' }))
    await user.type(await screen.findByLabelText('Title'), ' x')
    await user.click(screen.getByRole('button', { name: 'Save changes' }))
    expect(await within(await screen.findByRole('region', { name: 'Live state' })).findByTestId('live-incidents')).toHaveTextContent('7')
  })

  it('detail: null shows Computing…, then the live block fills in', async () => {
    mockIncidentSession(READ)
    let n = 0
    server.use(
      http.get(ONE, () => HttpResponse.json(page({ live: ++n >= 3 ? LIVE : null }))),
      http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)),
    )
    await renderApp(`/status-pages/${P1}`)
    const live = await screen.findByRole('region', { name: 'Live state' })
    expect(within(live).getByText(/Computing…/)).toBeInTheDocument()
    expect(await within(live).findByTestId('live-incidents')).toHaveTextContent('7')
  })

  it('stops after the bound when live stays null', async () => {
    setLivePollingForTests({ intervalMs: 20, maxMs: 300 })
    mockIncidentSession(READ)
    let n = 0
    server.use(
      http.get(ONE, () => {
        n++
        return HttpResponse.json(page({ live: null }))
      }),
      http.get(`${ONE}/preview`, () => HttpResponse.json(PUBLIC)),
    )
    await renderApp(`/status-pages/${P1}`)
    await screen.findByRole('region', { name: 'Live state' })
    await sleep(600)
    const settled = n
    expect(settled).toBeGreaterThan(2)
    expect(settled).toBeLessThanOrEqual(25)
    await sleep(300)
    expect(n).toBe(settled)
  })

  it('does not refetch when live is non-null', async () => {
    mockIncidentSession(READ)
    let n = 0
    server.use(
      http.get(LIST, () => {
        n++
        return HttpResponse.json({ items: [item({ live: LIVE })] })
      }),
    )
    await renderApp('/status-pages')
    await screen.findByText('maintenance', { selector: 'td *, td' })
    const first = n
    await sleep(300)
    expect(n).toBe(first)
  })
})

describe('preview conflict path fallback', () => {
  const previewWith = (conflicts: object[]) =>
    server.use(
      http.post(`${LIST}/preview`, () =>
        HttpResponse.json({ summary: PUBLIC, problems: [], size: { bytes: 1, max_bytes: 4096 }, conflicts }),
      ),
    )

  it('places a domain warning by path when the value is stored differently from what was typed', async () => {
    previewWith([{ field: 'domain', value: 'b.example.com.', path: 'domains.1', owner_id: P2 }])
    const user = await openNew()
    await fill(user)
    for (const [i, d] of ['a.example.com', 'b.example.com'].entries()) {
      await user.click(screen.getByRole('button', { name: 'Add domain' }))
      await user.type(screen.getByLabelText(`Domain ${i + 1}`), d)
    }
    await user.click(screen.getByRole('button', { name: 'Preview changes' }))
    await within(field('Domain 2')).findByText(/owned by another page/)
    expect(within(field('Domain 1')).queryByText(/owned by another page/)).not.toBeInTheDocument()
  })

  it('lists a claim whose path has no matching row among the unmatched warnings', async () => {
    previewWith([{ field: 'domain', value: 'gone.example.com', path: 'domains.7', owner_id: P2 }])
    const user = await openNew()
    await fill(user)
    await user.click(screen.getByRole('button', { name: 'Preview changes' }))
    const out = await screen.findByRole('region', { name: 'Preview of your changes (not saved)' })
    expect(within(out).getByText(/“gone.example.com” is owned by another page/)).toBeInTheDocument()
  })

  it('puts a slug claim on the slug field by its path', async () => {
    previewWith([{ field: 'slug', value: 'Acme', path: 'slug', owner_id: P2 }])
    const user = await openNew()
    await fill(user)
    await user.click(screen.getByRole('button', { name: 'Preview changes' }))
    await within(field('Slug')).findByText(/“Acme” is owned by another page/)
  })
})
