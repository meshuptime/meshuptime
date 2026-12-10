import { infiniteQueryOptions, queryOptions, useMutation, useQueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import type { components } from '@/api/schema'
import { toApiError } from '@/api/errors'
import { POLL_MS } from '@/features/system/queries'
import type { Tone } from '@/lib/format'
import { collectAll } from '@/lib/paging'

export type Notification = components['schemas']['NotificationResponse']
export type NotificationState = components['schemas']['NotificationStateDto']

export type NotifyOn = components['schemas']['NotifyOnDto']

export const PAGE_SIZE = 50

export interface LogFilters {
  state?: NotificationState
  channel?: string
  on?: NotifyOn
  announcement?: string
}

/** Newest first; a cursor works only with the order it came from, so `order` is in the key. */
const ORDER = 'newest' as const

/** The log polls: deliveries settle in the background. */
export const logQuery = (f: LogFilters) =>
  infiniteQueryOptions({
    queryKey: ['notifications', 'log', ORDER, f.state ?? null, f.channel ?? null, f.on ?? null, f.announcement ?? null],
    initialPageParam: undefined as string | undefined,
    refetchInterval: POLL_MS,
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET('/api/v1/notifications', {
          params: { query: { limit: PAGE_SIZE, cursor: pageParam, order: ORDER, state: f.state, channel: f.channel, on: f.on, announcement: f.announcement } },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

export function notificationTone(s: NotificationState): Tone {
  switch (s) {
    case 'pending':
    case 'suppressed':
      return 'muted'
    case 'delivered':
      return 'ok'
    case 'failed':
      return 'warn'
    case 'dead':
      return 'down'
  }
}

export const canRetry = (n: Notification): boolean => n.state === 'failed' || n.state === 'dead'

/**
 * Due when the next attempt is not in the future (this also covers one at or before its creation, and a retried
 * notification the delivering node has not picked up yet). The 10 s poll keeps `now` fresh.
 */
export const isDueNow = (n: Notification, now: number = Date.now()): boolean =>
  !!n.next_attempt_at && new Date(n.next_attempt_at).getTime() <= Math.max(new Date(n.created_at).getTime(), now)

/** Every channel's name by id, so log rows show names; unknown ids fall back to a short id. */
export const channelNamesQuery = () =>
  queryOptions({
    queryKey: ['channels', 'names'],
    retry: false,
    staleTime: 30_000,
    queryFn: async () => {
      const { items } = await collectAll((cursor) =>
        unwrap(api.GET('/api/v1/notification-channels', { params: { query: { limit: 200, cursor } } })),
      )
      return new Map(items.map((c) => [c.id, c.name]))
    },
  })

export const channelLabel = (names: Map<string, string> | undefined, id: string): string =>
  names?.get(id) ?? id.slice(0, 8)

export function useRetryNotification() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (id: string) => {
      const { data, error, response } = await api.POST('/api/v1/notifications/{id}/retry', {
        params: { path: { id } },
      })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown by the page
    // A 409 means the notification moved on: refresh either way.
    onSettled: () => qc.invalidateQueries({ queryKey: ['notifications', 'log'] }),
  })
}
