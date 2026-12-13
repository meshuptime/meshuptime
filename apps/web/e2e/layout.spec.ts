import { expect, test, type Locator, type Page } from '@playwright/test'

// Use deterministic API responses: a single-node test stack has no peer lag or duplicate names.
const transport = { p99_lag_seconds: 0.012345678901234567, gaps: 0, queue_size: 1234567, members: 2, observed_at: '2026-12-01T00:00:00Z' }
const peers = ['down', 'alive'].map((liveness, i) => ({
  id: `00000000-0000-4000-a000-00000000000${i}`, name: 'edge', region: 'eu', liveness, app_version: '1.0',
}))
const mesh = { peers, transport, local_node_id: 'local', local_isolated: false }
const health = {
  status: 'ok', readiness: { ready: true }, process: { uptime_seconds: 10 }, monitoring: { status: 'running' },
  mesh: { alive: 1, down: 1, peers: 2, suspect: 0, unknown: 0, left: 0 }, replication: transport,
}
const incidentSummary = {
  open: { total: 1, by_kind: { auto: 1, manual: 0, maintenance: 0 }, by_impact: { critical: 1, minor: 0, major: 0, none: 0 } },
  maintenance: { scheduled: 1, in_progress: 0 },
}

async function consoleApi(page: Page, permissions: string[], responses: Record<string, unknown>) {
  await page.route('**/api/v1/**', (route) => {
    const path = new URL(route.request().url()).pathname.slice('/api/v1/'.length)
    if (path === 'events') return route.fulfill({ status: 400, json: { code: 'invalid-request' } })
    if (path === 'auth/session') return route.fulfill({ json: {
      principal: { kind: 'user', user: { username: 'operator', role: 'admin' } }, permissions, via: 'session', csrf_token: 'fixture',
    } })
    if (!(path in responses)) throw new Error(`Unexpected request: ${path}`)
    return route.fulfill({ json: responses[path] })
  })
}

// Cards can clip content without widening the document. Check the painted text against its container.
async function expectTextFits(locator: Locator, singleLine = false) {
  await expect(locator).toBeVisible()
  expect(await locator.evaluate(async (el, singleLine) => {
    await el.ownerDocument.fonts.ready
    const bounds = el.closest('[data-slot="card-content"], [data-slot="card"], [role="dialog"], header, main')!.getBoundingClientRect()
    const text = el.ownerDocument.createRange()
    text.selectNodeContents(el)
    const rects = [...text.getClientRects()]
    return el.scrollWidth <= el.clientWidth && (!singleLine || rects.length === 1)
      && rects.every((rect) => rect.left >= bounds.left - 1 && rect.right <= bounds.right + 1)
  }, singleLine), await locator.textContent() ?? '').toBe(true)
}

test('long replication decimals and incident badges fit inside their own cells at panel breakpoints', async ({ page }) => {
  await consoleApi(page, ['system:read', 'mesh:read', 'monitors:read', 'incidents:read'], {
    mesh,
    'system/health': health,
    'monitors/summary': { total: 0 },
    'incidents/summary': incidentSummary,
    incidents: { items: [] },
  })
  await page.goto('/')
  await page.locator('summary').click()
  const lag = page.getByTestId('repl-lag')
  await expect(lag).toBeVisible()
  await page.evaluate('document.fonts.ready')
  for (const width of [320, 390, 768, 960, 1052, 1440]) {
    await page.setViewportSize({ width, height: 850 })
    if (width === 1052) await page.getByRole('button', { name: 'Switch to light theme' }).click()
    if (width === 1440) await page.getByRole('button', { name: 'Collapse sidebar' }).click()
    await expectTextFits(lag, true)
    const critical = page.getByTestId('impact-critical')
    expect(await critical.evaluate((value) => {
      const cell = value.parentElement!
      return cell.scrollWidth <= cell.clientWidth
    }), `critical at ${width}px`).toBe(true)
    expect(await page.evaluate('document.documentElement.scrollWidth')).toBe(width)
  }
  await expect(lag).toHaveText('12.35 ms')
  await expect(page.getByTestId('repl-gaps')).toHaveText('0')
  const rows = page.getByRole('region', { name: 'Mesh' }).getByRole('listitem')
  await expect(rows.filter({ hasText: 'down' })).toContainText('00000000')
  await expect(rows.filter({ hasText: 'alive' })).toContainText('00000001')
})

