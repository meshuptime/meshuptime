import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { mockSession, problem } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { expectNoSecretInMutations } from '../../../test/secrets'
import { SCOPES } from './scopes'

const register = vi.hoisted(() => vi.fn())
vi.mock('@/auth/webauthn', async (orig) => ({
  ...(await orig<typeof import('@/auth/webauthn')>()),
  registerPasskey: register,
}))

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  register.mockReset()
})

const pk = (id: string, name: string) => ({ id, name, created_at: '2026-12-01T00:00:00Z' })
const listPasskeys = (items: object[]) => http.get('/api/v1/account/passkeys', () => HttpResponse.json({ items }))
const listTokens = (items: object[] = []) => http.get('/api/v1/account/tokens', () => HttpResponse.json({ items }))

describe('account passkeys', () => {
  it('lists passkeys; remove is disabled with a tooltip when only one remains', async () => {
    mockSession(['monitors:read'])
    server.use(listPasskeys([pk('p1', 'laptop')]), listTokens())
    await renderApp('/account')
    expect(await screen.findByText('laptop')).toBeInTheDocument()
    const remove = screen.getByRole('button', { name: 'Remove laptop' })
    expect(remove).toBeDisabled()
    await userEvent.setup().hover(remove.parentElement!)
    expect((await screen.findAllByText("You can't remove your last passkey")).length).toBeGreaterThan(0)
  })

  it('409 last-passkey (race) shows "You can\'t remove your last passkey"', async () => {
    mockSession(['monitors:read'])
    server.use(
      listPasskeys([pk('p1', 'laptop'), pk('p2', 'phone')]),
      listTokens(),
      http.delete('/api/v1/account/passkeys/p2', () => problem(409, 'last-passkey', 'Conflict')),
    )
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Remove phone' }))
    await u.click(screen.getByRole('button', { name: 'Remove passkey' }))
    expect(await screen.findByRole('alert')).toHaveTextContent("You can't remove your last passkey")
  })

  it('remove deletes the passkey and refetches', async () => {
    mockSession(['monitors:read'])
    let items = [pk('p1', 'laptop'), pk('p2', 'phone')]
    server.use(
      http.get('/api/v1/account/passkeys', () => HttpResponse.json({ items })),
      listTokens(),
      http.delete('/api/v1/account/passkeys/p2', () => {
        items = [items[0]]
        return new HttpResponse(null, { status: 204 })
      }),
    )
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Remove phone' }))
    await u.click(screen.getByRole('button', { name: 'Remove passkey' }))
    await waitFor(() => expect(screen.queryByText('phone')).toBeNull())
  })

  it('add passkey runs registerPasskey(name) and refetches', async () => {
    mockSession(['monitors:read'])
    let items = [pk('p1', 'laptop')]
    server.use(http.get('/api/v1/account/passkeys', () => HttpResponse.json({ items })), listTokens())
    register.mockImplementation(async () => {
      items = [...items, pk('p2', 'Work key')]
    })
    await renderApp('/account')
    const u = userEvent.setup()
    const name = await screen.findByLabelText('Passkey name')
    expect(name).toHaveValue('Passkey')
    await u.clear(name)
    await u.type(name, 'Work key')
    await u.click(screen.getByRole('button', { name: 'Add passkey' }))
    expect(await screen.findByText('Work key')).toBeInTheDocument()
    expect(register).toHaveBeenCalledWith('Work key')
  })

  it('limit-reached on adding a passkey shows the problem detail', async () => {
    mockSession(['monitors:read'])
    server.use(listPasskeys([pk('p1', 'laptop')]), listTokens())
    const { ApiError } = await import('@/api/errors')
    register.mockRejectedValue(new ApiError({ status: 409, code: 'limit-reached', title: 'Limit reached', detail: 'at most 10 passkeys per account' }))
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Add passkey' }))
    expect(await screen.findByText('at most 10 passkeys per account')).toBeInTheDocument()
  })

  it('the disabled last-passkey remove is reachable by keyboard', async () => {
    mockSession(['monitors:read'])
    server.use(listPasskeys([pk('p1', 'laptop')]), listTokens())
    await renderApp('/account')
    const remove = await screen.findByRole('button', { name: 'Remove laptop' })
    expect(remove.parentElement).toHaveAttribute('tabindex', '0')
  })

  it('a cancelled ceremony shows a calm message', async () => {
    mockSession(['monitors:read'])
    server.use(listPasskeys([pk('p1', 'laptop')]), listTokens())
    register.mockRejectedValue(Object.assign(new Error('x'), { name: 'NotAllowedError' }))
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Add passkey' }))
    expect(await screen.findByText('Passkey setup was cancelled. Try again.')).toBeInTheDocument()
  })
})

