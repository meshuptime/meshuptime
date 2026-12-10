import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { mockSession } from '../../../test/monitors'
import { server } from '../../../test/msw'

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

const ev = (n: number, action: string) => ({
  id: `e${n}`,
  occurred_at: '2026-12-06T09:00:00Z',
  node_id: 'n1',
  actor: 'user:abc',
  action,
  target: { kind: 'user', id: 'target-' + n },
  details: {},
})

describe('audit log', () => {
  it('shows rows and Load more follows next_cursor', async () => {
    mockSession(['audit:read'])
    const cursors: (string | null)[] = []
    server.use(
      http.get('/api/v1/audit-events', ({ request }) => {
        const c = new URL(request.url).searchParams.get('cursor')
        cursors.push(c)
        return HttpResponse.json(
          c ? { items: [ev(2, 'user.disabled')] } : { items: [ev(1, 'user.created')], next_cursor: 'CUR2' },
        )
      }),
    )
    await renderApp('/audit')
    expect(await screen.findByText('user.created')).toBeInTheDocument()
    expect(screen.getByText('target-1')).toBeInTheDocument()
    expect(screen.getAllByText('user:abc').length).toBeGreaterThan(0)
    await userEvent.setup().click(screen.getByRole('button', { name: 'Load more' }))
    expect(await screen.findByText('user.disabled')).toBeInTheDocument()
    await waitFor(() => expect(cursors).toEqual([null, 'CUR2']))
  })

  it('shows the target label the API returns and nothing it does not', async () => {
    mockSession(['audit:read'])
    server.use(
      http.get('/api/v1/audit-events', () =>
        HttpResponse.json({
          items: [
            { ...ev(1, 'token.created'), target: { kind: 'credential', id: 'cred-1', label: 'ci-deploy' } },
            { ...ev(2, 'token.revoked'), target: { kind: 'credential', id: 'cred-2' } },
          ],
        }),
      ),
    )
    await renderApp('/audit')
    const named = (await screen.findByText('ci-deploy')).closest('tr')!
    expect(within(named).getByText('cred-1')).toBeInTheDocument()
    const bare = screen.getByText('cred-2').closest('tr')!
    expect(within(bare).queryByText('ci-deploy')).toBeNull()
  })

  it('shows the actor label the API returns, else the raw actor', async () => {
    mockSession(['audit:read'])
    server.use(
      http.get('/api/v1/audit-events', () =>
        HttpResponse.json({
          items: [
            { ...ev(1, 'user.created'), actor: 'user:u1', actor_label: 'grace' },
            { ...ev(2, 'user.updated'), actor: 'bootstrap' },
          ],
        }),
      ),
    )
    await renderApp('/audit')
    expect(await screen.findByText('grace')).toBeInTheDocument()
    expect(await screen.findByText('bootstrap')).toBeInTheDocument()
    // The raw id stays visible next to the name.
    expect(screen.getByText('user:u1')).toBeInTheDocument()
  })

  it('states that only account and user events are recorded', async () => {
    mockSession(['audit:read'])
    server.use(http.get('/api/v1/audit-events', () => HttpResponse.json({ items: [] })))
    await renderApp('/audit')
    expect(await screen.findByText(/Only account and user events are recorded/)).toBeInTheDocument()
  })

  it('shows a cluster-token actor by the name the API resolves, else by its raw id', async () => {
    mockSession(['audit:read', 'tokens:read'])
    const named = '00000000-0000-0000-0000-0000000000c1'
    const gone = '00000000-0000-0000-0000-0000000000c2'
    server.use(
      http.get('/api/v1/audit-events', () =>
        HttpResponse.json({
          items: [
            { ...ev(1, 'monitor.created'), actor: `token:${named}`, actor_label: 'edge-sync' },
            { ...ev(2, 'monitor.deleted'), actor: `token:${gone}` },
          ],
        }),
      ),
    )
    await renderApp('/audit')
    expect(await screen.findByText('edge-sync')).toBeInTheDocument()
    expect(screen.getByText(`token:${named}`)).toBeInTheDocument()
    expect(screen.getByText(`token:${gone}`)).toBeInTheDocument()
  })
})
