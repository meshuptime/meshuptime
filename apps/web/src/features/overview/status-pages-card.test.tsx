import { waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { server } from '../../../test/msw'

const sessionBody = (permissions: string[]) => ({
  principal: { kind: 'user', user: { id: 'u1', display_name: 'ada', role: 'admin', status: 'active', created_at: '2026-01-01T00:00:00Z' } },
  via: 'session',
  permissions,
  csrf_token: 'c1',
})

// Deliberately inconsistent: by_overall sums to 15, total is 9, published + drafts is 12. Nothing here may be derived.
const SP = {
  total: 9, published: 5, drafts: 7, conflicted: 3, with_problems: 2, max: 200,
  by_overall: { operational: 6, degraded: 4, partial_outage: 0, major_outage: 2, maintenance: 1, unknown: 2 },
}
const AN = { total: 40, active: 11, scheduled: 6, draft: 8, expired: 1, max: 100 }

const requests: string[] = []

function mockAll(permissions: string[]) {
  server.use(
    http.get('/api/v1/auth/session', () => HttpResponse.json(sessionBody(permissions))),
    http.get('/api/v1/status-pages/summary', ({ request }) => {
      requests.push(new URL(request.url).pathname)
      return HttpResponse.json(SP)
    }),
    http.get('/api/v1/announcements/summary', ({ request }) => {
      requests.push(new URL(request.url).pathname + new URL(request.url).search)
      return HttpResponse.json(AN)
    }),
  )
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  requests.length = 0
})

const titleLink = (title: string) =>
  [...document.querySelectorAll('[data-slot="card-title"] a')].find((a) => a.textContent === title)

const card = async (title: string) =>
  (await waitFor(() => {
    const a = titleLink(title)
    expect(a).toBeTruthy()
    return a
  }))!.closest('[data-slot="card"]') as HTMLElement

describe('Overview status pages card', () => {
  it('shows exactly the numbers the API returns, computing nothing', async () => {
    mockAll(['status_pages:read'])
    await renderApp('/')
    const c = await card('Status pages')
    await waitFor(() => expect(within(c).getByTestId('sp-card-published')).toHaveTextContent('5'))
    expect(within(c).getByTestId('sp-card-drafts')).toHaveTextContent('7')
    expect(within(c).getByTestId('sp-card-conflicted')).toHaveTextContent('3')
    expect(within(c).getByTestId('sp-card-max')).toHaveTextContent('200')
    expect(within(c).getByTestId('sp-card-problems')).toHaveTextContent('2')
    for (const [s, n] of Object.entries(SP.by_overall)) {
      expect(within(c).getByTestId(`sp-card-overall-${s}`)).toHaveTextContent(String(n))
    }
    expect(within(c).queryByText('15')).toBeNull()
    expect(within(c).queryByText('12')).toBeNull()
  })

  it('uses the status page overall labels and says what by_overall counts', async () => {
    mockAll(['status_pages:read'])
    await renderApp('/')
    const c = await card('Status pages')
    expect(await within(c).findByText('partial outage')).toHaveClass('bg-muted')
    expect(within(c).getByText('major outage')).toHaveClass('text-destructive')
    expect(within(c).getByText(/Overall states count only the pages this node has computed; a page just written appears after the next pass/)).toBeInTheDocument()
  })

  it('links the title, and the conflicted count to the filtered list', async () => {
    mockAll(['status_pages:read'])
    await renderApp('/')
    const c = await card('Status pages')
    expect(within(c).getByRole('link', { name: 'Status pages' })).toHaveAttribute('href', '/status-pages')
    expect(await within(c).findByRole('link', { name: /Conflicted/ })).toHaveAttribute('href', '/status-pages?conflicted=true')
  })

  it('shows a skeleton while loading', async () => {
    mockAll(['status_pages:read'])
    server.use(http.get('/api/v1/status-pages/summary', () => new Promise(() => {})))
    await renderApp('/')
    expect((await card('Status pages')).querySelector('[data-slot="skeleton"]')).not.toBeNull()
  })

  it('a failed summary shows the problem notice', async () => {
    mockAll(['status_pages:read'])
    server.use(http.get('/api/v1/status-pages/summary', () => HttpResponse.json({ title: 'Boom', status: 500, code: 'internal' }, { status: 500 })))
    await renderApp('/')
    const c = await card('Status pages')
    expect(await within(c).findByText('Boom')).toBeInTheDocument()
    expect(within(c).queryByTestId('sp-card-published')).toBeNull()
  })

  it('renders nothing and fires no request without status_pages:read', async () => {
    mockAll(['announcements:read'])
    await renderApp('/')
    await card('Announcements')
    expect(titleLink('Status pages')).toBeUndefined()
    expect(requests.filter((r) => r.includes('status-pages'))).toEqual([])
  })
})

describe('Overview announcements card', () => {
  it('shows active, scheduled and draft exactly as the API returns them, unpaged', async () => {
    mockAll(['announcements:read'])
    await renderApp('/')
    const c = await card('Announcements')
    await waitFor(() => expect(within(c).getByTestId('an-card-active')).toHaveTextContent('11'))
    expect(within(c).getByTestId('an-card-scheduled')).toHaveTextContent('6')
    expect(within(c).getByTestId('an-card-draft')).toHaveTextContent('8')
    expect(requests).toContain('/api/v1/announcements/summary')
  })

  it('links the title and each count to the list filtered by that state', async () => {
    mockAll(['announcements:read'])
    await renderApp('/')
    const c = await card('Announcements')
    expect(within(c).getByRole('link', { name: 'Announcements' })).toHaveAttribute('href', '/announcements')
    // The router writes a list as JSON; the page's validator reads it back as the state array.
    const href = (name: RegExp) => decodeURIComponent(within(c).getByRole('link', { name }).getAttribute('href') ?? '')
    await within(c).findByRole('link', { name: /Active/ })
    expect(href(/Active/)).toBe('/announcements?state=["active"]')
    expect(href(/Scheduled/)).toBe('/announcements?state=["scheduled"]')
    expect(href(/Draft/)).toBe('/announcements?state=["draft"]')
  })

  it('shows the problem notice when the summary fails', async () => {
    mockAll(['announcements:read'])
    server.use(http.get('/api/v1/announcements/summary', () => HttpResponse.json({ title: 'Nope', status: 500, code: 'internal' }, { status: 500 })))
    await renderApp('/')
    const c = await card('Announcements')
    expect(await within(c).findByText('Nope')).toBeInTheDocument()
  })

  it('renders nothing and fires no request without announcements:read', async () => {
    mockAll(['status_pages:read'])
    await renderApp('/')
    await card('Status pages')
    expect(titleLink('Announcements')).toBeUndefined()
    expect(requests.filter((r) => r.includes('announcements'))).toEqual([])
  })
})
