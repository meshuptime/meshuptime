import { isUuid } from '@/lib/validation'
import type { IncidentKind } from './tones'
import type { IncidentState } from './queries'

export interface IncidentSearch {
  /** Absent means `open`. */
  state?: Exclude<IncidentState, 'open'>
  kind?: IncidentKind
  monitor?: string
}

export const KINDS: IncidentKind[] = ['auto', 'manual', 'maintenance']

/** Search params are untrusted URL input: anything unrecognised is dropped. */
export function validateIncidentSearch(s: Record<string, unknown>): IncidentSearch {
  const state = s.state === 'resolved' || s.state === 'all' ? s.state : undefined
  const kind = KINDS.find((k) => k === s.kind)
  const monitor = isUuid(s.monitor) ? s.monitor : undefined
  return { ...(state && { state }), ...(kind && { kind }), ...(monitor && { monitor }) }
}
