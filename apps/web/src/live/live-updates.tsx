import { useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { useEffect, useRef, type ReactNode } from 'react'
import { sessionQuery } from '@/auth/session'
import { refreshAnnouncementViews } from '@/features/announcements/refresh'
import { refreshIncidentViews } from '@/features/incidents/queries'
import { refreshMeshViews } from '@/features/mesh/queries'
import { refreshMonitorHealthViews, refreshMonitorViews } from '@/features/monitors/queries'
import { refreshStatusPageViews } from '@/features/status-pages/queries'
import { liveStore, type LiveStatus, type LiveTopic } from './status'
import { openEventStream, type StreamStatus } from './stream'
import { EVENT_REFRESH, liveTopics, REFRESH_TOPIC, TOPIC_REFRESH, type RefreshKey } from './topics'

/** The single invalidation hooks (mutations use the same ones). Events never write data into a cache. */
const REFRESH: Record<RefreshKey, (qc: QueryClient) => Promise<unknown>> = {
  'monitor-health': refreshMonitorHealthViews,
  monitors: refreshMonitorViews,
  incidents: refreshIncidentViews,
  mesh: refreshMeshViews,
  status_pages: refreshStatusPageViews,
  announcements: refreshAnnouncementViews,
}

/**
 * Refresh rounds never overlap and start at least this long after the previous one settled: the first event refreshes
 * at once, and whatever arrives meanwhile is one more round. A busy stream (many monitors whose counts move) costs at
 * most one refetch of the open views every 2 s, and a slow refetch (one that pages) is never cancelled by the next.
 */
const MIN_REFRESH_GAP_MS = 2_000

/**
 * A round waits this long at most. A refetch that never settles (a node that died mid-request behind a proxy with no
 * response timeout) must not hold every later refresh while the badge says "Live": the next round's invalidation then
 * cancels the hung query and starts it again.
 */
const ROUND_CAP_MS = 30_000

/**
 * A tab hidden this long closes its stream: on HTTP/1.1 a browser allows six connections per host across all tabs,
 * and each open stream holds one. Showing the tab reconnects from the last event id.
 */
const HIDDEN_CLOSE_MS = 45_000

function toLiveStatus(s: StreamStatus, topics: readonly LiveTopic[]): LiveStatus {
  switch (s.kind) {
    case 'connecting':
      return { state: 'connecting' }
    case 'open':
      return { state: 'live', topics }
    case 'waiting':
      return { state: 'retrying', reason: s.reason }
    case 'paused':
      return { state: 'paused' }
    case 'stopped':
      return { state: 'stopped', reason: s.reason }
  }
}

/**
 * One event stream per signed-in session, for the topics its permissions allow (none: no stream). Events only
 * invalidate; while a topic is live its covered queries poll about once a minute (see `pollInterval`), and the
 * stream state is in `liveStore` for the top bar. Unmounting, or a session whose topics change, closes the stream.
 */
export function LiveUpdates({ children }: { children: ReactNode }) {
  const qc = useQueryClient()
  const { data: session } = useQuery(sessionQuery)
  const key = liveTopics(session).join(',')
  // Refreshes a closed stream still owed, for the stream that replaces it (the session's topics changed).
  const owedRef = useRef(new Set<RefreshKey>())

  useEffect(() => {
    const owed = owedRef.current
    if (!key) {
      owed.clear()
      liveStore.set({ state: 'off' })
      return
    }
    const topics = key.split(',') as LiveTopic[]
    let disposed = false
    let hidden = document.visibilityState === 'hidden'

    // Refresh rounds: pending keys, run one round at a time, spaced by MIN_REFRESH_GAP_MS, held while hidden.
    const pending = new Set<RefreshKey>()
    let roundTimer: ReturnType<typeof setTimeout> | undefined
    let roundCap: ReturnType<typeof setTimeout> | undefined
    let roundRunning = false
    let lastRoundEnd = -Infinity
    const schedule = () => {
      if (disposed || hidden || roundRunning || roundTimer !== undefined || pending.size === 0) return
      roundTimer = setTimeout(() => void runRound(), Math.max(0, lastRoundEnd + MIN_REFRESH_GAP_MS - Date.now()))
    }
    const runRound = async () => {
      roundTimer = undefined
      let due = [...pending]
      pending.clear()
      if (due.includes('monitors')) due = due.filter((k) => k !== 'monitor-health')
      roundRunning = true
      await Promise.race([
        Promise.all(due.map((k) => REFRESH[k](qc))),
        new Promise<void>((resolve) => {
          roundCap = setTimeout(resolve, ROUND_CAP_MS)
        }),
      ])
      clearTimeout(roundCap)
      roundCap = undefined
      roundRunning = false
      lastRoundEnd = Date.now()
      schedule()
    }
    const refresh = (keys: Iterable<RefreshKey>) => {
      for (const k of keys) if (topics.includes(REFRESH_TOPIC[k])) pending.add(k)
      schedule()
    }
    const refreshAll = () => refresh(topics.map((t) => TOPIC_REFRESH[t]))

    refresh(owed)
    owed.clear()

    let opens = 0
    let live = false
    const stream = openEventStream({
      topics,
      onEvent(kind) {
        // `resync`: events were missed (or this is another node): refetch every topic's snapshot.
        const k = EVENT_REFRESH.get(kind)
        if (kind === 'resync') refreshAll()
        else if (k) refresh([k])
      },
      onStatus(s) {
        const wasLive = live
        live = s.kind === 'open'
        liveStore.set(toLiveStatus(s, topics))
        if (s.kind === 'open') {
          // A reconnect that could not resume (no id to send) has no replay: refetch what the gap may have missed.
          if (opens++ > 0 && !s.resumed) refreshAll()
        } else if (wasLive && s.kind !== 'paused') {
          // The stream dropped: catch up now. The refetch also puts the covered polls back on 10 s at once. (A tab
          // paused while hidden does not poll, and TanStack Query refetches stale views when it is shown.)
          refreshAll()
        }
        // Revoked, or a 403: the session's permissions may have changed. A new topic set reopens the stream; the
        // same set stays stopped. A 401 is the API client's sign-out flow already.
        if (s.kind === 'stopped' && (s.reason === 'revoked' || s.reason === 'forbidden')) {
          void qc.invalidateQueries({ queryKey: sessionQuery.queryKey })
        }
      },
    })

    let hiddenTimer: ReturnType<typeof setTimeout> | undefined
    const onVisibility = () => {
      hidden = document.visibilityState === 'hidden'
      if (hidden) {
        hiddenTimer ??= setTimeout(() => {
          hiddenTimer = undefined
          // A microtask later, not inside the timer callback: under Node (undici behind MSW's socket interception, in
          // the tests) aborting a fetch synchronously within a timer callback trips an internal assertion. Harmless in
          // browsers.
          void Promise.resolve().then(() => stream.pause())
        }, HIDDEN_CLOSE_MS)
        return
      }
      clearTimeout(hiddenTimer)
      hiddenTimer = undefined
      stream.resume() // only if it was paused: reconnects now, from the last id
      schedule() // the refreshes held while hidden
    }
    // The network is back: don't sit out the rest of a backoff.
    const onOnline = () => stream.retryNow()
    if (hidden) onVisibility()
    document.addEventListener('visibilitychange', onVisibility)
    window.addEventListener('online', onOnline)

    return () => {
      disposed = true
      stream.close()
      clearTimeout(roundTimer)
      clearTimeout(roundCap)
      clearTimeout(hiddenTimer)
      document.removeEventListener('visibilitychange', onVisibility)
      window.removeEventListener('online', onOnline)
      for (const k of pending) owed.add(k)
      liveStore.set({ state: 'off' })
    }
  }, [key, qc])

  return children
}
