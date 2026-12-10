import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { mockIncidentSession, mockMonitorNames } from '../../../test/incidents'
import { server } from '../../../test/msw'

const P1 = '00000000-0000-0000-0000-0000000000b1'
const P2 = '00000000-0000-0000-0000-0000000000b2'
const READ = ['status_pages:read', 'monitors:read']
const LIST = '/api/v1/status-pages'
const ONE = `${LIST}/${P1}`
const SRC = `/api/v1/status-pages/${P1}/preview.html`
const FULL = 'https://status.example.org/acme'
const DOMAINS = ['https://status.acme.example.com/']
const TITLE = 'Preview of Acme status — not published'

const page = (urls: object) => ({
  id: P1,
  slug: 'acme',
  title: 'Acme status',
  description: '',
  home_url: null,
  public: false,
  uptime_days: 30,
  domains: ['status.acme.example.com'],
  sections: [],
  conflicts: [],
  problems: [],
  size: { bytes: 812, max_bytes: 4096 },
  urls,
  live: null,
  etag: 'e1',
  created_at: '2026-12-07T08:00:00Z',
  updated_at: '2026-12-07T09:00:00Z',
})

const item = (urls: object, over: object = {}) => ({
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
  urls,
  etag: 'e1',
  updated_at: '2026-12-07T09:00:00Z',
  ...over,
})

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  mockMonitorNames()
  server.use(
    http.get(`${ONE}/preview`, () => HttpResponse.json({ error: 'x' }, { status: 500 })),
    http.get(`${LIST}/summary`, () =>
      HttpResponse.json({
        total: 1,
        published: 1,
        drafts: 0,
        conflicted: 0,
        with_problems: 0,
        max: 200,
        by_overall: { operational: 0, degraded: 0, partial_outage: 0, major_outage: 0, maintenance: 0, unknown: 0 },
      }),
    ),
  )
})

describe('rendered preview', () => {
  it('frames the API preview.html with no script, no origin and no referrer', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page({ path: '/acme', domains: DOMAINS, default: null }))))
    await renderApp(`/status-pages/${P1}`)
    const frame = await screen.findByTitle(TITLE)
    expect(frame.tagName).toBe('IFRAME')
    expect(frame).toHaveAttribute('sandbox', '')
    expect(frame).toHaveAttribute('referrerpolicy', 'no-referrer')
    expect(frame).toHaveAttribute('loading', 'lazy')
    expect(frame.getAttribute('src')).toMatch(new RegExp(`^${SRC}(\\?|$)`))
  })

  it('refresh re-requests with a new key; the new-tab link is noopener', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page({ path: '/acme', domains: DOMAINS, default: null }))))
    await renderApp(`/status-pages/${P1}`)
    const before = (await screen.findByTitle(TITLE)).getAttribute('src')
    await userEvent.click(screen.getByRole('button', { name: 'Refresh preview' }))
    await waitFor(() => expect(screen.getByTitle(TITLE).getAttribute('src')).not.toBe(before))
    expect(screen.getByTitle(TITLE).getAttribute('src')).toMatch(new RegExp(`^${SRC}\\?`))
    const open = screen.getByRole('link', { name: 'Open preview in a new tab' })
    expect(open).toHaveAttribute('href', SRC)
    expect(open).toHaveAttribute('target', '_blank')
    expect(open).toHaveAttribute('rel', 'noopener noreferrer')
  })
})

describe('hints beside the public links', () => {
  const body = (over: object) => ({ ...page({ path: '/acme', domains: DOMAINS, default: FULL }), ...over })

  it('a draft says it is served once published; the links stay as given', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(body({ public: false }))))
    await renderApp(`/status-pages/${P1}`)
    const link = await screen.findByRole('link', { name: FULL })
    expect(link).toHaveAttribute('href', FULL)
    expect(screen.getAllByText('(served once published)')).toHaveLength(2) // the link and the domain
    expect(screen.queryByText(/another page holds this/)).not.toBeInTheDocument()
  })

  it('a published page shows no hint; a lost slug or domain says another page holds it', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(body({ public: true }))))
    await renderApp(`/status-pages/${P1}`)
    await screen.findByRole('link', { name: FULL })
    expect(screen.queryByText(/served once published|another page holds this/)).not.toBeInTheDocument()
  })

  it('lost claims are marked on what they cost', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(ONE, () => HttpResponse.json(body({ public: true, conflicts: [{ field: 'domain', value: 'status.acme.example.com', owner_id: P2 }] }))),
    )
    await renderApp(`/status-pages/${P1}`)
    await screen.findByRole('link', { name: FULL })
    expect(screen.getAllByText('(another page holds this)')).toHaveLength(1)
    const domain = screen.getByRole('link', { name: DOMAINS[0] })
    expect(domain.parentElement).toHaveTextContent('(another page holds this)')
  })
})

describe('urls.default', () => {
  it('detail links it exactly as given, and the domains too', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page({ path: '/acme', domains: DOMAINS, default: FULL }))))
    await renderApp(`/status-pages/${P1}`)
    const link = await screen.findByRole('link', { name: FULL })
    expect(link).toHaveAttribute('href', FULL)
    expect(link).toHaveAttribute('target', '_blank')
    expect(link).toHaveAttribute('rel', 'noopener noreferrer')
    expect(screen.queryByText(/appears once the nodes are configured/)).not.toBeInTheDocument()
    expect(screen.getByRole('link', { name: DOMAINS[0] })).toHaveAttribute('rel', 'noopener noreferrer')
  })

  it('detail with null shows the path, the domains and an honest note, and no link to a guess', async () => {
    mockIncidentSession(READ)
    server.use(http.get(ONE, () => HttpResponse.json(page({ path: '/acme', domains: DOMAINS, default: null }))))
    await renderApp(`/status-pages/${P1}`)
    await screen.findByText('/acme')
    expect(screen.getByText(/The full public link appears once the nodes are configured with a public host/)).toBeInTheDocument()
    // Not even a guess like origin + path: the only links in the row are the domains, exactly as given.
    const row = screen.getByText('/acme').closest('dl > div') as HTMLElement
    const links = within(row).getAllByRole('link')
    expect(links.map((a) => a.getAttribute('href'))).toEqual(DOMAINS)
  })

  it('list shows an external link next to the slug only when non-null', async () => {
    mockIncidentSession(READ)
    server.use(
      http.get(LIST, () =>
        HttpResponse.json({
          items: [item({ path: '/acme', domains: [], default: FULL }), item({ path: '/beta', domains: [], default: null }, { id: P2, slug: 'beta', title: 'Beta' })],
        }),
      ),
    )
    await renderApp('/status-pages')
    const ext = await screen.findByRole('link', { name: `Open ${FULL}` })
    expect(ext).toHaveAttribute('href', FULL)
    expect(ext).toHaveAttribute('target', '_blank')
    expect(ext).toHaveAttribute('rel', 'noopener noreferrer')
    expect(screen.getAllByRole('link', { name: /^Open https?:/ })).toHaveLength(1)
  })
})
