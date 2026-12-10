import { randomUUID } from 'node:crypto'
import { expect, test, type APIRequestContext, type Locator } from '@playwright/test'
import { addVirtualAuthenticator, createAdmin } from './support.ts'

// Everything this spec creates carries the run's stamp. Pages, announcements, the channel, the monitor and the token are
// all deleted in `finally` (best effort, each on its own). Delivery of a notification is never asserted: the log row's
// state is whatever the server reports.
test.use({ trace: 'off', screenshot: 'off' })

async function csrfHeaders(request: APIRequestContext): Promise<Record<string, string> | null> {
  const session = await request.get('/api/v1/auth/session')
  if (!session.ok()) return null
  const csrf = ((await session.json()) as { csrf_token?: string }).csrf_token
  return { 'Idempotency-Key': randomUUID(), ...(csrf ? { 'X-CSRF-Token': csrf } : {}) }
}

/** DELETE with the current ETag (If-Match), for pages, announcements, channels and monitors. A 404 means it is gone. */
async function deleteViaApi(request: APIRequestContext, path: string) {
  const headers = await csrfHeaders(request)
  const current = await request.get(path)
  if (!headers || !current.ok()) return
  const etag = current.headers().etag
  if (etag) headers['If-Match'] = etag
  await request.delete(path, { headers })
}

/** Revokes the admin's own token (no ETag). */
async function revokeTokenViaApi(request: APIRequestContext, id: string) {
  const headers = await csrfHeaders(request)
  if (headers) await request.delete(`/api/v1/account/tokens/${id}`, { headers })
}

