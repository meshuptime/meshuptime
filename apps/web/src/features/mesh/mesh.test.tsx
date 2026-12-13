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

const READ = ['mesh:read']
const WRITE = ['mesh:read', 'mesh:write']

const peer = (id: string, name: string, liveness = 'alive') => ({
  id, name, region: 'eu', liveness, app_version: '0.1.0', schema_version: 1,
})

const mesh = (over: object = {}) => ({
  local_node_id: 'a',
  local_isolated: false,
  peers: [peer('a', 'alpha', 'self'), peer('b', 'bravo')],
  membership: {
    authority: true,
    authorized_members: [
      { node_id: 'a', name: 'alpha', role: 'full' },
      { node_id: 'b', name: 'bravo', role: 'worker' },
    ],
    revoked: ['rev-node-1'],
    reachable_peers: [{ node_id: 'b', name: 'bravo', role: 'worker', authority: false, verified_at: '2026-12-06T09:00:00Z' }],
    replication_peers: ['repl-node-1'],
    api_replicas: [],
    workers: ['b'],
  },
  ...over,
})

const getMesh = (m: object = mesh()) => http.get('/api/v1/mesh', () => HttpResponse.json(m))

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

async function openRevoke(name: string) {
  const user = userEvent.setup()
  const region = await screen.findByRole('region', { name: 'Authorized members' })
  const row = within(region).getByText(name).closest('tr')!
  await user.click(within(row).getByRole('button', { name: `Revoke ${name}` }))
  return user
}

