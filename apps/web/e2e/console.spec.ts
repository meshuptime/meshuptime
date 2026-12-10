import { randomUUID } from 'node:crypto'
import { expect, test, type Response } from '@playwright/test'
import { addVirtualAuthenticator, createAdmin } from './support.ts'

// Passkey enrollment links are single-use credentials; never put them in a trace.
test.use({ trace: 'off', screenshot: 'off' })

test('all console destinations share a shell, and Nodes works on desktop and mobile', async ({ page }) => {
  await addVirtualAuthenticator(page)
  const token = await createAdmin(`e2e-console-${Date.now()}`)
  await page.goto('/enroll')
  await page.getByLabel('Enrollment token').fill(token)
  await page.getByRole('button', { name: 'Create passkey' }).click()
  const main = page.getByRole('main')
  await expect(main.getByRole('heading', { level: 1, name: 'Overview' })).toBeVisible()
  const navigation = page.getByRole('navigation', { name: 'Main' })

  await test.step('visit every sidebar destination and find a single content title', async () => {
    const errors: string[] = []
    const checkResponse = (response: Response) => {
      const { pathname } = new URL(response.url())
      if (pathname.startsWith('/api/') && response.status() >= 400) errors.push(`${response.status()} ${pathname}`)
    }
    page.on('response', checkResponse)
    const destinations = [
      'Overview', 'Monitors', 'Incidents', 'Maintenance', 'Nodes', 'Mesh', 'System', 'Status pages',
      'Announcements', 'Notification log', 'Channels', 'Users', 'API tokens', 'Audit log', 'Account',
    ]
    try {
      await expect(navigation.getByRole('link')).toHaveCount(destinations.length)
      for (const name of destinations) {
        await test.step(name, async () => {
          const link = navigation.getByRole('link', { name, exact: true })
          await link.click()
          await expect(link).toHaveAttribute('aria-current', 'page')
          await expect(main.getByRole('heading', { level: 1 })).toHaveCount(1)
          await expect(main.getByRole('heading', { name, level: 1, exact: true })).toBeVisible()
        })
      }
    } finally {
      page.off('response', checkResponse)
    }
    expect(errors).toEqual([])
  })

  const realNodes = await page.request.get('/api/v1/nodes')
  expect(realNodes.ok()).toBe(true)
  const { items } = (await realNodes.json()) as { items: Array<{ id: string; name: string; local: boolean }> }
  const local = items.find((item) => item.local)
  expect(local).toBeDefined()

  await test.step('keyboard drill-down, back, and collapsed sidebar on desktop', async () => {
    await page.goto('/nodes')
    const localLink = main.getByRole('link', { name: local!.name, exact: true })
    await expect(localLink).toBeVisible()
    await expect(main.getByRole('columnheader')).toHaveText(['Name', 'Liveness', 'Region', 'Roles', 'Version'])
    await page.keyboard.press('Tab')
    await expect(page.getByRole('link', { name: 'Skip to content' })).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(main).toBeFocused()
    await localLink.press('Enter')
    await expect(main.getByRole('heading', { name: local!.name, level: 1 })).toBeVisible()
    await expect(main.getByRole('heading', { name: 'Runtime' })).toBeVisible()
    await page.goBack()
    await expect(localLink).toBeVisible()
    await page.getByRole('button', { name: 'Collapse sidebar' }).click()
    await expect(page.getByRole('button', { name: 'Expand sidebar' })).toHaveAttribute('aria-expanded', 'false')
    await expect(navigation.getByRole('link', { name: 'Nodes' })).toBeVisible()
    await page.reload()
    await expect(page.getByRole('button', { name: 'Expand sidebar' })).toBeVisible()
    await page.getByRole('button', { name: 'Expand sidebar' }).click()
  })

  await test.step('a list error can be retried; an absent individual node is different', async () => {
    const endpoint = '**/api/v1/nodes'
    await page.route(endpoint, (route) => route.fulfill({ status: 404, json: { title: 'Not Found' } }))
    await page.reload()
    await expect(main.getByText('Couldn’t load nodes')).toBeVisible()
    await expect(main.getByText('Not Found', { exact: true })).toHaveCount(0)
    await page.unroute(endpoint)
    await main.getByRole('button', { name: 'Retry' }).click()
    await expect(main.getByRole('table', { name: 'Registered nodes' })).toBeVisible()
    await page.goto(`/nodes/${randomUUID()}`)
    await expect(main.getByText('Node not found', { exact: true })).toBeVisible()
    await main.getByRole('link', { name: 'Back to nodes' }).click()
    await expect(main.getByRole('table')).toBeVisible()
  })

  await test.step('mobile navigation dismisses, returns focus, and opens real node details in light mode', async () => {
    await page.setViewportSize({ width: 390, height: 844 })
    const trigger = page.getByRole('button', { name: 'Open navigation' })
    await trigger.press('Enter')
    await expect(page.getByRole('dialog', { name: 'Navigation' })).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(trigger).toBeFocused()
    await trigger.click()
    await navigation.getByRole('link', { name: 'Nodes', exact: true }).click()
    await expect(page.getByRole('dialog', { name: 'Navigation' })).toHaveCount(0)
    await page.getByRole('button', { name: 'Switch to light theme' }).click()
    await expect(main.getByRole('columnheader')).toHaveText(['Name', 'Liveness'])
    await main.getByRole('link', { name: local!.name, exact: true }).click()
    await expect(main.getByRole('heading', { name: local!.name, level: 1 })).toBeVisible()
    expect(await page.evaluate('document.documentElement.scrollWidth')).toBe(390)
  })
})