test('status pages, announcements and their notifications work against the real API', async ({ page }) => {
  test.setTimeout(300_000)
  const stamp = Date.now()
  const username = `e2e-sp-${stamp}`
  const monitorName = `e2e sp mon ${stamp}`
  const slug = `e2e-${stamp}`
  let pageTitle = `e2e page ${stamp}`
  const componentName = `e2e component ${stamp}`
  const domain = `e2e-${stamp}.example.com`
  const channelName = `e2e sp channel ${stamp}`
  const tokenName = `e2e sp token ${stamp}`
  const quietTitle = `e2e quiet ${stamp}`
  const loudTitle = `e2e loud ${stamp}`

  const created: { monitor?: string; page?: string; channel?: string; token?: string; announcements: Record<string, string> } = {
    announcements: {},
  }
  // Record each id the moment the create response arrives, whatever the UI does next, so `finally` can always clean up.
  const CREATE_PATHS: Record<string, 'monitor' | 'page' | 'channel' | 'token' | 'announcement'> = {
    '/api/v1/monitors': 'monitor',
    '/api/v1/status-pages': 'page',
    '/api/v1/notification-channels': 'channel',
    '/api/v1/account/tokens': 'token',
    '/api/v1/announcements': 'announcement',
  }
  const pending: Promise<void>[] = []
  page.on('response', (res) => {
    const key = CREATE_PATHS[new URL(res.url()).pathname]
    if (!key || res.request().method() !== 'POST' || !res.ok()) return
    pending.push(
      res.json().then(
        (body: { id?: string; title?: string }) => {
          if (!body.id) return
          // The refused duplicate page is not recorded (its response is a 409), so one page id; announcements by the
          // title in the response (the client streams request bodies, so Playwright can't always read what was posted).
          if (key === 'announcement') created.announcements[body.title ?? body.id] = body.id
          else created[key] = body.id
        },
        () => {},
      ),
    )
  })
  await addVirtualAuthenticator(page)
  const token = await createAdmin(username)

  /** Fills the slug, title and the one component of the page form in an open dialog. */
  const fillPageForm = async (dialog: Locator, fields: { slug: string; title: string }) => {
    await dialog.getByLabel('Slug').fill(fields.slug)
    await dialog.getByLabel('Title', { exact: true }).fill(fields.title)
    await dialog.getByLabel('Section 1 name').fill('Services')
    await dialog.getByLabel('Section 1 component 1 monitor').selectOption({ label: monitorName })
    await dialog.getByLabel('Section 1 component 1 name').fill(componentName)
  }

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
      await expect.poll(() => created.monitor).toBeTruthy()
    })

    await test.step('create a draft status page', async () => {
      await page.getByRole('navigation').getByRole('link', { name: 'Status pages', exact: true }).click()
      await page.getByRole('button', { name: 'New status page' }).click()
      const dialog = page.getByRole('dialog', { name: 'New status page' })
      await fillPageForm(dialog, { slug, title: pageTitle })
      await dialog.getByRole('button', { name: 'Create status page' }).click()
      await expect(dialog).toHaveCount(0)
      await expect.poll(() => created.page).toBeTruthy()

      await page.goto(`/status-pages/${created.page}`)
      await expect(page.getByRole('heading', { name: pageTitle, exact: true, level: 2 })).toBeVisible()
      await expect(page.getByText('Draft', { exact: true })).toBeVisible()
      await expect(page.getByText(`/${slug}`, { exact: true })).toBeVisible()
      await expect(page.getByText(/^\d+ of \d+ bytes$/)).toBeVisible()
      await expect(page.getByText('Problems', { exact: true })).toHaveCount(0)
    })

    await test.step('publish it and add a domain', async () => {
      await page.getByRole('button', { name: 'Edit', exact: true }).click()
      const dialog = page.getByRole('dialog', { name: 'Edit status page' })
      await dialog.getByRole('checkbox', { name: 'Published', exact: true }).check()
      await dialog.getByRole('button', { name: 'Add domain' }).click()
      await dialog.getByLabel('Domain 1', { exact: true }).fill(domain)
      await dialog.getByRole('button', { name: 'Save changes' }).click()
      await expect(dialog).toHaveCount(0)
      await expect(page.getByText('Published', { exact: true })).toBeVisible()
      await expect(page.getByText(`https://${domain}/`, { exact: true })).toBeVisible() // urls.domains, as the API gives it
    })

    await test.step('a second page with the same slug is refused on the slug field', async () => {
      await page.goto('/status-pages')
      await page.getByRole('button', { name: 'New status page' }).click()
      const dialog = page.getByRole('dialog', { name: 'New status page' })
      await fillPageForm(dialog, { slug, title: `e2e duplicate ${stamp}` })
      await dialog.getByRole('button', { name: 'Create status page' }).click()
      // The 409 slug-taken lands on the slug field (a structured conflict or the detail text): the dialog stays open.
      await expect(dialog.getByLabel('Slug')).toHaveAttribute('aria-invalid', 'true')
      await expect(dialog.getByText(/taken/i).first()).toBeVisible()
      await dialog.getByRole('button', { name: 'Cancel' }).click()
      await expect(dialog).toHaveCount(0)
    })

    await test.step('the detail preview shows what the public page shows now', async () => {
      await page.goto(`/status-pages/${created.page}`)
      const preview = page.getByRole('region', { name: 'What the public page shows now (preview)' })
      await expect(preview.getByText(pageTitle, { exact: true })).toBeVisible()
      await expect(preview.getByText(componentName, { exact: true })).toBeVisible()
    })

    await test.step('the rendered preview is the real themed page, banner and stylesheet included, under sandbox=""', async () => {
      await page.goto(`/status-pages/${created.page}`)
      const iframe = page.locator('iframe[title^="Preview of"]')
      await iframe.scrollIntoViewIfNeeded() // loading="lazy": it loads once it is near the viewport
      await expect(iframe).toHaveAttribute('sandbox', '')
      const frame = page.frameLocator('iframe[title^="Preview of"]')
      await expect(frame.getByText('Preview — not published')).toBeVisible()
      await expect(frame.getByText(pageTitle, { exact: false }).first()).toBeVisible()
      await expect(frame.getByText(componentName, { exact: true })).toBeVisible()

      // The stylesheet applies under an opaque origin. Two checks that do not depend on the theme's colors: the
      // theme asset request succeeded as CSS (a refresh makes the frame request everything again), and the browser
      // attached a sheet to the <link> (`sheet` stays null when the load failed or CSP blocked it; reading its rules
      // would throw cross-origin, so we don't).
      const css = page.waitForResponse(
        (res) => new URL(res.url()).pathname.startsWith('/api/v1/status-pages/assets/') && (res.headers()['content-type'] ?? '').includes('text/css'),
      )
      await page.getByRole('button', { name: 'Refresh preview' }).click()
      expect((await css).status()).toBe(200)
      await expect(frame.getByText('Preview — not published')).toBeVisible()
      const link = frame.locator('link[rel="stylesheet"]').first()
      await expect(link).toHaveCount(1)
      await expect.poll(() => link.evaluate((el) => (el as unknown as { sheet: unknown }).sheet !== null)).toBe(true)
    })

    await test.step('Preview changes shows an unsaved title without saving it', async () => {
      const newTitle = `${pageTitle} previewed`
      await page.getByRole('button', { name: 'Edit', exact: true }).click()
      const dialog = page.getByRole('dialog', { name: 'Edit status page' })
      await dialog.getByLabel('Title', { exact: true }).fill(newTitle)
      await dialog.getByRole('button', { name: 'Preview changes' }).click()
      const region = dialog.getByRole('region', { name: 'Preview of your changes (not saved)' })
      await expect(region.getByText(newTitle, { exact: true })).toBeVisible()
      await dialog.getByRole('button', { name: 'Cancel' }).click()
      await expect(dialog).toHaveCount(0)

      // Nothing was saved: the detail and the list still show the old title.
      await expect(page.getByRole('heading', { name: pageTitle, exact: true, level: 2 })).toBeVisible()
      await page.goto(`/status-pages?q=${slug}`)
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: slug, exact: true }) })
      await expect(row.getByText(pageTitle, { exact: true })).toBeVisible()
      await expect(page.getByText(newTitle)).toHaveCount(0)
    })

    await test.step('the live state is a badge or the honest "Computing…" / "Not computed yet"', async () => {
      await page.goto(`/status-pages/${created.page}`)
      const live = page.getByRole('region', { name: 'Live state' })
      // The board computes within seconds; give it up to ~20 s, but both states are acceptable.
      const badge = live.getByTestId('live-components-operational')
      for (let i = 0; i < 7 && !(await badge.isVisible()); i++) {
        await page.waitForTimeout(3_000)
        await page.reload()
        await expect(live).toBeVisible()
      }
      await expect(live.getByText(/Overall|Computing…|Not computed yet/).first()).toBeVisible()
      await page.goto(`/status-pages?q=${slug}`)
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: slug, exact: true }) })
      await expect(row.getByText(/Computing…|Not computed yet|operational|degraded|outage|maintenance|unknown/).first()).toBeVisible()
    })

    await test.step('a page edited through the API updates the open, computed list row', async () => {
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: slug, exact: true }) })
      await expect(row.getByText(pageTitle, { exact: true })).toBeVisible()
      await expect(row.getByText(/Computing…|Not computed yet/)).toHaveCount(0, { timeout: 30_000 })
      await expect(page.locator('[data-live="true"]')).toBeVisible()
      const path = `/api/v1/status-pages/${created.page}`
      const current = await page.request.get(path)
      expect(current.ok()).toBe(true)
      const p = await current.json()
      const title = `${pageTitle} (revised)`
      const headers = await csrfHeaders(page.request)
      expect(headers).not.toBeNull()
      const updated = await page.request.put(path, {
        headers: { ...headers, 'If-Match': current.headers().etag },
        data: { slug, title, public: p.public, description: p.description, domains: p.domains, uptime_days: p.uptime_days,
          sections: [{ name: 'Services', components: [{ name: componentName, monitor_id: created.monitor }] }] },
      })
      expect(updated.status()).toBe(200)
      // No navigation, focus change or UI mutation; a computed row has no polling timer.
      await expect(row.getByText(title, { exact: true })).toBeVisible({ timeout: 30_000 })
      pageTitle = title
    })

    await test.step('announce on the page, then expire it', async () => {
      await page.getByRole('navigation').getByRole('link', { name: 'Announcements', exact: true }).click()
      await page.getByRole('button', { name: 'New announcement' }).click()
      const dialog = page.getByRole('dialog', { name: 'New announcement' })
      await dialog.getByLabel('Title').fill(quietTitle)
      await dialog.getByLabel('Body').fill('first line\nsecond line')
      await dialog.getByLabel('Severity').selectOption('warning')
      await dialog.getByLabel('Selected pages').check()
      await dialog.getByRole('checkbox', { name: `${pageTitle} (${slug})` }).check()
      await dialog.getByRole('checkbox', { name: 'Published', exact: true }).check()
      await dialog.getByRole('checkbox', { name: 'Notify when first published' }).setChecked(false)
      await dialog.getByRole('button', { name: 'Create announcement' }).click()
      await expect(dialog).toHaveCount(0)
      await expect.poll(() => created.announcements[quietTitle]).toBeTruthy()
      const id = created.announcements[quietTitle]

      // The list, filtered to this page: the state is the server's.
      await page.goto(`/announcements?page=${created.page}`)
      const row = page.getByRole('row').filter({ has: page.getByRole('link', { name: quietTitle, exact: true }) })
      await expect(row.getByText('Active', { exact: true })).toBeVisible()

      await page.goto(`/announcements/${id}`)
      await expect(page.getByRole('heading', { name: quietTitle })).toBeVisible()
      await expect(page.getByTestId('an-body')).toHaveText(/^first line\nsecond line$/, { useInnerText: true })

      await page.goto(`/status-pages/${created.page}`)
      const onPage = page.locator('[data-slot="card"]').filter({ has: page.getByRole('heading', { name: 'Announcements on this page' }) })
      await expect(onPage.getByRole('link', { name: quietTitle, exact: true })).toBeVisible()

      await page.goto(`/announcements/${id}`)
      await page.getByRole('button', { name: 'Expire', exact: true }).click()
      await page.getByRole('button', { name: 'Expire announcement' }).click()
      await expect(page.getByText('Expired', { exact: true })).toBeVisible()
    })

    await test.step('create an email channel for announcements only', async () => {
      await page.getByRole('link', { name: 'Channels', exact: true }).click()
      await page.getByRole('button', { name: 'New channel' }).click()
      const dialog = page.getByRole('dialog', { name: 'New channel' })
      await dialog.getByLabel('Name', { exact: true }).fill(channelName)
      await dialog.getByRole('radio', { name: 'Email' }).check()
      await dialog.getByLabel('Recipients').fill('ops@example.invalid')
      // Only the announcement event.
      await dialog.locator('#ch-ev-announcement').check()
      const boxes = dialog.locator('button[id^="ch-ev-"]')
      for (let i = 0; i < (await boxes.count()); i++) {
        const box = boxes.nth(i)
        if ((await box.getAttribute('id')) !== 'ch-ev-announcement') await box.setChecked(false)
      }
      await dialog.getByRole('button', { name: 'Create channel' }).click()
      await expect(dialog).toHaveCount(0)
      await expect.poll(() => created.channel).toBeTruthy()
    })

    await test.step('a notifying announcement records "Notified at publication" and a log row', async () => {
      await page.goto('/announcements')
      await page.getByRole('button', { name: 'New announcement' }).click()
      const dialog = page.getByRole('dialog', { name: 'New announcement' })
      await dialog.getByLabel('Title').fill(loudTitle)
      await dialog.getByLabel('Body').fill('heads up')
      await dialog.getByLabel('Selected pages').check()
      await dialog.getByRole('checkbox', { name: `${pageTitle} (${slug})` }).check()
      await dialog.getByRole('checkbox', { name: 'Published', exact: true }).check()
      await dialog.getByRole('checkbox', { name: 'Notify when first published' }).check()
      await dialog.getByRole('button', { name: 'Create announcement' }).click()
      await expect(dialog).toHaveCount(0)
      await expect.poll(() => created.announcements[loudTitle]).toBeTruthy()
      const id = created.announcements[loudTitle]

      // The server stamps `notified_at` shortly after publication; reload until it shows (up to ~60 s).
      await page.goto(`/announcements/${id}`)
      const notified = page.getByText('Notified at publication', { exact: true }).locator('xpath=following-sibling::dd')
      await expect(async () => {
        await page.reload()
        await expect(notified).toBeVisible()
        await expect(notified).not.toContainText('Not notified')
      }).toPass({ timeout: 60_000, intervals: [2_000, 3_000, 5_000] })

      // The log, filtered to this announcement, has a row; its state is whatever the server reports.
      await page.goto(`/notifications?announcement=${id}`)
      const link = page.getByRole('link', { name: `Announcement ${id.slice(0, 8)}` })
      await expect(link.first()).toBeVisible({ timeout: 30_000 })
    })

    await test.step("the tokens page shows the owner of this admin's token", async () => {
      await page.getByRole('link', { name: 'Account' }).click()
      await page.getByRole('button', { name: 'New token' }).click()
      await page.getByLabel('Name', { exact: true }).fill(tokenName)
      await page.getByLabel('monitors:read').click()
      await page.getByRole('button', { name: 'Create token' }).click()
      const dialog = page.getByRole('dialog', { name: 'API token' })
      await dialog.getByLabel("I've copied it").click()
      await dialog.getByRole('button', { name: 'Done' }).click()
      await expect(dialog).toHaveCount(0)

      await page.getByRole('link', { name: 'API tokens' }).click()
      const row = page.getByRole('row').filter({ has: page.getByText(tokenName, { exact: true }) })
      await expect(row.getByText(username, { exact: true })).toBeVisible()
    })
  } finally {
    // The page's cookies carry the session; ids were recorded as each thing was created.
    await Promise.allSettled(pending)
    const api = page.request
    for (const id of Object.values(created.announcements)) await deleteViaApi(api, `/api/v1/announcements/${id}`).catch(() => {})
    if (created.channel) await deleteViaApi(api, `/api/v1/notification-channels/${created.channel}`).catch(() => {})
    if (created.page) await deleteViaApi(api, `/api/v1/status-pages/${created.page}`).catch(() => {})
    if (created.monitor) await deleteViaApi(api, `/api/v1/monitors/${created.monitor}`).catch(() => {})
    if (created.token) await revokeTokenViaApi(api, created.token).catch(() => {})
  }
})
