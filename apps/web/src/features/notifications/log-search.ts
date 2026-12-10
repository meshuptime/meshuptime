import { isUuid } from '@/lib/validation'
import type { NotificationState, NotifyOn } from './log-queries'

export interface LogSearch {
  state?: NotificationState
  channel?: string
  on?: NotifyOn
  announcement?: string
}

export const STATES: NotificationState[] = ['pending', 'delivered', 'failed', 'dead', 'suppressed']
/** A `Record` over the API's enum: a value the backend adds is a compile error here until the filter lists it. */
const ON: Record<NotifyOn, true> = { opened: true, resolved: true, reopened: true, acknowledged: true, updated: true, maintenance: true, announcement: true, test: true }
export const ON_EVENTS = Object.keys(ON) as NotifyOn[]

/** Search params are untrusted URL input: anything unrecognised is dropped. */
export function validateLogSearch(s: Record<string, unknown>): LogSearch {
  const state = STATES.find((x) => x === s.state)
  const channel = isUuid(s.channel) ? s.channel : undefined
  const on = ON_EVENTS.find((x) => x === s.on)
  const announcement = isUuid(s.announcement) ? s.announcement : undefined
  return { ...(state && { state }), ...(channel && { channel }), ...(on && { on }), ...(announcement && { announcement }) }
}
