import { infiniteQueryOptions, queryOptions, useMutation, useQueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import { ApiError, toApiError } from '@/api/errors'
import type { components } from '@/api/schema'
import { isNotFound, NOT_FOUND_RETRIES, NOT_FOUND_RETRY_MS } from '@/features/incidents/queries'
import { isLimitReached, isStale } from '@/lib/conflicts'
import { collectAll } from '@/lib/paging'
import { pollInterval } from '@/live/status'
import { refreshAnnouncementViews } from './refresh'
import type { AnnouncementSearch } from './search'

export type Announcement = components['schemas']['AnnouncementResponse']
export type AnnouncementWrite = components['schemas']['AnnouncementWrite']
export type AnnouncementSummary = components['schemas']['AnnouncementsSummaryResponse']

export const PAGE_SIZE = 50
/** The status page detail shows only the newest few. */
export const ON_PAGE_LIMIT = 5

export { refreshAnnouncementViews }

/** A cursor works only with the order it came from, so the order is in the key: changing it starts again. */
export const announcementsQuery = (f: AnnouncementSearch) =>
  infiniteQueryOptions({
    queryKey: ['announcements', 'list', f.order ?? null, f.state?.join(',') ?? null, f.page ?? null],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(
        api.GET('/api/v1/announcements', {
          params: {
            query: { limit: PAGE_SIZE, cursor: pageParam, order: f.order, state: f.state?.join(','), page: f.page },
          },
        }),
      ),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

/** The counts the API computed, over what a page shows when a page filter is set. */
export const announcementsSummaryQuery = (page?: string) =>
  queryOptions({
    queryKey: ['announcements', 'summary', page ?? null],
    refetchInterval: pollInterval('announcements'),
    queryFn: () => unwrap(api.GET('/api/v1/announcements/summary', { params: { query: { page } } })),
  })

/** A fresh announcement may 404 on another node until it replicates: retry the detail a few times. */
export const announcementQuery = (id: string) =>
  queryOptions({
    queryKey: ['announcements', 'detail', id],
    retry: (count, e) => isNotFound(e) && count < NOT_FOUND_RETRIES,
    retryDelay: NOT_FOUND_RETRY_MS,
    queryFn: () => unwrap(api.GET('/api/v1/announcements/{id}', { params: { path: { id } } })),
  })

/** The newest few announcements scoped to a status page (`page=` also matches `all`): drafts and expired ones are included. */
export const announcementsOnPageQuery = (pageId: string) =>
  queryOptions({
    queryKey: ['announcements', 'on-page', pageId],
    queryFn: () =>
      unwrap(api.GET('/api/v1/announcements', { params: { query: { page: pageId, order: 'newest', limit: ON_PAGE_LIMIT } } })),
  })

/**
 * Every status page, for the page picker and the page filter. Under the `status-pages` prefix, so anything that changes
 * a page refreshes it. Needs `status_pages:read`: callers enable it only for sessions that hold it.
 */
export const pageChoicesQuery = (enabled: boolean) =>
  queryOptions({
    queryKey: ['status-pages', 'choices'],
    enabled,
    retry: false,
    staleTime: 30_000,
    queryFn: async () => {
      const { items } = await collectAll((cursor) =>
        unwrap(api.GET('/api/v1/status-pages', { params: { query: { limit: 200, cursor } } })),
      )
      return items.map((p) => ({ id: p.id, slug: p.slug, title: p.title }))
    },
  })

export { isLimitReached, isStale }
export const isNotLive = (e: unknown): e is ApiError => e instanceof ApiError && e.status === 409 && e.code === 'announcement-not-live'

export function useCreateAnnouncement() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (body: AnnouncementWrite) => {
      const { data, error, response } = await api.POST('/api/v1/announcements', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: (e) => {
      // At the cap the summary's numbers are what changed under us.
      if (isLimitReached(e)) return refreshAnnouncementViews(qc)
    },
    onSuccess: (d) => {
      qc.setQueryData(announcementQuery(d.id).queryKey, d)
      return refreshAnnouncementViews(qc)
    },
  })
}

/** PUT with `If-Match: <etag>`: a stale write fails with 412 and is never retried or overwritten. */
export function useSaveAnnouncement() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag, body }: { id: string; etag: string; body: AnnouncementWrite }) => {
      const { data, error, response } = await api.PUT('/api/v1/announcements/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
        body,
      })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the form
    onSuccess: (d) => {
      qc.setQueryData(announcementQuery(d.id).queryKey, d)
      return refreshAnnouncementViews(qc)
    },
  })
}

/**
 * "End it now", whatever the version: no If-Match (the server retries lost races) and no client clock (the server sets
 * the end to its own now). 409 `announcement-not-live` means it was no longer scheduled or active: refresh and say so.
 */
export function useExpireAnnouncement() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (id: string) => {
      const { data, error, response } = await api.POST('/api/v1/announcements/{id}/expire', { params: { path: { id } } })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: (e) => {
      if (isNotLive(e)) return refreshAnnouncementViews(qc)
    },
    onSuccess: (d) => {
      qc.setQueryData(announcementQuery(d.id).queryKey, d)
      return refreshAnnouncementViews(qc)
    },
  })
}

export function useDeleteAnnouncement() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag }: { id: string; etag: string }) => {
      const { error, response } = await api.DELETE('/api/v1/announcements/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
      })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: () => {}, // shown inline by the caller
    onSuccess: (_d, { id }) => {
      qc.removeQueries({ queryKey: ['announcements', 'detail', id] })
      return refreshAnnouncementViews(qc)
    },
  })
}

export { isNotFound }
