import { randomUUID } from 'node:crypto'
import { expect, test, type APIRequestContext, type Locator, type Page } from '@playwright/test'
import { addVirtualAuthenticator, createAdmin } from './support.ts'

// Everything this spec creates carries the run's stamp. Incidents can't be deleted, so a manual incident is left
// resolved, a window cancelled, and the channel and monitor deleted (best effort, in `finally`).
test.use({ hasTouch: true, trace: 'off', screenshot: 'off' })

async function csrfHeaders(request: APIRequestContext): Promise<Record<string, string> | null> {
  const session = await request.get('/api/v1/auth/session')
  if (!session.ok()) return null
  const csrf = ((await session.json()) as { csrf_token?: string }).csrf_token
  return { 'Idempotency-Key': randomUUID(), ...(csrf ? { 'X-CSRF-Token': csrf } : {}) }
}

/** Resolve an incident that is still live. A 404 or an already-resolved incident is fine. */
async function resolveViaApi(request: APIRequestContext, id: string) {
  const headers = await csrfHeaders(request)
  const current = await request.get(`/api/v1/incidents/${id}`)
  if (!headers || !current.ok()) return
  const { lifecycle } = (await current.json()) as { lifecycle: string }
  if (lifecycle === 'open' || lifecycle === 'provisional') await request.post(`/api/v1/incidents/${id}/resolve`, { headers })
}

/** Opens a manual incident through the API, from the page's session, and returns its id. */
async function openIncidentViaApi(request: APIRequestContext, body: { title: string; monitors: string[] }) {
  const headers = await csrfHeaders(request)
  expect(headers).not.toBeNull()
  const res = await request.post('/api/v1/incidents', { headers: headers!, data: { impact: 'major', ...body } })
  expect(res.ok()).toBe(true)
  return ((await res.json()) as { id: string }).id
}

async function cancelWindowViaApi(request: APIRequestContext, id: string) {
  const headers = await csrfHeaders(request)
  const current = await request.get(`/api/v1/incidents/${id}`)
  if (!headers || !current.ok()) return
  const { phase } = (await current.json()) as { phase?: string }
  if (phase === 'scheduled' || phase === 'in_progress') await request.post(`/api/v1/maintenance/${id}/cancel`, { headers })
}

/** DELETE with the current ETag, for channels and monitors. A 404 means it is already gone. */
async function deleteViaApi(request: APIRequestContext, path: string) {
  const headers = await csrfHeaders(request)
  const current = await request.get(path)
  if (!headers || !current.ok()) return
  const etag = current.headers().etag
  if (etag) headers['If-Match'] = etag
  await request.delete(path, { headers })
}

/** Ticks a monitor in a picker by its name. */
const pickMonitor = (scope: Locator, name: string) => scope.getByRole('checkbox', { name }).click()

