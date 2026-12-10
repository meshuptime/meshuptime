import { expect, test } from '@playwright/test'
import { addVirtualAuthenticator } from './support.ts'

// Runs ONLY against a FRESH stack where setup is still required, with the node's bootstrap token in
// E2E_SETUP_TOKEN. The other specs assume a stack that is already set up, so run this one alone first:
//   pnpm exec playwright test e2e/setup.spec.ts
// The token is a secret: it is never printed or put in a test name, and traces, screenshots and video are
// off because a trace would capture the Authorization header and the typed field.
test.use({ trace: 'off', screenshot: 'off', video: 'off' })

const token = process.env.E2E_SETUP_TOKEN

test.skip(!token, 'set E2E_SETUP_TOKEN (the node bootstrap token) and use a fresh stack to run the setup spec')

test('first-run setup: bootstrap token to a signed-in administrator, then the token is spent', async ({ page }) => {
  const config = await page.request.get('/api/v1/auth/config')
  expect(config.ok(), 'GET /api/v1/auth/config (is the stack up?)').toBe(true) // a down stack fails, it doesn't skip
  test.skip(((await config.json()) as { setup_required?: boolean }).setup_required === false, 'stack already set up')

  await addVirtualAuthenticator(page)
  const username = `setup-${Date.now()}`

  await test.step('opening / lands on /setup', async () => {
    await page.goto('/')
    await expect(page).toHaveURL(/\/setup$/)
    await expect(page.getByRole('heading', { name: 'Set up this node' })).toBeVisible()
  })

  await test.step('set up with the token and a passkey', async () => {
    await page.getByLabel('Bootstrap token', { exact: true }).fill(token!)
    await page.getByLabel('Username', { exact: true }).fill(username)
    await page.getByLabel('Passkey name', { exact: true }).fill('e2e passkey')
    await page.getByRole('button', { name: 'Create administrator' }).click()
    await expect(page.getByRole('heading', { name: 'Overview', level: 1 })).toBeVisible()
  })

  await test.step('the generated bootstrap token is no longer listed', async () => {
    // The API does not list revoked bootstrap tokens, so the Bootstrap filter must not show the generated row.
    await page.goto('/tokens')
    const listed = page.waitForResponse((r) => r.url().includes('/api/v1/tokens') && r.url().includes('kind=bootstrap'))
    await page.getByLabel('Kind').selectOption({ label: 'Bootstrap' })
    const res = await listed
    expect(res.ok()).toBe(true)
    // The API's answer is the proof; the page then renders it with no bootstrap row.
    const body = (await res.json()) as { items: { kind: string; name: string }[] }
    expect(body.items.filter((t) => t.kind === 'bootstrap')).toEqual([])
    await expect(page.getByRole('heading', { name: 'API tokens', level: 1 })).toBeVisible()
    await expect(page.getByText('bootstrap (generated)')).toHaveCount(0)
  })

  await test.step('auth config reports setup is over', async () => {
    const res = await page.request.get('/api/v1/auth/config')
    expect(res.ok()).toBe(true)
    expect(((await res.json()) as { setup_required: boolean }).setup_required).toBe(false)
  })

  await test.step('/setup redirects to /login with the note', async () => {
    await page.goto('/setup')
    await expect(page).toHaveURL(/\/login\?setup=complete/)
    await expect(page.getByText('Setup is already complete')).toBeVisible()
  })

  await test.step('the spent token is refused', async () => {
    // Through page.request only; the token goes in the header and is never logged or asserted into a message.
    const res = await page.request.post('/api/v1/setup', {
      headers: { Authorization: `Bearer ${token}` },
      data: { username: `${username}-again` },
    })
    expect(res.status()).toBe(401)
    expect(((await res.json()) as { code?: string }).code).toBe('bootstrap-invalid')
  })
})
