import {
  ActivityIcon, BellIcon, CalendarClockIcon, CircleUserRoundIcon, ClipboardListIcon,
  GaugeIcon, KeyRoundIcon, LayoutDashboardIcon, MegaphoneIcon, NetworkIcon,
  RadioTowerIcon, ServerIcon, TriangleAlertIcon, UsersIcon, WorkflowIcon, type LucideIcon,
} from 'lucide-react'
import { can, type Scope, type Session } from '@/auth/session'

type NavGroup = 'Monitoring' | 'Infrastructure' | 'Publishing' | 'Notifications' | 'Administration' | 'Account'
interface NavItem {
  to: `/${string}`
  label: string
  group: NavGroup
  icon: LucideIcon
  /** `null` means every signed-in user sees it. */
  scope: Scope | null
}

export const NAV = [
  { to: '/', label: 'Overview', group: 'Monitoring', icon: LayoutDashboardIcon, scope: 'system:read' },
  { to: '/monitors', label: 'Monitors', group: 'Monitoring', icon: ActivityIcon, scope: 'monitors:read' },
  { to: '/incidents', label: 'Incidents', group: 'Monitoring', icon: TriangleAlertIcon, scope: 'incidents:read' },
  { to: '/maintenance', label: 'Maintenance', group: 'Monitoring', icon: CalendarClockIcon, scope: 'incidents:read' },
  { to: '/nodes', label: 'Nodes', group: 'Infrastructure', icon: ServerIcon, scope: 'nodes:read' },
  { to: '/mesh', label: 'Mesh', group: 'Infrastructure', icon: NetworkIcon, scope: 'mesh:read' },
  { to: '/system', label: 'System', group: 'Infrastructure', icon: GaugeIcon, scope: 'system:read' },
  { to: '/status-pages', label: 'Status pages', group: 'Publishing', icon: RadioTowerIcon, scope: 'status_pages:read' },
  { to: '/announcements', label: 'Announcements', group: 'Publishing', icon: MegaphoneIcon, scope: 'announcements:read' },
  { to: '/notifications', label: 'Notification log', group: 'Notifications', icon: BellIcon, scope: 'notifications:read' },
  { to: '/notifications/channels', label: 'Channels', group: 'Notifications', icon: WorkflowIcon, scope: 'notifications:read' },
  { to: '/users', label: 'Users', group: 'Administration', icon: UsersIcon, scope: 'users:read' },
  { to: '/tokens', label: 'API tokens', group: 'Administration', icon: KeyRoundIcon, scope: 'tokens:read' },
  { to: '/audit', label: 'Audit log', group: 'Administration', icon: ClipboardListIcon, scope: 'audit:read' },
  { to: '/account', label: 'Account', group: 'Account', icon: CircleUserRoundIcon, scope: null },
] as const satisfies readonly NavItem[]

export function visibleNav(session: Session) {
  return NAV.filter((n) => n.scope === null || can(session, n.scope))
}

export function activeNav(pathname: string) {
  // Prefer the deepest section; Channels should not also select the Notification log.
  return NAV.reduce<(typeof NAV)[number] | undefined>((best, item) => {
    const matches = pathname === item.to || (item.to !== '/' && pathname.startsWith(`${item.to}/`))
    return matches && (!best || item.to.length > best.to.length) ? item : best
  }, undefined)
}
