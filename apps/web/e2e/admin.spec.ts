import { expect, test } from '@playwright/test'
import { addVirtualAuthenticator, createAdmin } from './support.ts'

test('an admin enrolls a passkey, runs the console, signs out and back in', async ({ page }) => {
  const stamp = Date.now()
  // The virtual authenticator would answer the login page's conditional-UI (autofill) request on its
  // own and sign in before the button is pressed; turn that off so the button path is what runs.
  await page.addInitScript(() => {
    const credential = (globalThis as unknown as { PublicKeyCredential?: Record<string, unknown> }).PublicKeyCredential
    if (credential) credential.isConditionalMediationAvailable = async () => false
  })
  await addVirtualAuthenticator(page)
  const monitorName = `e2e api ${stamp}`
  const token = await createAdmin(`e2e-${stamp}`)
  let tokenId = ''
  let userId = ''

  await test.step('enroll through the link', async () => {
    await page.goto(`/enroll#token=${token}`)
    await page.getByRole('button', { name: 'Create passkey' }).click()
    await expect(page.getByRole('heading', { name: 'Overview', level: 1 })).toBeVisible()
  })

  await test.step('create an HTTP monitor', async () => {
    await page.getByRole('link', { name: 'Monitors', exact: true }).click()
    await page.getByRole('link', { name: 'New monitor' }).click()
    await page.getByLabel('Name', { exact: true }).fill(monitorName)
    await page.getByLabel('URL').fill('https://example.com/health')
    await page.getByRole('button', { name: 'Create monitor' }).click()
    await expect(page.getByRole('heading', { name: monitorName })).toBeVisible()
    await page.getByRole('link', { name: 'Monitors' }).click()
    await expect(page.getByRole('link', { name: monitorName })).toBeVisible()
  })

  await test.step('edit its interval', async () => {
    await page.getByRole('link', { name: monitorName }).click()
    await page.getByRole('button', { name: 'Edit' }).click()
    await page.getByLabel('Interval (seconds)').fill('120')
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByText('120s').first()).toBeVisible()
    // The revisions table is the only one with a Kind column; count its body rows only.
    const revisionRows = page
      .getByRole('table')
      .filter({ has: page.getByRole('columnheader', { name: 'Kind' }) })
      .locator('tbody tr')
    await expect(revisionRows).toHaveCount(2)
  })

  await test.step('delete it', async () => {
    await page.getByRole('button', { name: 'Delete', exact: true }).click()
    await page.getByRole('button', { name: 'Delete monitor' }).click()
    await expect(page).toHaveURL(/\/monitors$/)
    // Reload so the list comes from the server, and wait for the table itself before asserting absence.
    await page.reload()
    await expect(page.getByRole('columnheader', { name: 'Name' })).toBeVisible()
    await expect(page.getByRole('link', { name: monitorName })).toHaveCount(0)
  })

  await test.step('mint an API token', async () => {
    await page.getByRole('link', { name: 'Account' }).click()
    await page.getByRole('button', { name: 'New token' }).click()
    await page.getByLabel('Name', { exact: true }).fill('e2e token')
    await page.getByLabel('monitors:read').click()
    const created = page.waitForResponse(
      (r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/account/tokens' && r.ok(),
    )
    await page.getByRole('button', { name: 'Create token' }).click()
    tokenId = ((await (await created).json()) as { id: string }).id
    const dialog = page.getByRole('dialog', { name: 'API token' })
    await expect(dialog.locator('code')).toContainText(/^mu/)
    await dialog.getByLabel("I've copied it").click()
    await dialog.getByRole('button', { name: 'Done' }).click()
    await expect(dialog).toHaveCount(0)
  })

  await test.step('mint a cluster token, use it, revoke it', async () => {
    await page.getByRole('link', { name: 'API tokens' }).click()
    await page.getByRole('button', { name: 'New cluster token' }).click()
    await page.getByLabel('Name', { exact: true }).fill(`e2e cluster ${stamp}`)
    await page.getByLabel('monitors:read').click()
    await page.getByRole('button', { name: 'Create token' }).click()
    const dialog = page.getByRole('dialog', { name: 'Cluster token' })
    await expect(dialog.locator('code')).toContainText(/^muc_/)
    const secret = (await dialog.locator('code').innerText()).trim()
    await dialog.getByLabel("I've copied it").click()
    await dialog.getByRole('button', { name: 'Done' }).click()
    await expect(dialog).toHaveCount(0)

    const status = () =>
      page.evaluate(
        async (bearer) => (await fetch('/api/v1/monitors', { headers: { authorization: `Bearer ${bearer}` } })).status,
        secret,
      )
    expect(await status()).toBe(200)

    const row = page.getByRole('row').filter({ hasText: `e2e cluster ${stamp}` })
    await expect(row.getByText('Cluster', { exact: true })).toBeVisible()
    await row.getByRole('button', { name: 'Revoke' }).click()
    await page.getByRole('button', { name: 'Revoke token' }).click()
    // The confirm dialog stays open until the revoke completes, and while it is open the table is
    // hidden from role queries: wait for it to close before checking the row and the token.
    await expect(page.getByRole('dialog', { name: 'Revoke token' })).toHaveCount(0)
    await expect(row).toHaveCount(0)
    expect(await status()).toBe(401)
  })

  await test.step('create a user', async () => {
    await page.getByRole('link', { name: 'Users' }).click()
    await page.getByRole('button', { name: 'New user' }).click()
    await page.getByLabel('Username').fill(`e2e-u-${stamp}`)
    const created = page.waitForResponse(
      (r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/users' && r.ok(),
    )
    await page.getByRole('button', { name: 'Create user' }).click()
    userId = ((await (await created).json()) as { user: { id: string } }).user.id
    const dialog = page.getByRole('dialog', { name: 'Enrollment link' })
    await expect(dialog.locator('code')).toContainText('/enroll#token=mue_')
    await dialog.getByLabel("I've copied it").click()
    await dialog.getByRole('button', { name: 'Done' }).click()
  })

  await test.step('the audit log shows both events', async () => {
    await page.getByRole('link', { name: 'Audit log' }).click()
    // Match this run's events by the ids the create calls returned (earlier runs' rows persist in the database).
    // Rows are matched by the ids the create calls returned. The API labels the actor and the target (this admin has
    // users:read and tokens:read), and the raw ids stay visible beside the names.
    const rows = page.getByRole('row')
    await expect(rows.filter({ hasText: 'user.created' }).filter({ hasText: userId })).toHaveCount(1)
    await expect(rows.filter({ hasText: 'token.created' }).filter({ hasText: tokenId })).toHaveCount(1)
    // The actor is shown by its current username (`actor_label`).
    await expect(rows.filter({ hasText: 'token.created' }).filter({ hasText: tokenId }).getByText(`e2e-${stamp}`)).toBeVisible()
  })

  await test.step('sign out', async () => {
    await page.getByRole('button', { name: 'User menu' }).click()
    await page.getByRole('menuitem', { name: 'Sign out' }).click()
    await expect(page).toHaveURL(/\/login/)
  })

  await test.step('sign back in with the passkey', async () => {
    await page.getByRole('button', { name: 'Sign in with a passkey' }).click()
    await expect(page.getByRole('heading', { name: 'Overview', level: 1 })).toBeVisible()
  })
})
