import { can, type Scope, type Session } from '@/auth/session'
import type { LiveTopic } from './status'

/** Each topic needs its read scope; asking for one without it is a 403 before anything streams. */
const TOPIC_SCOPE: Record<LiveTopic, Scope> = {
  health: 'monitors:read',
  incidents: 'incidents:read',
  mesh: 'mesh:read',
  status_pages: 'status_pages:read',
  announcements: 'announcements:read',
}

/** The topics this session may read, in a fixed order (so the same set is the same stream). None: no stream. */
export function liveTopics(session: Session | undefined): LiveTopic[] {
  if (!session) return []
  return (Object.keys(TOPIC_SCOPE) as LiveTopic[]).filter((t) => can(session, TOPIC_SCOPE[t]))
}

/**
 * A set of views to refetch. `monitor-health` is the narrow one (health, summary, lists, details); `monitors` is every
 * monitor view. The provider maps each to its single invalidation hook.
 */
export type RefreshKey = 'monitor-health' | 'monitors' | 'incidents' | 'mesh' | 'status_pages' | 'announcements'

/** The topic a refresh belongs to: it only runs while that topic is subscribed. */
export const REFRESH_TOPIC: Record<RefreshKey, LiveTopic> = {
  'monitor-health': 'health',
  monitors: 'health',
  incidents: 'incidents',
  mesh: 'mesh',
  status_pages: 'status_pages',
  announcements: 'announcements',
}

/** Everything a topic covers: what `resync`, a dropped stream or a reconnect that could not resume refreshes. */
export const TOPIC_REFRESH: Record<LiveTopic, RefreshKey> = {
  health: 'monitors',
  incidents: 'incidents',
  mesh: 'mesh',
  status_pages: 'status_pages',
  announcements: 'announcements',
}

/**
 * What each event kind refreshes, by name only (payloads are never read). Kinds not listed are ignored, so a newer
 * server can add some; `resync` refreshes every subscribed topic and is handled by the caller.
 */
export const EVENT_REFRESH: ReadonlyMap<string, RefreshKey> = new Map<string, RefreshKey>([
  ['monitor.health', 'monitor-health'],
  ['monitor.removed', 'monitor-health'],
  // Replaces the per-monitor events when one evaluation changes many monitors (a node joining or leaving): the busy
  // case, so the same narrow refresh, not observations, uptime and revisions too.
  ['health.reload', 'monitor-health'],
  ['incident.changed', 'incidents'],
  ['incidents.reload', 'incidents'],
  ['mesh.member', 'mesh'],
  ['mesh.local', 'mesh'],
  ['status_page.changed', 'status_pages'],
  ['status_page.removed', 'status_pages'],
  ['status_pages.reload', 'status_pages'],
  ['announcement.changed', 'announcements'],
  ['announcement.removed', 'announcements'],
  ['announcements.reload', 'announcements'],
])