test('incidents, maintenance, a channel and the notification log work against the real API', async ({ page }) => {
  test.setTimeout(240_000)
  const stamp = Date.now()
  const monitorName = `e2e inc mon ${stamp}`
  const incidentTitle = `e2e incident ${stamp}`
  const windowTitle = `e2e window ${stamp}`
  const channelName = `e2e channel ${stamp}`
  const created: { monitor?: string; incident?: string; window?: string; channel?: string; liveIncident?: string } = {}
  // Record each id the moment the create response arrives, whatever the UI does next, so `finally` can always clean up.
  const CREATE_PATHS: Record<string, keyof typeof created> = {
    '/api/v1/monitors': 'monitor',
    '/api/v1/incidents': 'incident',
    '/api/v1/maintenance': 'window',
    '/api/v1/notification-channels': 'channel',
  }
  const pending: Promise<void>[] = []
  page.on('response', (res) => {
    const key = CREATE_PATHS[new URL(res.url()).pathname]
    if (!key || res.request().method() !== 'POST' || !res.ok()) return
    pending.push(
      res.json().then(
        (body: { id?: string }) => {
          if (body.id) created[key] = body.id
        },
        () => {},
      ),
    )
  })
  await addVirtualAuthenticator(page)
  const token = await createAdmin(`e2e-inc-${stamp}`)

  /** The timeline card's entries: the card titled "Timeline" on an incident's page. */
  const timeline = (p: Page) =>
    p.locator('[data-slot="card"]').filter({ has: p.getByText('Timeline', { exact: true }) }).getByRole('listitem')

  try {
    await test.step('enroll through the link', async () => {
      await page.goto(`/enroll#token=${token}`)
      await page.getByRole('button', { name: 'Create passkey' }).click()
      await expect(page.getByRole('heading', { name: 'Overview', level: 1 })).toBeVisible()
    })

    await test.step('create a monitor', async () => {
      await page.getByRole('link', { name: 'Monitors', exact: true }).click()
      await page.getByRole('link', { name: 'New monitor' }).click()
      await page.getByLabel('Name', { exact: true }).fill(monitorName)
      await page.getByLabel('URL').fill('https://example.com/health')
      await page.getByRole('button', { name: 'Create monitor' }).click()
      await expect(page.getByRole('heading', { name: monitorName })).toBeVisible()
      // The monitor's id arrives with the create response; later steps filter the lists by it.
      await expect.poll(() => created.monitor).toBeTruthy()
    })

    await test.step('open a manual incident: it is listed as open', async () => {
      await page.getByRole('link', { name: 'Incidents', exact: true }).click()
      await page.getByRole('button', { name: 'Open incident' }).click()
      const dialog = page.getByRole('dialog', { name: 'Open incident' })
      await dialog.getByLabel('Title').fill(incidentTitle)
      await pickMonitor(dialog, monitorName)
      await dialog.getByRole('button', { name: 'Open incident' }).click()
      // The form navigates to the new incident.
      await expect(page.getByRole('heading', { name: incidentTitle })).toBeVisible()
      await expect(timeline(page).filter({ hasText: /^Opened/ })).toHaveCount(1)

      // Only this run's monitor's open incidents; the list is newest first, so the incident is on its first page.
      await page.goto(`/incidents?monitor=${created.monitor}`)
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: incidentTitle, exact: true }) })
      await expect(row.getByText('open', { exact: true })).toBeVisible()
      await row.getByRole('link', { name: incidentTitle, exact: true }).click()
      await expect(page.getByRole('heading', { name: incidentTitle })).toBeVisible()
    })

    await test.step('the Overview incidents card shows the API counts and this run\'s incident among the newest', async () => {
      await page.goto('/')
      const card = page.getByRole('region', { name: 'Open incidents' })
      await expect(card.getByTestId('incidents-open')).toHaveText(/^\d+$/)
      await card.locator('summary').press('Enter')
      for (const id of ['kind-auto', 'kind-manual', 'kind-maintenance']) {
        await expect(card.getByTestId(id)).toHaveText(/^\d+$/)
        await expect(card.getByTestId(id)).toBeVisible()
      }
      // Open incidents, newest first: this run's is the newest unless another run opened one in the last seconds.
      const incident = card.getByRole('link', { name: incidentTitle, exact: true })
      await expect(incident).toBeVisible()
      await incident.press('Enter')
      await expect(page.getByRole('heading', { name: incidentTitle })).toBeVisible()
    })

    await test.step('the monitor page lists this run\'s incident', async () => {
      await page.goto(`/monitors/${created.monitor}`)
      await expect(page.getByTestId('incidents-open')).toHaveText(/^[1-9]\d*$/)
      await expect(page.getByRole('link', { name: incidentTitle, exact: true })).toBeVisible()
    })

    await test.step('triage and act from a 390px touch viewport without horizontal scrolling', async () => {
      const desktop = page.viewportSize()!
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto('/monitors')
      const table = page.getByRole('table', { name: 'Monitors' })
      const monitor = table.getByRole('row').filter({ has: page.getByRole('link', { name: monitorName, exact: true }) })
      await expect(table.getByRole('columnheader')).toHaveText(['Name', /Health/])
      await expect(monitor).toBeVisible()
      const health = monitor.getByRole('cell').nth(1)
      await expect(health).not.toHaveText('Loading…')
      const bounds = (await health.boundingBox())!
      expect(bounds.x + bounds.width).toBeLessThanOrEqual(390)

      await page.goto(`/incidents?monitor=${created.monitor}&kind=manual&state=all`)
      const incidentTable = page.getByRole('table', { name: 'Incidents' })
      await expect(incidentTable.getByRole('columnheader')).toHaveText(['Incident', 'Impact', 'Opened'])
      const incident = page.getByRole('link', { name: incidentTitle, exact: true })
      await expect(incident).toBeVisible()
      await expect(incidentTable.getByRole('row').filter({ has: incident }).getByText('major', { exact: true })).toBeInViewport()
      expect(await page.evaluate('document.documentElement.scrollWidth')).toBe(390)
      await incident.tap()
      const acknowledge = page.getByRole('button', { name: 'Acknowledge', exact: true })
      await expect(acknowledge).toHaveAttribute('data-variant', 'default')
      await expect(page.getByRole('button', { name: 'Resolve', exact: true })).toHaveAttribute('data-variant', 'outline')
      await acknowledge.tap()
      await expect(timeline(page).filter({ hasText: /^Acknowledged/ })).toHaveCount(1)
      await expect(page.getByRole('button', { name: 'Post update' })).toHaveAttribute('data-variant', 'default')
      await page.getByRole('button', { name: 'Post update' }).tap()
      const dialog = page.getByRole('dialog', { name: 'Post update' })
      const message = `Mobile triage verified ${stamp}`
      await dialog.getByLabel('Message').fill(message)
      await dialog.getByRole('button', { name: 'Post update' }).tap()
      await expect(timeline(page).filter({ hasText: message })).toHaveCount(1)
      await page.getByRole('link', { name: 'Back to incidents' }).tap()
      await expect(incident).toBeVisible()
      await expect(page.getByLabel('State')).toHaveValue('all')
      await expect(page.getByLabel('Kind')).toHaveValue('manual')
      await expect(page.getByLabel('Monitor', { exact: true })).toHaveValue(created.monitor!)
      await page.setViewportSize(desktop)
    })

    await test.step('an incident opened through the API appears live, without a reload', async () => {
      const liveTitle = `e2e live incident ${stamp}`
      await page.goto(`/incidents?monitor=${created.monitor}`)
      // The stream is open: the top-bar badge says so. Polling is 60 s while live, so a row within seconds is the stream.
      await expect(page.locator('[data-live="true"]')).toHaveText('Live', { timeout: 15_000 })
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: liveTitle, exact: true }) })
      await expect(row).toHaveCount(0)
      created.liveIncident = await openIncidentViaApi(page.request, { title: liveTitle, monitors: [created.monitor!] })
      await expect(row).toHaveCount(1, { timeout: 5_000 })
      await expect(row.getByText('open', { exact: true })).toBeVisible()
      await row.getByRole('link', { name: liveTitle, exact: true }).press('Enter')
      await expect(page.getByRole('heading', { name: liveTitle })).toBeVisible()
      await page.getByRole('button', { name: 'Acknowledge', exact: true }).press('Enter')
      const postUpdate = page.getByRole('button', { name: 'Post update', exact: true })
      await expect(timeline(page).filter({ hasText: /^Acknowledged/ })).toHaveCount(1)
      await expect(postUpdate).toBeFocused()
      await postUpdate.press('Enter')
      const dialog = page.getByRole('dialog', { name: 'Post update' })
      const message = `Keyboard triage verified ${stamp}`
      await dialog.getByLabel('Message').fill(message)
      await dialog.getByRole('button', { name: 'Post update' }).press('Enter')
      await expect(timeline(page).filter({ hasText: message })).toHaveCount(1)
      await expect(postUpdate).toBeFocused()
      await page.getByRole('link', { name: 'Back to incidents' }).press('Enter')
      await expect(page.getByLabel('Monitor', { exact: true })).toHaveValue(created.monitor!)
      // Back to this run's first incident for the steps that follow.
      await page.getByRole('link', { name: incidentTitle, exact: true }).click()
      await expect(page.getByRole('heading', { name: incidentTitle })).toBeVisible()
    })

    await test.step('post an update', async () => {
      const message = `we are looking into ${stamp}`
      await page.getByRole('button', { name: 'Post update' }).press('Enter')
      const dialog = page.getByRole('dialog', { name: 'Post update' })
      await dialog.getByLabel('Message').fill(message)
      await dialog.getByRole('button', { name: 'Post update' }).press('Enter')
      await expect(dialog).toHaveCount(0)
      await expect(timeline(page).filter({ hasText: message })).toHaveCount(1)
    })

    const resolve = async (note: string, resolvedEvents: number) => {
      await page.getByRole('button', { name: 'Resolve', exact: true }).click()
      const dialog = page.getByRole('dialog', { name: 'Resolve incident' })
      await dialog.getByLabel('Note (optional)').fill(note)
      await dialog.getByRole('button', { name: 'Resolve', exact: true }).click()
      await expect(dialog).toHaveCount(0)
      await expect(timeline(page).filter({ hasText: /^Resolved/ })).toHaveCount(resolvedEvents)
      await expect(page.getByRole('button', { name: 'Reopen' })).toBeVisible()
    }

    await test.step('resolve it', () => resolve(`fixed ${stamp}`, 1))

    await test.step('reopen it', async () => {
      await page.getByRole('button', { name: 'Reopen' }).click()
      const dialog = page.getByRole('dialog', { name: 'Reopen incident' })
      await dialog.getByLabel('Note (optional)').fill(`back again ${stamp}`)
      await dialog.getByRole('button', { name: 'Reopen', exact: true }).click()
      await expect(dialog).toHaveCount(0)
      await expect(timeline(page).filter({ hasText: /^Reopened/ })).toHaveCount(1)
      await expect(page.getByRole('button', { name: 'Resolve', exact: true })).toBeVisible()
    })

    await test.step('resolve it again', () => resolve(`fixed for good ${stamp}`, 2))

    await test.step('the monitor page links to its incidents, filtered by the API', async () => {
      await page.getByRole('link', { name: 'Monitors' }).click()
      await page.getByRole('link', { name: monitorName }).click()
      await page.getByRole('link', { name: 'Incidents for this monitor' }).click()
      await expect(page).toHaveURL(/\/incidents\?.*monitor=/)
      await expect(page).toHaveURL(/state=all/)
      // state=all: the incident is resolved by now, and still listed.
      await expect(page.getByRole('row').filter({ has: page.getByRole('link', { name: incidentTitle, exact: true }) })).toHaveCount(1)
    })

    await test.step('schedule a maintenance window in two minutes, then cancel it', async () => {
      // Read the browser's own clock and zone: the form takes local time.
      const [starts, ends] = await page.evaluate(() => {
        const pad = (n: number) => String(n).padStart(2, '0')
        const local = (d: Date) =>
          `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`
        const start = new Date(Date.now() + 2 * 60_000)
        return [local(start), local(new Date(start.getTime() + 3_600_000))]
      })
      await page.getByRole('link', { name: 'Maintenance', exact: true }).click()
      await page.getByRole('button', { name: 'Schedule maintenance' }).click()
      const dialog = page.getByRole('dialog', { name: 'Schedule maintenance' })
      await dialog.getByLabel('Title').fill(windowTitle)
      await pickMonitor(dialog, monitorName)
      await dialog.getByLabel('Starts').fill(starts)
      await dialog.getByLabel('Ends').fill(ends)
      await dialog.getByRole('button', { name: 'Schedule', exact: true }).click()
      await expect(dialog).toHaveCount(0)

      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: windowTitle, exact: true }) })
      // Newest first: the window just scheduled is on the first page, whatever earlier runs left behind.
      await expect(row.getByText('scheduled', { exact: true })).toBeVisible()

      await row.getByRole('button', { name: `Cancel ${windowTitle}` }).click()
      await page.getByRole('button', { name: 'Cancel window' }).click()
      await expect(row.getByText('cancelled', { exact: true })).toBeVisible()

      // The incidents list shows the same window by its phase, found through this run's monitor rather than by
      // position.
      await page.goto(`/incidents?monitor=${created.monitor}&kind=maintenance&state=all`)
      const listed = page.getByRole('row').filter({ has: page.getByRole('link', { name: windowTitle, exact: true }) })
      await expect(listed.getByText('cancelled', { exact: true })).toBeVisible()
    })

    await test.step('create an email channel and send a test', async () => {
      await page.getByRole('link', { name: 'Channels', exact: true }).click()
      await page.getByRole('button', { name: 'New channel' }).click()
      const dialog = page.getByRole('dialog', { name: 'New channel' })
      await dialog.getByLabel('Name', { exact: true }).fill(channelName)
      await dialog.getByRole('radio', { name: 'Email' }).check()
      await dialog.getByLabel('Recipients').fill('ops@example.invalid')
      await dialog.getByRole('radio', { name: 'Selected monitors' }).check()
      await pickMonitor(dialog, monitorName)
      await dialog.getByRole('button', { name: 'Create channel' }).click()
      await expect(dialog).toHaveCount(0)

      await page.getByRole('link', { name: channelName }).click()
      await expect(page.getByRole('heading', { name: channelName })).toBeVisible()
      await page.getByRole('button', { name: 'Send test' }).click()
      await expect(page.getByText('Test queued')).toBeVisible()
    })

    await test.step('the test is in the log, filtered to the channel', async () => {
      // Newest first; this run's channel and test sends only (`on=test`). The row's state is whatever the server reports
      // (a node without SMTP leaves it pending); delivery is not asserted.
      await page.goto(`/notifications?channel=${created.channel}&on=test`)
      const row = page.getByRole('row').filter({ has: page.getByRole('cell', { name: 'test', exact: true }) })
      await expect(row).toHaveCount(1, { timeout: 30_000 })
      await expect(row.getByRole('link', { name: channelName })).toBeVisible()
    })
  } finally {
    // The page's cookies carry the session; ids were recorded as each thing was created.
    await Promise.allSettled(pending)
    const api = page.request
    if (created.incident) await resolveViaApi(api, created.incident).catch(() => {})
    if (created.liveIncident) await resolveViaApi(api, created.liveIncident).catch(() => {})
    if (created.window) await cancelWindowViaApi(api, created.window).catch(() => {})
    if (created.channel) await deleteViaApi(api, `/api/v1/notification-channels/${created.channel}`).catch(() => {})
    if (created.monitor) await deleteViaApi(api, `/api/v1/monitors/${created.monitor}`).catch(() => {})
  }
})
