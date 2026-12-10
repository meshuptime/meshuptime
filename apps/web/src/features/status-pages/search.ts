import type { components } from '@/api/schema'

export type StatusPageSort = components['schemas']['StatusPageSortDto']
export type Overall = components['schemas']['OverallStateDto']
export type SortOrder = components['schemas']['SortOrderDto']

export interface StatusPageSearch {
  public?: boolean
  conflicted?: boolean
  overall?: Overall
  /** 1-100 characters, trimmed. */
  q?: string
  sort?: StatusPageSort
  order?: SortOrder
}

export const SORTS: StatusPageSort[] = ['slug', 'title', 'updated']
/** A `Record` over the API's enum: a state the backend adds is a compile error here until the filter lists it. */
const OVERALL: Record<Overall, true> = { operational: true, degraded: true, partial_outage: true, major_outage: true, maintenance: true, unknown: true }
export const OVERALLS = Object.keys(OVERALL) as Overall[]
export const ORDERS: SortOrder[] = ['asc', 'desc']

/** The router parses `true` into a boolean; a hand-typed `?public=true` may also arrive as text. */
const bool = (v: unknown): boolean | undefined => (v === true || v === 'true' ? true : v === false || v === 'false' ? false : undefined)

/** Search params are untrusted URL input: anything unrecognised is dropped. */
export function validateStatusPageSearch(s: Record<string, unknown>): StatusPageSearch {
  const pub = bool(s.public)
  const conflicted = bool(s.conflicted)
  const overall = OVERALLS.find((x) => x === s.overall)
  const q = typeof s.q === 'string' ? s.q.trim() : ''
  const sort = SORTS.find((x) => x === s.sort)
  const order = ORDERS.find((x) => x === s.order)
  return {
    ...(pub !== undefined && { public: pub }),
    ...(conflicted !== undefined && { conflicted }),
    ...(overall && { overall }),
    ...(q.length >= 1 && q.length <= 100 && { q }),
    ...(sort && { sort }),
    ...(order && { order }),
  }
}
