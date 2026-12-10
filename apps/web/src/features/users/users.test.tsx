import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { mockSession, problem } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { expectNoSecretInMutations } from '../../../test/secrets'
import { enrollmentLink } from './enrollment-link'

const WRITE = ['users:read', 'users:write']
const READ = ['users:read']
const ID = '00000000-0000-0000-0000-0000000000a1'

const user = (over: object = {}) => ({
  id: ID,
  status: 'active',
  created_at: '2026-12-06T08:00:00Z',
  username: 'grace',
  display_name: 'Grace H',
  email: 'grace@example.com',
  role: 'editor',
  ...over,
})

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

const listUsers = (items: object[] = [user()]) => http.get('/api/v1/users', () => HttpResponse.json({ items }))
const getUser = (u: object = user()) => http.get(`/api/v1/users/${ID}`, () => HttpResponse.json(u))
const noPasskeys = http.get(`/api/v1/users/${ID}/passkeys`, () => HttpResponse.json({ items: [] }))

async function fillCreate(u: ReturnType<typeof userEvent.setup>, username = 'newbie') {
  await u.click(await screen.findByRole('button', { name: 'New user' }))
  await u.type(screen.getByLabelText('Username'), username)
  await u.selectOptions(screen.getByLabelText('Role'), 'viewer')
}

describe('users list', () => {
  it('lists users and hides New user without users:write', async () => {
    mockSession(READ)
    server.use(listUsers())
    await renderApp('/users')
    expect(await screen.findByText('grace')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'New user' })).toBeNull()
  })

  it('include_deleted toggle refetches with include_deleted=true', async () => {
    mockSession(READ)
    const seen: (string | null)[] = []
    server.use(
      http.get('/api/v1/users', ({ request }) => {
        seen.push(new URL(request.url).searchParams.get('include_deleted'))
        return HttpResponse.json({ items: [user()] })
      }),
    )
    await renderApp('/users')
    const u = userEvent.setup()
    await screen.findByText('grace')
    await u.click(screen.getByLabelText('Show deleted'))
    await waitFor(() => expect(seen).toContain('true'))
  })

  it('create user posts the body and shows enrollmentLink(token) in ShowOnceDialog', async () => {
    mockSession(WRITE)
    let body: unknown
    server.use(
      listUsers(),
      http.post('/api/v1/users', async ({ request }) => {
        body = await request.json()
        return HttpResponse.json(
          { user: user({ username: 'newbie', role: 'viewer' }), enrollment: { token: 'TOK123', expires_at: '2030-01-01T00:00:00Z' } },
          { status: 201 },
        )
      }),
    )
    const { qc } = await renderApp('/users')
    const u = userEvent.setup()
    await fillCreate(u)
    await u.type(screen.getByLabelText('Display name'), 'New B')
    await u.click(screen.getByRole('button', { name: 'Create user' }))
    expect(await screen.findByText(enrollmentLink('TOK123'))).toBeInTheDocument()
    expectNoSecretInMutations(qc, 'TOK123')
    expect(enrollmentLink('TOK123')).toBe(`${location.origin}/enroll#token=TOK123`)
    expect(body).toEqual({ username: 'newbie', role: 'viewer', display_name: 'New B' })
  })

  it('a replayed create with no enrollment says the link was already shown', async () => {
    mockSession(WRITE)
    server.use(listUsers(), http.post('/api/v1/users', () => HttpResponse.json({ user: user() }, { status: 200 })))
    await renderApp('/users')
    const u = userEvent.setup()
    await fillCreate(u)
    await u.click(screen.getByRole('button', { name: 'Create user' }))
    expect(await screen.findByText('This link was already shown. Issue a new one.')).toBeInTheDocument()
  })

  it('409 username-taken maps to the username field', async () => {
    mockSession(WRITE)
    server.use(listUsers(), http.post('/api/v1/users', () => problem(409, 'username-taken', 'Conflict')))
    await renderApp('/users')
    const u = userEvent.setup()
    await fillCreate(u)
    await u.click(screen.getByRole('button', { name: 'Create user' }))
    expect(await screen.findByText('That username is taken')).toBeInTheDocument()
  })

  it('accepts the server username set (email-style, mixed case) and sends it lowercased', async () => {
    mockSession(WRITE)
    let body: unknown
    server.use(
      listUsers(),
      http.post('/api/v1/users', async ({ request }) => {
        body = await request.json()
        return HttpResponse.json({ user: user(), enrollment: { token: 'T', expires_at: '2030-01-01T00:00:00Z' } }, { status: 201 })
      }),
    )
    await renderApp('/users')
    const u = userEvent.setup()
    await fillCreate(u, 'Ada+Ops@Example.com')
    await u.click(screen.getByRole('button', { name: 'Create user' }))
    expect(await screen.findByText(enrollmentLink('T'))).toBeInTheDocument()
    expect(body).toMatchObject({ username: 'ada+ops@example.com' })
  })

  it('rejects an invalid username client-side', async () => {
    mockSession(WRITE)
    let calls = 0
    server.use(listUsers(), http.post('/api/v1/users', () => (calls++, problem(500, 'x', 'x'))))
    await renderApp('/users')
    const u = userEvent.setup()
    await fillCreate(u, 'Bad Name')
    await u.click(screen.getByRole('button', { name: 'Create user' }))
    expect(await screen.findByText(/3.64 characters/)).toBeInTheDocument()
    expect(calls).toBe(0)
  })
})

