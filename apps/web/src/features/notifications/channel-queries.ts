import { infiniteQueryOptions, queryOptions, useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'
import type { components } from '@/api/schema'
import { ApiError, toApiError } from '@/api/errors'
import { isNotFound, NOT_FOUND_RETRIES, NOT_FOUND_RETRY_MS } from '@/features/incidents/queries'

export type Channel = components['schemas']['ChannelResponse']
export type ChannelWrite = components['schemas']['ChannelWrite']
export type ChannelTarget = components['schemas']['ChannelTargetDto']
export type ChannelEvent = components['schemas']['ChannelEventDto']

export const PAGE_SIZE = 50

/** Channels refetch on window focus (the client default); there is no polling. */
export const channelsQuery = () =>
  infiniteQueryOptions({
    queryKey: ['channels', 'list'],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) =>
      unwrap(api.GET('/api/v1/notification-channels', { params: { query: { limit: PAGE_SIZE, cursor: pageParam } } })),
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })

/** A fresh channel may 404 on another node until it replicates: retry the detail a few times. */
export const channelQuery = (id: string) =>
  queryOptions({
    queryKey: ['channels', 'detail', id],
    retry: (count, e) => isNotFound(e) && count < NOT_FOUND_RETRIES,
    retryDelay: NOT_FOUND_RETRY_MS,
    queryFn: () => unwrap(api.GET('/api/v1/notification-channels/{id}', { params: { path: { id } } })),
  })

/** 412: the channel changed on another node since the ETag we hold. */
export const isStale = (e: unknown): boolean =>
  e instanceof ApiError && (e.status === 412 || e.code === 'precondition-failed')

/** The list and the name map the log filters and rows resolve ids through. */
const refreshChannelLists = (qc: QueryClient) =>
  Promise.all([
    qc.invalidateQueries({ queryKey: ['channels', 'list'] }),
    qc.invalidateQueries({ queryKey: ['channels', 'names'] }),
  ])

export function useCreateChannel() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async (body: ChannelWrite) => {
      const { data, error, response } = await api.POST('/api/v1/notification-channels', { body })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the form
    onSuccess: (d) => {
      qc.setQueryData(channelQuery(d.id).queryKey, d)
      return refreshChannelLists(qc)
    },
  })
}

/** PUT with `If-Match: <etag>`: a stale write fails with 412 and is never retried or overwritten. */
export function useSaveChannel() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag, body }: { id: string; etag: string; body: ChannelWrite }) => {
      const { data, error, response } = await api.PUT('/api/v1/notification-channels/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
        body,
      })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the caller
    onSuccess: (d) => {
      qc.setQueryData(channelQuery(d.id).queryKey, d)
      return refreshChannelLists(qc)
    },
  })
}

export function useDeleteChannel() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ id, etag }: { id: string; etag: string }) => {
      const { error, response } = await api.DELETE('/api/v1/notification-channels/{id}', {
        params: { path: { id }, header: { 'If-Match': etag } },
      })
      if (!response.ok) throw toApiError(response, error)
    },
    onError: () => {}, // shown inline by the caller
    onSuccess: (_d, { id }) => {
      qc.removeQueries({ queryKey: ['channels', 'detail', id] })
      return refreshChannelLists(qc)
    },
  })
}

export function useTestChannel() {
  return useMutation({
    mutationFn: async (id: string) => {
      const { data, error, response } = await api.POST('/api/v1/notification-channels/{id}/test', {
        params: { path: { id } },
      })
      if (!response.ok || !data) throw toApiError(response, error)
      return data
    },
    onError: () => {}, // shown inline by the caller
  })
}

/** A `Record` over the API's enum: a value the backend adds is a compile error here until the form lists it. */
const EVENT_SET: Record<ChannelEvent, true> = { opened: true, resolved: true, reopened: true, acknowledged: true, updated: true, maintenance: true, announcement: true }
export const EVENTS = Object.keys(EVENT_SET) as ChannelEvent[]
/** What the server uses when `events` is omitted. */
export const DEFAULT_EVENTS: ChannelEvent[] = ['opened', 'resolved', 'reopened', 'maintenance']

/** Every secret name a channel's target refers to. */
export function targetRefs(t: ChannelTarget): string[] {
  switch (t.type) {
    case 'webhook':
      return t.secret_ref ? [t.secret_ref] : []
    case 'slack':
    case 'discord':
      return [t.url_ref]
    case 'email':
      return []
  }
}

/** Short text for a list cell: the webhook host, the recipient count, or the secret names. */
export function targetSummary(t: ChannelTarget): string {
  switch (t.type) {
    case 'webhook': {
      let host = t.url
      try {
        host = new URL(t.url).host
      } catch {
        /* show the raw text */
      }
      return t.secret_ref ? `${host} (signed with ${t.secret_ref})` : host
    }
    case 'slack':
    case 'discord':
      return `webhook URL named ${t.url_ref}`
    case 'email':
      return `${t.to.length} recipient${t.to.length === 1 ? '' : 's'}`
  }
}

/** Why nothing can deliver this channel, in the operator's terms; null when some node can. */
export function undeliverableReason(c: Channel): string | null {
  if (c.deliverable_by.length > 0) return null
  const refs = targetRefs(c.target)
  if (refs.length > 0) {
    return `No node can deliver this channel yet: set the secret named ${refs.join(' and ')} on the nodes that should deliver it.`
  }
  if (c.target.type === 'email') {
    return 'No node can deliver this channel yet: no node has SMTP configured. Configure SMTP on the nodes that should send email.'
  }
  return 'No node can deliver this channel right now. Check that the nodes that should deliver it are online.'
}

export const monitorsText = (c: Channel): string =>
  c.monitors === 'all' ? 'All monitors' : `${c.monitors.length} monitor${c.monitors.length === 1 ? '' : 's'}`

/** Splits a recipients box on newlines, commas, semicolons and spaces. */
export const parseRecipients = (text: string): string[] => text.split(/[\s,;]+/).filter(Boolean)
