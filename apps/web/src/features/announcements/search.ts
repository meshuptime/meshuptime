import type { components } from '@/api/schema'

export type AnnouncementState = components['schemas']['AnnouncementStateDto']
export type AnnouncementOrder = components['schemas']['AnnouncementOrderDto']

export interface AnnouncementSearch {
  /** In the API's order, distinct. */
  state?: AnnouncementState[]
  page?: string
  order?: AnnouncementOrder
}

export const STATES: readonly AnnouncementState[] = ['draft', 'scheduled', 'active', 'expired']
export const ORDERS: readonly AnnouncementOrder[] = ['newest', 'oldest']

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

/** A list in the URL arrives as an array (`["draft","active"]`), a single word, or a hand-typed `a,b`. */
function words(v: unknown): string[] {
  if (Array.isArray(v)) return v.filter((x): x is string => typeof x === 'string')
  if (typeof v === 'string') return v.split(',').map((x) => x.trim())
  return []
}

/** Search params are untrusted URL input: anything unrecognised is dropped. */
export function validateAnnouncementSearch(s: Record<string, unknown>): AnnouncementSearch {
  const picked = words(s.state)
  const state = STATES.filter((x) => picked.includes(x))
  const page = typeof s.page === 'string' && UUID.test(s.page) ? s.page : undefined
  const order = ORDERS.find((x) => x === s.order)
  return {
    ...(state.length > 0 && { state: [...state] }),
    ...(page && { page }),
    ...(order && { order }),
  }
}
