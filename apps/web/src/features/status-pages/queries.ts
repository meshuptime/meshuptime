import { infiniteQueryOptions, queryOptions, useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import type { components } from '@/api/schema'
import { ApiError, toApiError } from '@/api/errors'
import { refreshAnnouncementViews } from '@/features/announcements/refresh'
import { isNotFound, NOT_FOUND_RETRIES, NOT_FOUND_RETRY_MS } from '@/features/incidents/queries'
import { isLimitReached, isStale } from '@/lib/conflicts'
import { pollInterval } from '@/live/status'
import type { StatusPageSearch } from './search'

export type StatusPage = components['schemas']['StatusPageResponse']
export type StatusPageItem = components['schemas']['StatusPageListItem']
export type StatusPageWrite = components['schemas']['StatusPageWrite']
export type StatusPageSummary = components['schemas']['StatusPagesSummaryResponse']

export type PublicSummary = components['schemas']['PublicSummaryDto']
export type StatusPagePreview = components['schemas']['StatusPagePreview']
export type StatusPageLive = components['schemas']['StatusPageLive']

export const PAGE_SIZE = 50

/** While a shown `live` is null the board has not computed this version: refetch every `intervalMs`, for at most `maxMs`. */
const LIVE_POLLING = { intervalMs: 2000, maxMs: 30_000 }
let livePolling = { ...LIVE_POLLING }
/** Tests only: shorten the schedule; no argument restores the real one. */
export const setLivePollingForTests = (over: Partial<typeof LIVE_POLLING> = {}) => {
  livePolling = { ...LIVE_POLLING, ...over }
}

const nullSince = new WeakMap<object, number>()

export const livePollingMaxMs = () => livePolling.maxMs

/** A write's response starts a new version: whatever null episode was running is over, so the next null polls afresh. */
const resetLiveEpochs = (qc: QueryClient) => {
  for (const q of qc.getQueryCache().findAll({ queryKey: ['status-pages'] })) nullSince.delete(q)
}

/** A `refetchInterval` body: poll while `anyNull`, for at most `maxMs` since the data first showed null; else never. */
function pollWhileNull(query: object, anyNull: boolean): number | false {
  if (!anyNull) {
    nullSince.delete(query)
    return false
  }
  const now = Date.now()
  const since = nullSince.get(query) ?? now
  nullSince.set(query, since)
  return now - since < livePolling.maxMs ? livePolling.intervalMs : false
}

/**
 * Page events refresh these views. A null `live` also polls briefly for the board to compute this version.
 * A cursor works only with the sort and order it came from, so both are in the key: changing either starts again from
 * the first page. They are what the URL gave (absent means the server's default).
 */
export const statusPagesQuery = (f: StatusPageSearch) =>
  infiniteQueryOptions({
    queryKey: ['status-pages', 'list', f.sort ?? null, f.order ?? null, f.public ?? null, f.conflicted ?? null, f.overall ?? null, f.q ?? null],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET('/api/v1/status-pages', {
          params: {
            query: {
              limit: PAGE_SIZE,
              cursor: pageParam,
              sort: f.sort,
              order: f.order,
              public: f.public,
              conflicted: f.conflicted,
              overall: f.overall,
              q: f.q,
            },
          },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    refetchInterval: (query) =>
      query.state.data ? pollWhileNull(query, query.state.data.pages.some((p) => p.items.some((i) => i.live === null))) : false,
  })

export const statusPagesSummaryQuery = () =>
  queryOptions({
    queryKey: ['status-pages', 'summary'],
    refetchInterval: pollInterval('status_pages'),
    queryFn: () => unwrap(api.GET('/api/v1/status-pages/summary')),
  })

/** A fresh page may 404 on another node until it replicates: retry the detail a few times. */
export const statusPageQuery = (id: string) =>
  queryOptions({
    queryKey: ['status-pages', 'detail', id],
    retry: (count, e) => isNotFound(e) && count < NOT_FOUND_RETRIES,
    retryDelay: NOT_FOUND_RETRY_MS,
    refetchInterval: (query) => (query.state.data ? pollWhileNull(query, query.state.data.live === null) : false),
    queryFn: () => unwrap(api.GET('/api/v1/status-pages/{id}', { params: { path: { id } } })),
  })

/** What the public page would serve now (the board's snapshot if current, else computed). Drafts preview too. */
export const statusPagePreviewQuery = (id: string) =>
  queryOptions({
    queryKey: ['status-pages', 'preview', id],
    queryFn: () => unwrap(api.GET('/api/v1/status-pages/{id}/preview', { params: { path: { id } } })),
  })

/** Previews an unsaved spec: nothing is stored. `id` is the saved page being edited, if any. */
export function usePreviewStatusPage() {
  return useMutation({
    mutationFn: async ({ id, body }: { id?: string; body: StatusPageWrite }) => {
      const { data, error, response } = await api.POST('/api/v1/status-pages/preview', {
        params: { query: { id } },
        body,
      })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the form
  })
}

export { isLimitReached, isStale }

export const isSlugTaken = (e: unknown): e is ApiError => e instanceof ApiError && e.status === 409 && e.code === 'slug-taken'
export const isDomainTaken = (e: unknown): e is ApiError => e instanceof ApiError && e.status === 409 && e.code === 'domain-taken'

/**
 * The one place that refreshes every status-page view: lists, details and the summary all live under the
 * `status-pages` key prefix. Every mutation calls this, and live events will.
 */
export const refreshStatusPageViews = (qc: QueryClient) => qc.invalidateQueries({ queryKey: ['status-pages'] })

export function useCreateStatusPage() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (body: StatusPageWrite) => {
      const { data, error, response } = await api.POST('/api/v1/status-pages', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: (e) => {
      // At the cap the summary's numbers are what changed under us.
      if (isLimitReached(e)) return refreshStatusPageViews(qc)
    },
    onSuccess: (d) => {
      resetLiveEpochs(qc)
      qc.setQueryData(statusPageQuery(d.id).queryKey, d)
      return refreshStatusPageViews(qc)
    },
  })
}

/** PUT with `If-Match: <etag>`: a stale write fails with 412 and is never retried or overwritten. */
export function useSaveStatusPage() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag, body }: { id: string; etag: string; body: StatusPageWrite }) => {
      const { data, error, response } = await api.PUT('/api/v1/status-pages/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
        body,
      })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the form
    onSuccess: (d) => {
      resetLiveEpochs(qc)
      qc.setQueryData(statusPageQuery(d.id).queryKey, d)
      return refreshStatusPageViews(qc)
    },
  })
}

export function useDeleteStatusPage() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag }: { id: string; etag: string }) => {
      const { error, response } = await api.DELETE('/api/v1/status-pages/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
      })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: () => {}, // shown inline by the caller
    onSuccess: (_d, { id }) => {
      qc.removeQueries({ queryKey: ['status-pages', 'detail', id] })
      // Announcements that listed the page now have a `page-missing` problem (and a shorter `page_labels`).
      return Promise.all([refreshStatusPageViews(qc), refreshAnnouncementViews(qc)])
    },
  })
}

export { isNotFound }
