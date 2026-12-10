import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../../test/app'
import { ID, mockSession, monitor, problem, schedule, WRITE } from '../../../test/monitors'
import { server } from '../../../test/msw'

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

describe('monitor form', () => {
  it('switching check type swaps the fields', async () => {
    mockSession(WRITE)
    await renderApp('/monitors/new')
    const user = userEvent.setup()
    expect(await screen.findByLabelText('URL')).toBeInTheDocument()
    await user.selectOptions(screen.getByLabelText('Check type'), 'tcp')
    expect(screen.queryByLabelText('URL')).toBeNull()
    expect(screen.getByLabelText('Host')).toBeInTheDocument()
    expect(screen.getByLabelText('Port')).toBeInTheDocument()
    await user.selectOptions(screen.getByLabelText('Check type'), 'heartbeat')
    expect(screen.getByLabelText('Grace (seconds)')).toBeInTheDocument()
    expect(screen.queryByLabelText('Host')).toBeNull()
    await user.selectOptions(screen.getByLabelText('Check type'), 'dns')
    expect(screen.getByLabelText('Record type')).toBeInTheDocument()
    await user.selectOptions(screen.getByLabelText('Check type'), 'tls')
    expect(screen.getByLabelText('Minimum days remaining')).toBeInTheDocument()
  })

  it('switching http to dns directly clears the list field text and sends matching values', async () => {
    mockSession(WRITE)
    let body: { check: Record<string, unknown> } | undefined
    server.use(
      http.post('/api/v1/monitors', async ({ request }) => {
        body = (await request.json()) as typeof body
        return HttpResponse.json(monitor(), { status: 201, headers: { ETag: '"r1"' } })
      }),
      http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor())),
      http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
    )
    await renderApp('/monitors/new')
    const user = userEvent.setup()
    await user.type(await screen.findByLabelText('Expected status codes'), '200, 204')
    await user.selectOptions(screen.getByLabelText('Check type'), 'dns')
    expect(screen.getByLabelText('Expected values')).toHaveValue('')
    await user.type(screen.getByLabelText('Name'), 'd')
    await user.type(screen.getByLabelText('Record name'), 'example.com')
    await user.click(screen.getByRole('button', { name: 'Create monitor' }))
    await waitFor(() => expect(body).toBeDefined())
    expect(body!.check.expected).toEqual([])
  })

  it('422 from the API puts the message on the named field via applyFieldErrors', async () => {
    mockSession(WRITE)
    server.use(
      http.post('/api/v1/monitors', () =>
        problem(422, 'validation-failed', 'Validation failed', {
          errors: [{ path: 'check.url', message: 'host is not resolvable' }],
        }),
      ),
    )
    await renderApp('/monitors/new')
    const user = userEvent.setup()
    await user.type(await screen.findByLabelText('Name'), 'site')
    await user.type(screen.getByLabelText('URL'), 'https://nope.example')
    await user.click(screen.getByRole('button', { name: 'Create monitor' }))
    expect(await screen.findByText('host is not resolvable')).toBeInTheDocument()
    expect(screen.getByLabelText('URL')).toHaveAttribute('aria-invalid', 'true')
  })

  it('creates an http monitor and opens it', async () => {
    mockSession(WRITE)
    let body: unknown
    server.use(
      http.post('/api/v1/monitors', async ({ request }) => {
        body = await request.json()
        return HttpResponse.json(monitor(), { status: 201, headers: { ETag: '"r1"' } })
      }),
      http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor(), { headers: { ETag: '"r1"' } })),
      http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
    )
    const { router } = await renderApp('/monitors/new')
    const user = userEvent.setup()
    await user.type(await screen.findByLabelText('Name'), 'site')
    await user.type(screen.getByLabelText('URL'), 'https://example.com')
    await user.type(screen.getByLabelText('Expected status codes'), '200, 204')
    await user.click(screen.getByRole('button', { name: 'Create monitor' }))
    await waitFor(() => expect(router.state.location.pathname).toBe(`/monitors/${ID}`))
    expect(body).toMatchObject({
      name: 'site',
      interval_seconds: 60,
      enabled: true,
      check: { type: 'http', url: 'https://example.com', expected_status: [200, 204], body_contains: null },
    })
  })

  it('shows client-side validation without calling the API', async () => {
    mockSession(WRITE)
    await renderApp('/monitors/new')
    const user = userEvent.setup()
    await user.type(await screen.findByLabelText('Name'), 'x')
    await user.type(screen.getByLabelText('URL'), 'not a url')
    await user.click(screen.getByRole('button', { name: 'Create monitor' }))
    expect(await screen.findByText('Must be an http or https URL without credentials')).toBeInTheDocument()
  })

  describe('run-on modes', () => {
    const detailMocks = () =>
      server.use(
        http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor(), { headers: { ETag: '"e1"' } })),
        http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
        http.get(`/api/v1/monitors/${ID}/schedule`, () => HttpResponse.json(schedule())),
      )

    it('new monitor defaults to rotating', async () => {
      mockSession(WRITE)
      let body: { policy?: { mode: string } } | undefined
      server.use(
        http.post('/api/v1/monitors', async ({ request }) => {
          body = (await request.json()) as typeof body
          return HttpResponse.json(monitor(), { status: 201, headers: { ETag: '"r1"' } })
        }),
        http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor())),
        http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
        http.get(`/api/v1/monitors/${ID}/schedule`, () => HttpResponse.json(schedule())),
      )
      await renderApp('/monitors/new')
      const user = userEvent.setup()
      expect(await screen.findByLabelText('Run on')).toHaveDisplayValue('One node, rotating')
      await user.type(screen.getByLabelText('Name'), 'w')
      await user.type(screen.getByLabelText('URL'), 'https://example.com')
      await user.click(screen.getByRole('button', { name: 'Create monitor' }))
      await waitFor(() => expect(body).toBeDefined())
      expect(body!.policy!.mode).toBe('round_robin')
    })

    it('a heartbeat monitor has no Run on and is sent as every eligible node', async () => {
      mockSession(WRITE)
      let body: { policy?: { mode: string } } | undefined
      server.use(
        http.post('/api/v1/monitors', async ({ request }) => {
          body = (await request.json()) as typeof body
          return HttpResponse.json(monitor(), { status: 201, headers: { ETag: '"r1"' } })
        }),
        http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor())),
        http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
        http.get(`/api/v1/monitors/${ID}/schedule`, () => HttpResponse.json(schedule())),
      )
      await renderApp('/monitors/new')
      const user = userEvent.setup()
      expect(await screen.findByLabelText('Run on')).toHaveDisplayValue('One node, rotating')
      await user.selectOptions(screen.getByLabelText('Check type'), 'heartbeat')
      // Pinged, not checked: where checks run does not apply.
      expect(screen.queryByLabelText('Run on')).toBeNull()
      expect(screen.getByText(/Heartbeat monitors are pinged, not checked/)).toBeInTheDocument()
      await user.type(screen.getByLabelText('Name'), 'nightly')
      await user.click(screen.getByRole('button', { name: 'Create monitor' }))
      await waitFor(() => expect(body).toBeDefined())
      expect(body!.policy).toEqual({ mode: 'all_eligible' })
    })

    it('one-runner hides health rule fields', async () => {
      mockSession(WRITE)
      await renderApp('/monitors/new')
      const user = userEvent.setup()
      await user.click(await screen.findByRole('button', { name: /Health policy/ }))
      expect(screen.getByLabelText('Fail after')).toBeInTheDocument()
      expect(screen.getByLabelText('Recover after')).toBeInTheDocument()
      expect(screen.getByText(/health follows the newest run/)).toBeInTheDocument()
      expect(screen.queryByLabelText('Rule')).toBeNull()
      expect(screen.queryByLabelText('Minimum fresh verdicts')).toBeNull()
      await user.selectOptions(screen.getByLabelText('Run on'), 'single')
      expect(screen.queryByLabelText('Rule')).toBeNull()
      await user.selectOptions(screen.getByLabelText('Run on'), 'all_eligible')
      expect(screen.getByLabelText('Rule')).toBeInTheDocument()
      expect(screen.getByLabelText('Minimum fresh verdicts')).toBeInTheDocument()
      await user.selectOptions(screen.getByLabelText('Rule'), 'regions')
      expect(screen.getByLabelText('Health regions')).toBeInTheDocument()
    })

    it('leaving a multi-runner mode resets the rules the backend rejects, visibly', async () => {
      mockSession(WRITE)
      let body: { health?: Record<string, unknown> } | undefined
      server.use(
        http.get(`/api/v1/monitors/${ID}`, () =>
          HttpResponse.json(
            monitor({ health: { fail_after: 4, recover_after: 3, min_fresh: 3, rule: 'regions', regions: ['eu'] } }),
            { headers: { ETag: '"e1"' } },
          ),
        ),
        http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
        http.put(`/api/v1/monitors/${ID}`, async ({ request }) => {
          body = (await request.json()) as typeof body
          return HttpResponse.json(monitor(), { headers: { ETag: '"e2"' } })
        }),
      )
      await renderApp(`/monitors/${ID}`)
      const user = userEvent.setup()
      await user.click(await screen.findByRole('button', { name: 'Edit' }))
      expect(screen.getByLabelText('Rule')).toHaveValue('regions')
      expect(screen.getByLabelText('Minimum fresh verdicts')).toHaveValue(3)
      expect(screen.queryByText(/they were reset/)).toBeNull()
      await user.selectOptions(screen.getByLabelText('Run on'), 'round_robin')
      expect(
        screen.getByText('Health rule and fresh verdicts apply only when several nodes check; they were reset.'),
      ).toBeInTheDocument()
      // Back to a multi-runner mode: the reset values are what the form holds.
      await user.selectOptions(screen.getByLabelText('Run on'), 'all_eligible')
      expect(screen.getByLabelText('Rule')).toHaveValue('majority')
      expect(screen.getByLabelText('Minimum fresh verdicts')).toHaveValue(1)
      await user.selectOptions(screen.getByLabelText('Run on'), 'round_robin')
      await user.click(screen.getByRole('button', { name: 'Save changes' }))
      await waitFor(() => expect(body).toBeDefined())
      expect(body!.health).toEqual({ fail_after: 4, recover_after: 3, min_fresh: 1, rule: 'majority', regions: [] })
    })

    it('saving a multi-runner monitor untouched sends its stored health', async () => {
      mockSession(WRITE)
      const stored = { fail_after: 4, recover_after: 3, min_fresh: 2, rule: 'all' }
      let body: { health?: unknown } | undefined
      server.use(
        http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor({ health: stored }), { headers: { ETag: '"e1"' } })),
        http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
        http.put(`/api/v1/monitors/${ID}`, async ({ request }) => {
          body = (await request.json()) as typeof body
          return HttpResponse.json(monitor(), { headers: { ETag: '"e2"' } })
        }),
      )
      await renderApp(`/monitors/${ID}`)
      const user = userEvent.setup()
      await user.click(await screen.findByRole('button', { name: 'Edit' }))
      await user.click(screen.getByRole('button', { name: 'Save changes' }))
      await waitFor(() => expect(body).toBeDefined())
      // The form holds an empty region list for the other rules, and the server reads it as none.
      expect(body!.health).toEqual({ ...stored, regions: [] })
    })

    it('stored all_eligible keeps its mode and shows the hint', async () => {
      mockSession(WRITE)
      let body: { policy?: { mode: string } } | undefined
      detailMocks()
      server.use(
        http.put(`/api/v1/monitors/${ID}`, async ({ request }) => {
          body = (await request.json()) as typeof body
          return HttpResponse.json(monitor(), { headers: { ETag: '"e2"' } })
        }),
      )
      await renderApp(`/monitors/${ID}`)
      const user = userEvent.setup()
      await user.click(await screen.findByRole('button', { name: 'Edit' }))
      expect(screen.getByLabelText('Run on')).toHaveDisplayValue('Every eligible node')
      expect(screen.getByText('Every node checks this monitor. Rotating sends one request per interval.')).toBeInTheDocument()
      await user.click(screen.getByRole('button', { name: 'Save changes' }))
      await waitFor(() => expect(body).toBeDefined())
      expect(body!.policy!.mode).toBe('all_eligible')
    })
  })

  describe('health policy', () => {
    const okHandlers = (onBody: (b: never) => void) => [
      http.post('/api/v1/monitors', async ({ request }) => {
        onBody((await request.json()) as never)
        return HttpResponse.json(monitor(), { status: 201, headers: { ETag: '"r1"' } })
      }),
      http.get(`/api/v1/monitors/${ID}`, () => HttpResponse.json(monitor())),
      http.get(`/api/v1/monitors/${ID}/revisions`, () => HttpResponse.json({ items: [] })),
    ]
    async function fillBasics() {
      const user = userEvent.setup()
      await user.type(await screen.findByLabelText('Name'), 'site')
      await user.type(screen.getByLabelText('URL'), 'https://example.com')
      return user
    }

    it('is collapsed, shows the defaults when opened, and is omitted from a new monitor that keeps them', async () => {
      mockSession(WRITE)
      let body: Record<string, unknown> | undefined
      server.use(...okHandlers((b) => (body = b)))
      await renderApp('/monitors/new')
      const user = await fillBasics()
      expect(screen.queryByLabelText('Fail after')).toBeNull()
      await user.click(screen.getByRole('button', { name: /Health policy/ }))
      expect(screen.getByLabelText('Fail after')).toHaveValue(2)
      expect(screen.getByLabelText('Recover after')).toHaveValue(2)
      // A new monitor rotates; the rule and min_fresh show where several nodes check.
      await user.selectOptions(screen.getByLabelText('Run on'), 'all_eligible')
      expect(screen.getByLabelText('Minimum fresh verdicts')).toHaveValue(1)
      expect(screen.getByLabelText('Rule')).toHaveValue('majority')
      await user.click(screen.getByRole('button', { name: 'Create monitor' }))
      await waitFor(() => expect(body).toBeDefined())
      expect(body).not.toHaveProperty('health')
    })

    it('sends a changed policy', async () => {
      mockSession(WRITE)
      let body: { health?: Record<string, unknown> } | undefined
      server.use(...okHandlers((b) => (body = b)))
      await renderApp('/monitors/new')
      const user = await fillBasics()
      await user.click(screen.getByRole('button', { name: /Health policy/ }))
      await user.selectOptions(screen.getByLabelText('Run on'), 'all_eligible')
      await user.selectOptions(screen.getByLabelText('Rule'), 'regions')
      await user.type(screen.getByLabelText('Health regions'), 'eu, us')
      await user.clear(screen.getByLabelText('Fail after'))
      await user.type(screen.getByLabelText('Fail after'), '4')
      await user.type(screen.getByLabelText('Freshness window (seconds)'), '300')
      await user.click(screen.getByRole('button', { name: 'Create monitor' }))
      await waitFor(() => expect(body).toBeDefined())
      expect(body!.health).toMatchObject({ rule: 'regions', regions: ['eu', 'us'], fail_after: 4, freshness_seconds: 300 })
    })

    it('blocks a too-short freshness window using the interval', async () => {
      mockSession(WRITE)
      await renderApp('/monitors/new')
      const user = await fillBasics()
      await user.click(screen.getByRole('button', { name: /Health policy/ }))
      await user.type(screen.getByLabelText('Freshness window (seconds)'), '100')
      await user.click(screen.getByRole('button', { name: 'Create monitor' }))
      expect(await screen.findByText(/At least 120 seconds/)).toBeInTheDocument()
    })

    it.each(['health.freshness_secs', 'health.freshness_seconds'])('a 422 on %s lands on the freshness field', async (path) => {
      mockSession(WRITE)
      server.use(
        http.post('/api/v1/monitors', () =>
          problem(422, 'validation-failed', 'Validation failed', { errors: [{ path, message: 'too short for this interval' }] }),
        ),
      )
      await renderApp('/monitors/new')
      const user = await fillBasics()
      await user.click(screen.getByRole('button', { name: 'Create monitor' }))
      expect(await screen.findByText('too short for this interval')).toBeInTheDocument()
      expect(screen.getByLabelText('Freshness window (seconds)')).toHaveAttribute('aria-invalid', 'true')
    })
  })
})
