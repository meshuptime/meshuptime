import { describe, expect, it } from 'vitest'
import { activeNav, NAV, visibleNav } from './nav'

const session = (permissions: string[]) => ({ permissions }) as never

describe('nav', () => {
  it('lists entries in order', () => {
    expect(NAV.map((n) => n.label)).toEqual([
      'Overview', 'Monitors', 'Incidents', 'Maintenance', 'Nodes', 'Mesh', 'System', 'Status pages', 'Announcements', 'Notification log', 'Channels', 'Users', 'API tokens', 'Audit log', 'Account',
    ])
  })

  it('selects the most specific section without matching unrelated prefixes', () => {
    expect(activeNav('/notifications/channels/abc')?.label).toBe('Channels')
    expect(activeNav('/nodes/abc')?.group).toBe('Infrastructure')
    expect(activeNav('/nodes-unknown')).toBeUndefined()
  })

  it('visibleNav hides entries whose scope is missing; Account always present', () => {
    const labels = visibleNav(session(['monitors:read', 'system:read'])).map((n) => n.label)
    expect(labels).toEqual(['Overview', 'Monitors', 'System', 'Account'])
    expect(visibleNav(session([])).map((n) => n.label)).toEqual(['Account'])
  })

  it('Maintenance needs incidents:read', () => {
    expect(NAV.find((n) => n.label === 'Maintenance')).toMatchObject({ to: '/maintenance', scope: 'incidents:read' })
    expect(visibleNav(session(['incidents:read'])).map((n) => n.label)).toContain('Maintenance')
    expect(visibleNav(session(['monitors:read'])).map((n) => n.label)).not.toContain('Maintenance')
  })

  it('Incidents needs incidents:read', () => {
    expect(NAV.find((n) => n.label === 'Incidents')).toMatchObject({ to: '/incidents', scope: 'incidents:read' })
    expect(visibleNav(session(['incidents:read'])).map((n) => n.label)).toContain('Incidents')
    expect(visibleNav(session(['monitors:read'])).map((n) => n.label)).not.toContain('Incidents')
  })

  it('Channels needs notifications:read', () => {
    expect(NAV.find((n) => n.label === 'Channels')).toMatchObject({ to: '/notifications/channels', scope: 'notifications:read' })
    expect(visibleNav(session(['notifications:read'])).map((n) => n.label)).toContain('Channels')
    expect(visibleNav(session(['incidents:read'])).map((n) => n.label)).not.toContain('Channels')
  })
})
