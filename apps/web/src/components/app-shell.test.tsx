import { screen, waitFor } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { renderApp } from '../../test/app'
import { mockIncidentSession } from '../../test/incidents'
import { server } from '../../test/msw'

const SCOPES = ['system:read', 'monitors:read', 'notifications:read', 'incidents:read']

/** The labels of the sidebar entries marked active. */
function activeLabels(): string[] {
  return Array.from(document.querySelectorAll('[data-sidebar="menu-button"][data-active="true"]')).map(
    (e) => e.textContent ?? '',
  )
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
  mockIncidentSession(SCOPES)
  server.use(
    http.get('/api/v1/notifications', () => HttpResponse.json({ items: [] })),
    http.get('/api/v1/notification-channels', () => HttpResponse.json({ items: [] })),
  )
})

describe('sidebar active entry', () => {
  it('a monitor detail path highlights Monitors', async () => {
    await renderApp('/monitors/abc')
    await screen.findByRole('link', { name: 'Monitors' })
    await waitFor(() => expect(activeLabels()).toEqual(['Monitors']))
  })

  it('the root highlights only Overview', async () => {
    await renderApp('/')
    expect(await screen.findByRole('link', { name: 'Overview' })).toHaveAttribute('aria-current', 'page')
    await waitFor(() => expect(activeLabels()).toEqual(['Overview']))
  })

  it('groups visible destinations and uses the same content title on other routes', async () => {
    await renderApp('/notifications')
    const nav = await screen.findByRole('navigation', { name: 'Main' })
    expect(nav).toContainElement(screen.getByRole('group', { name: 'Notifications' }))
    expect(screen.queryByRole('group', { name: 'Administration' })).not.toBeInTheDocument()
    const h1 = await screen.findByRole('heading', { name: 'Notification log', level: 1 })
    expect(h1.closest('[data-slot="console-page-header"]')).not.toBeNull()
    expect(h1.closest('#console-main')).not.toBeNull()
  })

  it('/notifications/channels highlights Channels, not the log', async () => {
    await renderApp('/notifications/channels')
    await screen.findByRole('link', { name: 'Notification log' })
    await waitFor(() => expect(activeLabels()).toEqual(['Channels']))
  })

  it('/notifications highlights the log only', async () => {
    await renderApp('/notifications')
    await screen.findByRole('link', { name: 'Channels' })
    await waitFor(() => expect(activeLabels()).toEqual(['Notification log']))
  })
})