test('Mesh and System keep the same lag units and expose complete node and build IDs', async ({ page }) => {
  const sha = 'c0ffee42'.repeat(5)
  await consoleApi(page, ['system:read', 'mesh:read'], {
    mesh, 'system/health': health,
    system: { node_id: peers[0].id, node_name: 'edge', git_sha: sha, started_at: transport.observed_at, uptime_seconds: 10 },
  })
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto('/mesh')
  await expectTextFits(page.getByText('12.35 ms'))
  await page.goto('/system')
  for (const value of [sha, peers[0].id, '12.35 ms']) await expectTextFits(page.getByText(value, { exact: true }))
})

test('a long channel name and URL stay readable beside delivery and editing controls', async ({ page }) => {
  const channel = {
    id: peers[0].id, name: 'Billing alerts for the production environment', enabled: true, events: ['opened'], monitors: 'all',
    deliverable_by: [peers[1].id], target: { type: 'webhook', url: `https://example.org/${'a'.repeat(72)}` },
    created_at: transport.observed_at, updated_at: transport.observed_at,
  }
  await consoleApi(page, ['notifications:read', 'notifications:write', 'monitors:read'], {
    'notification-channels': { items: [channel] }, [`notification-channels/${channel.id}`]: channel, monitors: { items: [] },
    notifications: { items: [{
      id: peers[1].id, channel_id: channel.id, state: 'failed', on: 'opened', attempts: 2,
      created_at: transport.observed_at, last_detail: `Webhook failed: ${channel.target.url}`,
    }] },
  })
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto('/notifications/channels')
  const create = page.getByRole('button', { name: 'New channel' })
  await expect(create).toBeInViewport({ ratio: 1 })
  expect(await page.evaluate('document.documentElement.scrollWidth')).toBe(320)
  await create.click()
  await expectTextFits(page.getByRole('dialog').getByText('announcement', { exact: true }), true)
  await page.keyboard.press('Escape')
  await page.getByRole('link', { name: channel.name }).click()
  await expectTextFits(page.getByRole('heading', { name: channel.name }))
  await expectTextFits(page.getByText(channel.target.url))
  await expect(page.getByRole('button', { name: 'Send test' })).toBeInViewport({ ratio: 1 })
  await page.goto('/notifications')
  const detail = page.getByRole('cell').filter({ hasText: 'Show full detail' })
  await expect(detail).toBeVisible()
  expect(await detail.evaluate((cell) => cell.scrollWidth <= cell.clientWidth)).toBe(true)
  await detail.getByText('Show full detail').click()
  await expect(detail.getByText(`Webhook failed: ${channel.target.url}`)).toBeVisible()
  expect(await detail.evaluate((cell) => cell.scrollWidth <= cell.clientWidth)).toBe(true)
})

test('a long username leaves room for administration controls on a phone', async ({ page }) => {
  const user = { id: peers[0].id, username: 'administrator'.repeat(4), role: 'editor', status: 'active', created_at: transport.observed_at }
  await consoleApi(page, ['users:read', 'users:write'], {
    [`users/${user.id}`]: user, [`users/${user.id}/passkeys`]: { items: [] },
  })
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto(`/users/${user.id}`)
  await expectTextFits(page.getByRole('heading', { name: user.username }))
  await expectTextFits(page.getByRole('banner').getByText('Administration'), true)
  await expect(page.getByRole('button', { name: 'User menu' })).toBeInViewport({ ratio: 1 })
  await expect(page.getByRole('button', { name: 'Delete user' })).toBeInViewport({ ratio: 1 })
  expect(await page.evaluate('document.documentElement.scrollWidth')).toBe(320)
})