describe('mesh', () => {
  it('shows the local_isolated warning when true', async () => {
    mockSession(READ)
    server.use(getMesh(mesh({ local_isolated: true })))
    await renderApp('/mesh')
    expect(await screen.findByText(/This node is isolated/)).toBeInTheDocument()
  })

  it('has no isolation warning when false', async () => {
    mockSession(READ)
    server.use(getMesh())
    await renderApp('/mesh')
    await screen.findByRole('region', { name: 'Peers' })
    expect(screen.queryByText(/This node is isolated/)).toBeNull()
  })

  it('membership lists authorized, revoked, replication peers', async () => {
    mockSession(READ)
    server.use(getMesh())
    await renderApp('/mesh')
    const auth = await screen.findByRole('region', { name: 'Authorized members' })
    expect(within(auth).getByText('bravo')).toBeInTheDocument()
    expect(within(auth).getByText('worker')).toBeInTheDocument()
    expect(within(screen.getByRole('region', { name: 'Revoked' })).getByText('rev-node-1')).toBeInTheDocument()
    expect(within(screen.getByRole('region', { name: 'Replication peers' })).getByText('repl-node-1')).toBeInTheDocument()
  })

  it('create enrollment (mesh:write) shows the package in ShowOnceDialog with expires_at', async () => {
    mockSession(WRITE)
    let body: unknown
    server.use(
      getMesh(),
      http.post('/api/v1/mesh/enrollments', async ({ request }) => {
        body = await request.json()
        return HttpResponse.json(
          { package: 'PKG-SECRET-123', enrollment_id: 'e1', expires_at: '2030-01-02T03:04:05Z', endpoints: ['10.0.0.1:7000'] },
          { status: 201 },
        )
      }),
    )
    const { qc } = await renderApp('/mesh')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Add node' }))
    await user.type(screen.getByLabelText('Name'), 'delta')
    await user.selectOptions(screen.getByLabelText('Role'), 'api')
    await user.click(screen.getByRole('button', { name: 'Create enrollment' }))
    expect(await screen.findByText('PKG-SECRET-123')).toBeInTheDocument()
    expectNoSecretInMutations(qc, 'PKG-SECRET-123')
    expect(body).toMatchObject({ name: 'delta', role: 'api' })
    expect(screen.getByText(/2030/)).toBeInTheDocument()
    expect(screen.getByText(/meshuptime serve --join <file>/)).toBeInTheDocument()
  })

  it('revoke asks confirmation with a reason and POSTs /mesh/nodes/{id}/revoke', async () => {
    mockSession(WRITE)
    let body: unknown
    let calls = 0
    server.use(
      getMesh(),
      http.post('/api/v1/mesh/nodes/b/revoke', async ({ request }) => {
        calls++
        body = await request.json()
        return new HttpResponse(null, { status: 204 })
      }),
    )
    await renderApp('/mesh')
    const user = await openRevoke('bravo')
    expect(calls).toBe(0)
    await user.type(screen.getByLabelText('Reason'), 'decommissioned')
    await user.click(screen.getByRole('button', { name: 'Revoke node' }))
    await waitFor(() => expect(calls).toBe(1))
    expect(body).toEqual({ reason: 'decommissioned' })
  })

  it('distinguishes members with the same name and confirms the exact ID being revoked', async () => {
    mockSession(WRITE)
    const ids = ['12345678-0000-4000-a000-aaaaaaaaaaaa', '12345678-0000-4000-a000-bbbbbbbbbbbb']
    server.use(getMesh(mesh({
      peers: ids.map((id, i) => peer(id, 'edge', i ? 'down' : 'alive')),
      membership: { ...mesh().membership, authorized_members: ids.map((node_id) => ({ node_id, name: 'edge', role: 'worker' })) },
    })))
    await renderApp('/mesh')
    const region = await screen.findByRole('region', { name: 'Authorized members' })
    await userEvent.setup().click(within(region).getByRole('button', { name: /Revoke edge.*bbbbbbbb/ }))
    expect(screen.getByRole('dialog')).toHaveTextContent(ids[1])
    expect(screen.getByRole('dialog')).not.toHaveTextContent(ids[0])
  })

  it('uses the complete IDs if duplicate names also share an ID suffix', async () => {
    mockSession(READ)
    const ids = ['12345678-0000-4000-a000-0000abcdabcd', '12345678-0000-4000-b000-0000abcdabcd']
    server.use(getMesh(mesh({ peers: ids.map((id) => peer(id, 'edge')) })))
    await renderApp('/mesh')
    const peers = await screen.findByRole('region', { name: 'Peers' })
    for (const id of ids) expect(within(peers).getByText(`edge · ${id}`)).toBeInTheDocument()
  })

  it('preserves a peer rename without mistaking its membership record for a second node', async () => {
    mockSession(WRITE)
    server.use(getMesh(mesh({ peers: [peer('b', 'renamed')] })))
    await renderApp('/mesh')
    const peers = await screen.findByRole('region', { name: 'Peers' })
    expect(within(peers).getByText('renamed')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Revoke bravo' })).toBeEnabled()
  })

  it('409 self-revocation shows "A node can\'t revoke itself"', async () => {
    mockSession(WRITE)
    // A race: the page thinks another node is local, so Revoke on alpha is enabled and the server refuses.
    server.use(
      getMesh(mesh({ local_node_id: 'z' })),
      http.post('/api/v1/mesh/nodes/a/revoke', () => problem(409, 'self-revocation', 'Conflict')),
    )
    await renderApp('/mesh')
    const user = await openRevoke('alpha')
    await user.click(screen.getByRole('button', { name: 'Revoke node' }))
    expect(await screen.findByText("A node can't revoke itself")).toBeInTheDocument()
  })

  it('Revoke is disabled for the local node with a hint, and enabled for others', async () => {
    mockSession(WRITE)
    server.use(getMesh())
    await renderApp('/mesh')
    const region = await screen.findByRole('region', { name: 'Authorized members' })
    const local = within(region).getByRole('button', { name: 'Revoke alpha' })
    expect(local).toBeDisabled()
    expect(local).toHaveAttribute('title', "This node can't revoke itself")
    expect(within(region).getByRole('button', { name: 'Revoke bravo' })).toBeEnabled()
  })

  it('isolation notice says storage reads are failing, not that the mesh is unreachable', async () => {
    mockSession(READ)
    server.use(getMesh(mesh({ local_isolated: true })))
    await renderApp('/mesh')
    expect(await screen.findByText(/storage reads are failing/)).toBeInTheDocument()
    expect(screen.queryByText(/cannot reach the rest of the mesh/)).toBeNull()
  })

  it('a failed poll keeps the show-once enrollment package on screen and shows an error', async () => {
    mockSession(WRITE)
    let fail = false
    server.use(
      http.get('/api/v1/mesh', () => (fail ? problem(503, 'storage-unavailable', 'Local storage unavailable') : HttpResponse.json(mesh()))),
      http.post('/api/v1/mesh/enrollments', () =>
        HttpResponse.json({ package: 'PKG-SECRET-123', expires_at: '2026-12-06T12:00:00Z', node_id: 'n2', name: 'n2', role: 'full' }),
      ),
    )
    const { qc } = await renderApp('/mesh')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Add node' }))
    await user.type(screen.getByLabelText('Name'), 'n2')
    await user.click(screen.getByRole('button', { name: 'Create enrollment' }))
    expect(await screen.findByText('PKG-SECRET-123')).toBeInTheDocument()
    fail = true
    await act(() => qc.refetchQueries({ queryKey: ['mesh'] }))
    expect(await screen.findAllByText('Local storage unavailable')).not.toHaveLength(0)
    expect(screen.getByText('PKG-SECRET-123')).toBeInTheDocument()
  })

  it('409 mesh-not-managed shows the standalone notice', async () => {
    mockSession(WRITE)
    server.use(getMesh(), http.post('/api/v1/mesh/enrollments', () => problem(409, 'mesh-not-managed', 'Conflict')))
    await renderApp('/mesh')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Add node' }))
    await user.type(screen.getByLabelText('Name'), 'delta')
    await user.click(screen.getByRole('button', { name: 'Create enrollment' }))
    expect(await screen.findByText('This node runs standalone')).toBeInTheDocument()
  })

  it('actions hidden without mesh:write', async () => {
    mockSession(READ)
    server.use(getMesh())
    await renderApp('/mesh')
    await screen.findByRole('region', { name: 'Authorized members' })
    expect(screen.queryByRole('button', { name: 'Add node' })).toBeNull()
    expect(screen.queryByRole('button', { name: /^Revoke / })).toBeNull()
  })
})