describe('user detail', () => {
  it('PATCH sends only changed fields; clearing a profile field sends null', async () => {
    mockSession(WRITE)
    const bodies: unknown[] = []
    server.use(
      getUser(),
      noPasskeys,
      http.patch(`/api/v1/users/${ID}`, async ({ request }) => {
        bodies.push(await request.json())
        return HttpResponse.json(user({ role: 'admin', email: null }))
      }),
    )
    await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.selectOptions(await screen.findByLabelText('Role'), 'admin')
    await u.clear(screen.getByLabelText('Email'))
    await u.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({ role: 'admin', email: null })
  })

  it('status change sends only status', async () => {
    mockSession(WRITE)
    const bodies: unknown[] = []
    server.use(
      getUser(),
      noPasskeys,
      http.patch(`/api/v1/users/${ID}`, async ({ request }) => {
        bodies.push(await request.json())
        return HttpResponse.json(user({ status: 'disabled' }))
      }),
    )
    await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.selectOptions(await screen.findByLabelText('Status'), 'disabled')
    await u.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(bodies).toEqual([{ status: 'disabled' }]))
  })

  it('409 last-admin on a change shows the message', async () => {
    mockSession(WRITE)
    server.use(
      getUser(user({ role: 'admin' })),
      noPasskeys,
      http.patch(`/api/v1/users/${ID}`, () => problem(409, 'last-admin', 'Conflict')),
    )
    await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.selectOptions(await screen.findByLabelText('Role'), 'viewer')
    await u.click(screen.getByRole('button', { name: 'Save' }))
    expect(await screen.findByText('There must be at least one active admin')).toBeInTheDocument()
  })

  it('lists passkeys and removes one after confirmation', async () => {
    mockSession(WRITE)
    let deleted = 0
    server.use(
      getUser(),
      http.get(`/api/v1/users/${ID}/passkeys`, () =>
        HttpResponse.json({ items: [{ id: 'pk1', name: 'YubiKey', created_at: '2026-12-01T00:00:00Z' }] }),
      ),
      http.delete(`/api/v1/users/${ID}/passkeys/pk1`, () => (deleted++, new HttpResponse(null, { status: 204 }))),
    )
    await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await screen.findByText('YubiKey')
    await u.click(screen.getByRole('button', { name: 'Remove passkey YubiKey' }))
    expect(deleted).toBe(0)
    await u.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Remove passkey' }))
    await waitFor(() => expect(deleted).toBe(1))
  })

  it('issue new enrollment link shows it in ShowOnceDialog', async () => {
    mockSession(WRITE)
    server.use(
      getUser(),
      noPasskeys,
      http.post(`/api/v1/users/${ID}/enrollments`, () =>
        HttpResponse.json({ token: 'NEWTOK', expires_at: '2030-01-01T00:00:00Z' }, { status: 201 }),
      ),
    )
    const { qc } = await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Issue enrollment link' }))
    expect(await screen.findByText(enrollmentLink('NEWTOK'))).toBeInTheDocument()
    expectNoSecretInMutations(qc, 'NEWTOK')
  })

  it('a failed refetch keeps the show-once enrollment link on screen and shows an error', async () => {
    mockSession(WRITE)
    let fail = false
    server.use(
      http.get(`/api/v1/users/${ID}`, () => (fail ? problem(503, 'storage-unavailable', 'Local storage unavailable') : HttpResponse.json(user()))),
      noPasskeys,
      http.post(`/api/v1/users/${ID}/enrollments`, () =>
        HttpResponse.json({ token: 'NEWTOK', expires_at: '2030-01-01T00:00:00Z' }, { status: 201 }),
      ),
    )
    const { qc } = await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Issue enrollment link' }))
    expect(await screen.findByText(enrollmentLink('NEWTOK'))).toBeInTheDocument()
    fail = true
    await act(() => qc.refetchQueries({ queryKey: ['users'] }))
    expect(await screen.findAllByText('Local storage unavailable')).not.toHaveLength(0)
    expect(screen.getByText(enrollmentLink('NEWTOK'))).toBeInTheDocument()
  })

  it('revoke sessions asks for confirmation then POSTs', async () => {
    mockSession(WRITE)
    let calls = 0
    server.use(
      getUser(),
      noPasskeys,
      http.post(`/api/v1/users/${ID}/sessions/revoke`, () => (calls++, new HttpResponse(null, { status: 204 }))),
    )
    await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Revoke sessions' }))
    expect(calls).toBe(0)
    await u.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Revoke all sessions' }))
    await waitFor(() => expect(calls).toBe(1))
  })

  it('delete asks for confirmation, DELETEs and returns to /users', async () => {
    mockSession(WRITE)
    let calls = 0
    server.use(
      getUser(),
      noPasskeys,
      listUsers(),
      http.delete(`/api/v1/users/${ID}`, () => (calls++, new HttpResponse(null, { status: 204 }))),
    )
    const { router } = await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Delete user' }))
    expect(calls).toBe(0)
    await u.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete' }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/users'))
    expect(calls).toBe(1)
  })

  it('409 last-admin on delete shows the message', async () => {
    mockSession(WRITE)
    server.use(getUser(), noPasskeys, http.delete(`/api/v1/users/${ID}`, () => problem(409, 'last-admin', 'Conflict')))
    await renderApp(`/users/${ID}`)
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Delete user' }))
    await u.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete' }))
    expect(await screen.findByText('There must be at least one active admin')).toBeInTheDocument()
  })

  it('hides write actions without users:write', async () => {
    mockSession(READ)
    server.use(getUser(), noPasskeys)
    await renderApp(`/users/${ID}`)
    await screen.findByText('grace')
    expect(screen.queryByRole('button', { name: 'Delete user' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull()
  })
})