async function openMonitor(page: Page) {
  const monitor = {
    id: peers[0].id, name: 'checkout'.repeat(8), revision: { id: peers[1].id }, status: 'active', conflicts: [],
    check: { type: 'tcp', host: 'example.org', port: 443 }, interval_seconds: 60, timeout_ms: 5000,
  }
  const incident = {
    id: peers[1].id, title: 'Database maintenance', kind: 'maintenance', lifecycle: 'open', phase: 'scheduled',
    monitors: [monitor.id], window: { starts_at: transport.observed_at, ends_at: '2026-12-01T01:00:00Z' },
    opened_at: transport.observed_at, events: [],
  }
  const path = `monitors/${monitor.id}`
  await consoleApi(page, ['monitors:read', 'incidents:read'], {
    monitors: { items: [monitor] }, [path]: monitor, [`${path}/revisions`]: { items: [] },
    [`${path}/health`]: { state: 'operational', counted: 1, failing: 0, probes: [] },
    [`${path}/schedule`]: { rank: [], assigned: [], windows: [], settled: true },
    [`${path}/uptime`]: { node_id: peers[0].id, since: transport.observed_at, up: 1, down: 0, probe_errors: 0, ratio: 1, latency_max_ms: 120000 },
    [`${path}/observations`]: { node_id: peers[0].id, items: [
      { id: 'new', started_at: '2026-12-01T00:01:00Z', outcome: 'up', latency_ms: 12, message: '' },
      { id: 'old', started_at: transport.observed_at, outcome: 'down', latency_ms: 120000, message: 'x'.repeat(100) },
    ] },
    'incidents/summary': incidentSummary, incidents: { items: [incident] }, [`incidents/${incident.id}`]: incident,
  })
  await page.goto(`/${path}`)
  return { monitor, incident }
}

test('latency ticks are legible on a phone and both endpoint tooltips stay inside the plot', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 568 })
  await openMonitor(page)
  const chart = page.getByRole('img', { name: /Latency in milliseconds/ })
  const tick = chart.locator('text').first()
  await expect.poll(async () => (await tick.boundingBox())?.height).toBeGreaterThanOrEqual(10)
  const bounds = (await chart.boundingBox())!
  for (const [x, text] of [[2, '120000 ms (down)'], [bounds.width - 2, '12 ms']] as const) {
    await chart.hover({ position: { x, y: 12 } })
    await expectTextFits(page.locator('figure').getByText(text))
  }
  const history = page.getByRole('region', { name: 'Observation history' })
  await history.getByText('Show full detail').click()
  await expect(history.getByText('x'.repeat(100))).toBeVisible()
})

test('maintenance times leave the title usable, and the linked incident fits long monitor names', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  const { monitor, incident } = await openMonitor(page)
  await expectTextFits(page.getByTestId('uptime-max'), true)
  const windows = page.getByRole('list', { name: 'Scheduled and in-progress maintenance' })
  const link = windows.getByRole('link', { name: incident.title })
  await expectTextFits(link)
  await link.click()
  await expectTextFits(page.getByRole('link', { name: monitor.name }))
})

test('small screens keep long scope labels and the one-time enrollment controls accessible', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 480 })
  const scopes = ['announcements', 'incidents', 'mesh', 'monitors', 'notifications', 'status_pages', 'tokens', 'users']
    .flatMap((resource) => [`${resource}:read`, `${resource}:write`])
  await consoleApi(page, scopes, {
    tokens: { items: [{ id: peers[0].id, kind: 'cluster', name: 'automation', scopes, created_at: transport.observed_at }] }, mesh,
    'mesh/enrollments': { package: 'x'.repeat(4096), expires_at: '2026-12-01T00:00:00Z' },
  })
  await page.goto('/tokens')
  await page.getByText(`${scopes.length} scopes`).click()
  await expect(page.getByText('announcements:write')).toBeVisible()
  await page.setViewportSize({ width: 768, height: 900 })
  await page.getByRole('button', { name: 'New cluster token' }).click()
  const dialog = page.getByRole('dialog')
  await expect(dialog).toBeVisible()
  // A resize must constrain the open dialog immediately, even before any transitions finish.
  await page.setViewportSize({ width: 320, height: 480 })
  expect(await dialog.evaluate((el) => el.offsetHeight)).toBeLessThanOrEqual(480)
  await expectTextFits(dialog.getByText('announcements:write'), true)
  await expect(dialog).toBeInViewport({ ratio: 1 })
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true)
  await dialog.getByRole('button', { name: 'Cancel' }).click()
  await page.goto('/mesh')
  await page.getByRole('button', { name: 'Add node' }).click()
  await dialog.getByLabel('Name').fill('new-peer')
  await dialog.getByRole('button', { name: 'Create enrollment' }).click()
  await expect(dialog).toHaveAccessibleName('Enrollment package')
  await expect(dialog).toBeInViewport({ ratio: 1 })
  await dialog.getByRole('checkbox').click()
  await dialog.getByRole('button', { name: 'Done' }).click()
  await expect(dialog).toHaveCount(0)
})