describe('account tokens', () => {
  it('is headed Personal access tokens', async () => {
    mockSession(['monitors:read'])
    server.use(listPasskeys([pk('p1', 'a')]), listTokens())
    await renderApp('/account')
    expect(await screen.findByRole('region', { name: 'Personal access tokens' })).toBeInTheDocument()
    expect(screen.getByText('Personal access tokens')).toBeInTheDocument()
  })

  const token = { id: 't1', name: 'ci', scopes: ['monitors:read'], created_at: '2026-12-01T00:00:00Z', expired: false }

  it('scope picker lists only the scopes the role has, in the typed order', async () => {
    mockSession(['tokens:read', 'monitors:read', 'audit:read'])
    server.use(listPasskeys([pk('p1', 'a')]), listTokens())
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'New token' }))
    const group = screen.getByRole('group', { name: 'Scopes' })
    const names = within(group).getAllByRole('checkbox').map((b) => b.id.replace('nt-scope-', ''))
    expect(names).toEqual(SCOPES.filter((s) => ['tokens:read', 'monitors:read', 'audit:read'].includes(s)))
  })

  it('scope picker lists all 19 ScopeDto values and pre-checks none', async () => {
    mockSession([...SCOPES])
    server.use(listPasskeys([pk('p1', 'a')]), listTokens())
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'New token' }))
    const group = screen.getByRole('group', { name: 'Scopes' })
    const boxes = within(group).getAllByRole('checkbox')
    expect(boxes).toHaveLength(19)
    expect(SCOPES).toHaveLength(19)
    for (const b of boxes) expect(b).not.toBeChecked()
    for (const s of SCOPES) expect(within(group).getByLabelText(s)).toBeInTheDocument()
  })

  it('requires at least one scope', async () => {
    mockSession(['monitors:read'])
    let calls = 0
    server.use(
      listPasskeys([pk('p1', 'a')]),
      listTokens(),
      http.post('/api/v1/account/tokens', () => (calls++, problem(500, 'x', 'x'))),
    )
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'New token' }))
    await u.type(screen.getByLabelText('Name'), 'ci')
    await u.click(screen.getByRole('button', { name: 'Create token' }))
    expect(await screen.findByText('Choose at least one scope')).toBeInTheDocument()
    expect(calls).toBe(0)
  })

  it('create token with checked scopes and optional expires_in_days shows token in ShowOnceDialog', async () => {
    mockSession(['monitors:read', 'audit:read'])
    const bodies: unknown[] = []
    server.use(
      listPasskeys([pk('p1', 'a')]),
      listTokens(),
      http.post('/api/v1/account/tokens', async ({ request }) => {
        bodies.push(await request.json())
        return HttpResponse.json({ ...token, token: 'SECRET-TOKEN', scopes: ['monitors:read', 'audit:read'] }, { status: 201 })
      }),
    )
    const { qc } = await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'New token' }))
    await u.type(screen.getByLabelText('Name'), 'ci')
    await u.click(screen.getByLabelText('monitors:read'))
    await u.click(screen.getByLabelText('audit:read'))
    await u.type(screen.getByLabelText('Expires in (days)'), '30')
    await u.click(screen.getByRole('button', { name: 'Create token' }))
    expect(await screen.findByText('SECRET-TOKEN')).toBeInTheDocument()
    expectNoSecretInMutations(qc, 'SECRET-TOKEN')
    const done = screen.getByRole('button', { name: 'Done' })
    expect(done).toBeDisabled()
    await u.click(screen.getByLabelText("I've copied it"))
    expect(done).toBeEnabled()
    expect(bodies).toEqual([{ name: 'ci', scopes: ['monitors:read', 'audit:read'], expires_in_days: 30 }])
  })

  it('omits expires_in_days when left empty', async () => {
    mockSession(['monitors:read', 'nodes:read'])
    const bodies: unknown[] = []
    server.use(
      listPasskeys([pk('p1', 'a')]),
      listTokens(),
      http.post('/api/v1/account/tokens', async ({ request }) => {
        bodies.push(await request.json())
        return HttpResponse.json({ ...token, token: 'S2' }, { status: 201 })
      }),
    )
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'New token' }))
    await u.type(screen.getByLabelText('Name'), 'ci')
    await u.click(screen.getByLabelText('nodes:read'))
    await u.click(screen.getByRole('button', { name: 'Create token' }))
    expect(await screen.findByText('S2')).toBeInTheDocument()
    expect(bodies).toEqual([{ name: 'ci', scopes: ['nodes:read'] }])
  })

  it('revoke token → confirm → DELETE /account/tokens/{id}', async () => {
    mockSession(['monitors:read'])
    let deleted = false
    server.use(
      listPasskeys([pk('p1', 'a')]),
      http.get('/api/v1/account/tokens', () => HttpResponse.json({ items: deleted ? [] : [token] })),
      http.delete('/api/v1/account/tokens/t1', () => {
        deleted = true
        return new HttpResponse(null, { status: 204 })
      }),
    )
    await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Revoke ci' }))
    await u.click(screen.getByRole('button', { name: 'Revoke token' }))
    await waitFor(() => expect(deleted).toBe(true))
    await waitFor(() => expect(screen.queryByText('ci')).toBeNull())
  })
})

describe('sign out everywhere', () => {
  it('confirm → POST /account/sessions/revoke → /login', async () => {
    mockSession(['monitors:read'])
    let revoked = false
    server.use(
      listPasskeys([pk('p1', 'a')]),
      listTokens(),
      http.post('/api/v1/account/sessions/revoke', () => {
        revoked = true
        return new HttpResponse(null, { status: 204 })
      }),
    )
    const { router } = await renderApp('/account')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'Sign out everywhere' }))
    await u.click(screen.getByRole('button', { name: 'Sign out all sessions' }))
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'))
    expect(revoked).toBe(true)
  })
})
