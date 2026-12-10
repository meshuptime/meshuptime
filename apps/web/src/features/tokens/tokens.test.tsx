import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { SCOPES } from '@/features/account/scopes'
import { renderApp } from '../../../test/app'
import { mockSession, sessionBody } from '../../../test/monitors'
import { server } from '../../../test/msw'
import { expectNoSecretInMutations } from '../../../test/secrets'

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

const UA = '00000000-0000-0000-0000-0000000000a1'
const UB = '00000000-0000-0000-0000-0000000000b2'
const base = { created_by: `user:${UA}`, created_at: '2026-12-01T00:00:00Z', expired: false }
const tokens = [
  { ...base, id: 't1', kind: 'personal', user_id: UA, name: 'ci-deploy', scopes: ['monitors:read', 'monitors:write'], expires_at: '2030-01-01T00:00:00Z' },
  { ...base, id: 't2', kind: 'personal', user_id: UB, name: 'old', scopes: ['audit:read'], expired: true, expires_at: '2026-02-01T00:00:00Z' },
  { ...base, id: 't3', kind: 'cluster', user_id: null, name: 'forever', scopes: ['nodes:read'] },
]

describe('admin tokens', () => {
  it('lists both kinds with owner or dash', async () => {
    mockSession(['tokens:read'])
    server.use(http.get('/api/v1/tokens', () => HttpResponse.json({ items: tokens })))
    await renderApp('/tokens')
    expect(await screen.findByText('ci-deploy')).toBeInTheDocument()
    const personal = screen.getByText('ci-deploy').closest('tr')!
    expect(within(personal).getByText('Personal')).toBeInTheDocument()
    expect(within(personal).getByText(UA)).toBeInTheDocument()
    const cluster = screen.getByText('forever').closest('tr')!
    expect(within(cluster).getByText('Cluster')).toBeInTheDocument()
    expect(within(cluster).getByText('—')).toBeInTheDocument()
    expect(screen.getByText('monitors:write')).toBeInTheDocument()
    expect(screen.getByText('Expired')).toBeInTheDocument()
    expect(screen.getByText('Never')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Revoke' })).toBeNull()
  })

  it('shows the owner label with the raw id beneath it, or the id alone when the label is absent', async () => {
    mockSession(['tokens:read'])
    server.use(
      http.get('/api/v1/tokens', () =>
        HttpResponse.json({ items: [{ ...tokens[0], user_label: 'alice' }, tokens[1]] }),
      ),
    )
    await renderApp('/tokens')
    expect(await screen.findByText('alice')).toBeInTheDocument()
    // The labelled owner keeps its raw id beneath; the unlabelled one shows the id alone.
    expect(within(screen.getByText('ci-deploy').closest('tr')!).getByText(UA)).toBeInTheDocument()
    expect(within(screen.getByText('old').closest('tr')!).getByText(UB)).toBeInTheDocument()
    expect(screen.getAllByText('alice')).toHaveLength(1)
  })

  it('revoke asks for confirmation then DELETEs', async () => {
    mockSession(['tokens:read', 'tokens:write'])
    let calls = 0
    server.use(
      http.get('/api/v1/tokens', () => HttpResponse.json({ items: tokens })),
      http.delete('/api/v1/tokens/t1', () => (calls++, new HttpResponse(null, { status: 204 }))),
    )
    await renderApp('/tokens')
    const u = userEvent.setup()
    await screen.findByText('ci-deploy')
    await u.click(within(screen.getByText('ci-deploy').closest('tr')!).getByRole('button', { name: 'Revoke' }))
    expect(calls).toBe(0)
    await u.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Revoke token' }))
    await waitFor(() => expect(calls).toBe(1))
  })

  it('hides create without tokens:write', async () => {
    mockSession(['tokens:read'])
    server.use(http.get('/api/v1/tokens', () => HttpResponse.json({ items: tokens })))
    await renderApp('/tokens')
    await screen.findByText('ci-deploy')
    expect(screen.queryByRole('button', { name: 'New cluster token' })).toBeNull()
  })

  it('filters by kind', async () => {
    mockSession(['tokens:read'])
    const kinds: (string | null)[] = []
    server.use(
      http.get('/api/v1/tokens', ({ request }) => {
        const kind = new URL(request.url).searchParams.get('kind')
        kinds.push(kind)
        return HttpResponse.json({ items: tokens.filter((t) => !kind || t.kind === kind) })
      }),
    )
    await renderApp('/tokens')
    const u = userEvent.setup()
    await screen.findByText('ci-deploy')
    await u.selectOptions(screen.getByLabelText('Kind'), 'Cluster')
    await waitFor(() => expect(screen.queryByText('ci-deploy')).toBeNull())
    expect(screen.getByText('forever')).toBeInTheDocument()
    expect(kinds).toEqual([null, 'cluster'])
  })

  describe('bootstrap tokens', () => {
    const boot = { ...base, id: 'b1', kind: 'bootstrap', user_id: null, name: 'setup-token', scopes: [] as string[] }

    it('labels empty scopes as full admin with an explanation, and leaves other rows alone', async () => {
      mockSession(['tokens:read'])
      server.use(http.get('/api/v1/tokens', () => HttpResponse.json({ items: [boot, tokens[0]] })))
      await renderApp('/tokens')
      const row = (await screen.findByText('setup-token')).closest('tr')!
      expect(within(row).getByText('Bootstrap')).toBeInTheDocument()
      expect(within(row).getByText('Full admin (bootstrap)')).toBeInTheDocument()
      expect(
        within(row).getByText(/Acts as a full admin \(every permission, can mint tokens and create users, no recent sign-in needed\) until revoked/),
      ).toBeInTheDocument()
      expect(
        within(row).getByText(/the token used for setup is revoked automatically, and only that one, when the new admin’s passkey enrollment finishes/),
      ).toBeInTheDocument()
      expect(within(row).queryByText('From config file')).toBeNull()
      const other = screen.getByText('ci-deploy').closest('tr')!
      expect(within(other).queryByText('Full admin (bootstrap)')).toBeNull()
      expect(within(other).getByText('monitors:read')).toBeInTheDocument()
    })

    it('warns on revoke for bootstrap rows only', async () => {
      mockSession(['tokens:read', 'tokens:write'])
      server.use(http.get('/api/v1/tokens', () => HttpResponse.json({ items: [boot, tokens[0]] })))
      await renderApp('/tokens')
      const u = userEvent.setup()
      await u.click(within((await screen.findByText('setup-token')).closest('tr')!).getByRole('button', { name: 'Revoke' }))
      const dialog = screen.getByRole('dialog')
      expect(within(dialog).getByText(/Automation or a headless setup using it loses access/)).toBeInTheDocument()
      expect(within(dialog).getByText(/stops working as soon as the revocation reaches each node/)).toBeInTheDocument()
      expect(within(dialog).queryByText(/bootstrap_token_file/)).toBeNull()
      expect(within(dialog).queryByText(/founding node generated/)).toBeNull()
      await u.click(within(dialog).getByRole('button', { name: 'Cancel' }))
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
      await u.click(within(screen.getByText('ci-deploy').closest('tr')!).getByRole('button', { name: 'Revoke' }))
      expect(within(screen.getByRole('dialog')).queryByText(/headless/)).toBeNull()
    })

    it('keys the revoke sentence on the bootstrap token name, and dates the file token as config', async () => {
      mockSession(['tokens:read', 'tokens:write'])
      const file = { ...boot, id: 'b2', name: 'bootstrap (file)', created_at: '1970-01-01T00:00:00Z' }
      const gen = { ...boot, id: 'b3', name: 'bootstrap (generated)' }
      server.use(http.get('/api/v1/tokens', () => HttpResponse.json({ items: [file, gen] })))
      await renderApp('/tokens')
      const u = userEvent.setup()
      const fileRow = (await screen.findByText('bootstrap (file)')).closest('tr')!
      const genRow = screen.getByText('bootstrap (generated)').closest('tr')!
      expect(within(fileRow).getByText('From config file')).toBeInTheDocument()
      expect(within(genRow).queryByText('From config file')).toBeNull()
      await u.click(within(fileRow).getByRole('button', { name: 'Revoke' }))
      let dialog = screen.getByRole('dialog')
      expect(within(dialog).getByText(/Automation or a headless setup using it loses access/)).toBeInTheDocument()
      expect(within(dialog).getByText(/Once revoked it stays revoked, even if the file stays configured/)).toBeInTheDocument()
      await u.click(within(dialog).getByRole('button', { name: 'Cancel' }))
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
      await u.click(within(genRow).getByRole('button', { name: 'Revoke' }))
      dialog = screen.getByRole('dialog')
      expect(within(dialog).getByText(/a founding node generated and logged once. If you didn’t expect it, revoke it/)).toBeInTheDocument()
      expect(within(dialog).queryByText(/stays revoked/)).toBeNull()
    })

    it('filters by the bootstrap kind on the server', async () => {
      mockSession(['tokens:read'])
      const kinds: (string | null)[] = []
      server.use(
        http.get('/api/v1/tokens', ({ request }) => {
          const kind = new URL(request.url).searchParams.get('kind')
          kinds.push(kind)
          return HttpResponse.json({ items: [boot, ...tokens].filter((t) => !kind || t.kind === kind) })
        }),
      )
      await renderApp('/tokens')
      await screen.findByText('setup-token')
      await userEvent.selectOptions(screen.getByLabelText('Kind'), 'Bootstrap')
      await waitFor(() => expect(screen.queryByText('ci-deploy')).toBeNull())
      expect(kinds).toEqual([null, 'bootstrap'])
    })
  })

  it('mints a cluster token and shows it once', async () => {
    mockSession([...SCOPES])
    const bodies: unknown[] = []
    let listed = 0
    server.use(
      http.get('/api/v1/tokens', () => (listed++, HttpResponse.json({ items: tokens }))),
      http.post('/api/v1/tokens', async ({ request }) => {
        bodies.push(await request.json())
        return HttpResponse.json(
          { id: 't9', name: 'edge', scopes: ['monitors:read'], created_at: '2026-12-06T00:00:00Z', expired: false, token: 'muc_test' },
          { status: 201 },
        )
      }),
    )
    const { qc } = await renderApp('/tokens')
    const u = userEvent.setup()
    await u.click(await screen.findByRole('button', { name: 'New cluster token' }))
    await u.type(screen.getByLabelText('Name'), 'edge')
    await u.click(screen.getByLabelText('monitors:read'))
    await u.click(screen.getByRole('button', { name: 'Create token' }))
    expect(await screen.findByText('muc_test')).toBeInTheDocument()
    expectNoSecretInMutations(qc, 'muc_test')
    expect(bodies).toEqual([{ name: 'edge', scopes: ['monitors:read'] }])
    await u.click(screen.getByLabelText("I've copied it"))
    await u.click(screen.getByRole('button', { name: 'Done' }))
    expect(screen.queryByText('muc_test')).toBeNull()
    await waitFor(() => expect(listed).toBeGreaterThan(1))
    expectNoSecretInMutations(qc, 'muc_test')
  })

  it('shows a token principal as Cluster token', async () => {
    server.use(
      http.get('/api/v1/auth/session', () =>
        HttpResponse.json({ ...sessionBody(['tokens:read']), principal: { kind: 'token', user: null }, via: 'cluster_token' }),
      ),
      http.get('/api/v1/tokens', () => HttpResponse.json({ items: [] })),
    )
    await renderApp('/tokens')
    expect(await screen.findByRole('button', { name: 'User menu' })).toHaveTextContent('Cluster token')
  })
})
