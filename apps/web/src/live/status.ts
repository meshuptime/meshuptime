import { useSyncExternalStore } from 'react'
import { POLL_MS } from '@/features/system/queries'

/** The event stream's topics; each needs its read scope. */
export type LiveTopic = 'health' | 'incidents' | 'mesh' | 'status_pages' | 'announcements'

/** Where the console's live updates stand. Only `live` slows the covered polls down. */
export type LiveStatus =
  /** No stream: no session yet, or the session can read no topic. */
  | { state: 'off' }
  | { state: 'connecting' }
  | { state: 'live'; topics: readonly LiveTopic[] }
  /** Disconnected and polling; a reconnect is scheduled. `busy` is a 429 `too-many-streams`. */
  | { state: 'retrying'; reason: 'ended' | 'failed' | 'busy' }
  /** The tab has been hidden a while, so its stream is closed; it reconnects when the tab is shown. */
  | { state: 'paused' }
  /**
   * Polling until the session changes: the credential was revoked or does not cover the topics (`revoked`,
   * `forbidden`), the session ended (`unauthenticated`), or the node refused the request itself (`rejected`, a 400).
   */
  | { state: 'stopped'; reason: 'revoked' | 'forbidden' | 'unauthenticated' | 'rejected' }

/** While a topic is live, the queries it covers still poll this often, as a safety net. */
export const LIVE_POLL_MS = 60_000

const OFF: LiveStatus = { state: 'off' }
const listeners = new Set<() => void>()
let current: LiveStatus = OFF

export const liveStore = {
  get(): LiveStatus {
    return current
  },
  set(next: LiveStatus): void {
    current = next
    for (const fn of [...listeners]) fn()
  },
  subscribe(fn: () => void): () => void {
    listeners.add(fn)
    return () => {
      listeners.delete(fn)
    }
  },
}

export const useLiveStatus = (): LiveStatus => useSyncExternalStore(liveStore.subscribe, liveStore.get, () => OFF)

export const isLive = (topic: LiveTopic): boolean => current.state === 'live' && current.topics.includes(topic)

/**
 * The `refetchInterval` of a query the stream covers: `POLL_MS` (10 s) while polling, `LIVE_POLL_MS` while `topic` is
 * live. It is read whenever TanStack Query reschedules the query (after every fetch), so options built earlier follow
 * the switch; on a drop the stream refreshes the covered views at once, which puts them back on 10 s straight away.
 *
 * Covered: queries whose changes the topic's events announce. Not covered, and left on `POLL_MS`: the mesh read
 * (replication telemetry and peer readiness change without events), one monitor's health (per-probe verdicts are
 * not in `monitor.health`), observations, system health and the notification log.
 */
export const pollInterval =
  (topic: LiveTopic) =>
  (): number =>
    isLive(topic) ? LIVE_POLL_MS : POLL_MS
