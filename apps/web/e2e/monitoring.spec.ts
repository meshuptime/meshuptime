import { randomUUID } from 'node:crypto'
import { expect, test, type APIRequestContext, type Page } from '@playwright/test'
import { addVirtualAuthenticator, createAdmin } from './support.ts'

// Checks run on a 10 s interval and the default health policy needs two consecutive results, so allow time.
const HEALTH_TIMEOUT = 90_000

async function deleteMonitor(page: Page, name: string) {
  await page.getByRole('link', { name: 'Monitors' }).click()
  await page.getByRole('link', { name }).click()
  await expect(page.getByRole('heading', { name })).toBeVisible()
  await page.getByRole('button', { name: 'Delete', exact: true }).click()
  await page.getByRole('button', { name: 'Delete monitor' }).click()
  await expect(page).toHaveURL(/\/monitors$/)
}

// Traces and screenshots are off for this spec (set below): the heartbeat dialog shows a live ping token, and a
// trace would capture it. A failure still prints the assertion error, never the DOM.
test.use({ trace: 'off', screenshot: 'off' })

/** The monitor id from a `/monitors/<id>` page URL. */
const monitorIdFromUrl = (url: string) => /\/monitors\/([^/?#]+)/.exec(url)?.[1]

/** Best-effort delete through the API, so a failed run doesn't leave monitors (or a live ping token) behind. */
async function deleteViaApi(request: APIRequestContext, id: string) {
  const session = await request.get('/api/v1/auth/session')
  if (!session.ok()) return
  const csrf = ((await session.json()) as { csrf_token?: string }).csrf_token
  const current = await request.get(`/api/v1/monitors/${id}`)
  if (current.status() === 404 || !current.ok()) return
  const headers: Record<string, string> = { 'Idempotency-Key': randomUUID() }
  if (csrf) headers['X-CSRF-Token'] = csrf
  const etag = current.headers().etag
  if (etag) headers['If-Match'] = etag
  await request.delete(`/api/v1/monitors/${id}`, { headers }) // a 404 means the UI already deleted it
}

test('monitors report health, uptime and observations from the real engine', async ({ page, request }) => {
  test.setTimeout(300_000)
  const created: string[] = []
  const stamp = Date.now()
  const httpName = `e2e livez ${stamp}`
  const beatName = `e2e beat ${stamp}`
  await addVirtualAuthenticator(page)
  const token = await createAdmin(`e2e-mon-${stamp}`)

  try {
    await test.step('enroll through the link', async () => {
      await page.goto(`/enroll#token=${token}`)
      await page.getByRole('button', { name: 'Create passkey' }).click()
      await expect(page.getByRole('heading', { name: 'Overview', level: 1 })).toBeVisible()
    })

    await test.step('create an HTTP monitor against the node itself', async () => {
      await page.getByRole('link', { name: 'Monitors', exact: true }).click()
      await page.getByRole('link', { name: 'New monitor' }).click()
      await page.getByLabel('Name', { exact: true }).fill(httpName)
      await page.getByLabel('URL').fill('http://127.0.0.1:8080/livez')
      await page.getByLabel('Interval (seconds)').fill('10')
      await page.getByRole('button', { name: 'Create monitor' }).click()
      await expect(page.getByRole('heading', { name: httpName })).toBeVisible()
      await expect(page).toHaveURL(/\/monitors\/[^/]+$/)
      created.push(monitorIdFromUrl(page.url()) ?? '')
    })

    await test.step('the list shows it operational', async () => {
      await page.getByRole('link', { name: 'Monitors' }).click()
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: httpName }) })
      const operational = row.getByText('operational', { exact: true })
      const probeErrors = row.getByText('probe errors')
      await expect(operational.or(probeErrors).first()).toBeVisible({ timeout: HEALTH_TIMEOUT })
      if (!(await operational.isVisible())) {
        // Probe errors on a loopback target mean the node's SSRF guard refused it. Give a transient error time to
        // clear, then fail with the fix rather than waiting out the clock.
        const recovered = await operational.waitFor({ timeout: 45_000 }).then(() => true, () => false)
        if (!recovered) {
          throw new Error(
            'the node refused the loopback target; start the stack with ' +
              '`docker compose -f compose.yaml -f deploy/compose/e2e.override.yaml up -d`',
          )
        }
      }
    })

    await test.step('the detail page shows uptime and an up observation', async () => {
      await page.getByRole('link', { name: httpName }).click()
      await expect(page.getByRole('heading', { name: httpName })).toBeVisible()
      await expect(page.getByText(/As checked by node/).first()).toBeVisible({ timeout: HEALTH_TIMEOUT })
      await expect(page.getByTestId('uptime-ratio')).toHaveText(/^\d+\.\d{3}%$/, { timeout: HEALTH_TIMEOUT })
      // Scoped to the observations table (the one with an Outcome column): the health card's probe table also
      // has a cell reading `up`, in its Verdict column.
      const observations = page.getByRole('table').filter({ has: page.getByRole('columnheader', { name: 'Outcome' }) })
      await expect(observations.getByRole('cell', { name: 'up', exact: true }).first()).toBeVisible({ timeout: HEALTH_TIMEOUT })
    })

    let pingUrl = ''
    await test.step('create a heartbeat monitor and issue a ping token', async () => {
      await page.getByRole('link', { name: 'Monitors' }).click()
      await page.getByRole('link', { name: 'New monitor' }).click()
      await page.getByLabel('Name', { exact: true }).fill(beatName)
      await page.getByLabel('Check type').selectOption({ label: 'Heartbeat' })
      await page.getByLabel('Grace (seconds)').fill('60')
      await page.getByRole('button', { name: 'Create monitor' }).click()
      await expect(page.getByRole('heading', { name: beatName })).toBeVisible()
      await expect(page).toHaveURL(/\/monitors\/[^/]+$/)
      created.push(monitorIdFromUrl(page.url()) ?? '')

      await page.getByRole('button', { name: 'Issue ping token' }).click()
      await page.getByRole('button', { name: 'Issue token' }).click()
      const dialog = page.getByRole('dialog', { name: 'Heartbeat ping token' })
      await expect(dialog.locator('code').first()).toContainText('/api/v1/heartbeats/')
      pingUrl = (await dialog.locator('code').first().innerText()).trim()
      // Assert on the string, so a failure doesn't print the dialog (the token may still appear in the message).
      expect(pingUrl).toContain('/api/v1/heartbeats/')
      await dialog.getByLabel("I've copied it").click()
      await dialog.getByRole('button', { name: 'Done' }).click()
      await expect(dialog).toHaveCount(0)
    })

    await test.step('a ping makes it operational', async () => {
      await page.getByRole('link', { name: 'Monitors' }).click()
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: beatName }) })
      // Ping again on each attempt so the beat stays inside its grace window while the verdict settles.
      await expect(async () => {
        const res = await request.post(pingUrl)
        expect(res.ok(), `ping status ${res.status()}`).toBe(true)
        await expect(row.getByText('operational', { exact: true })).toBeVisible({ timeout: 8_000 })
      }).toPass({ timeout: HEALTH_TIMEOUT })
    })

    await test.step('delete both monitors', async () => {
      await deleteMonitor(page, beatName)
      await deleteMonitor(page, httpName)
      await page.reload()
      await expect(page.getByRole('columnheader', { name: 'Name' })).toBeVisible()
      await expect(page.getByRole('link', { name: httpName })).toHaveCount(0)
      await expect(page.getByRole('link', { name: beatName })).toHaveCount(0)
    })
  } finally {
    // The page's cookies carry the session; ids were recorded as each monitor was created.
    for (const id of created.filter(Boolean)) await deleteViaApi(page.request, id).catch(() => {})
  }
})
