import { CHECK_TYPES, type CheckType } from './schema'

export interface MonitorSearch {
  type?: CheckType
  enabled?: boolean
}

/** Search params are untrusted URL input: anything unrecognised is dropped. */
export function validateMonitorSearch(s: Record<string, unknown>): MonitorSearch {
  const type = CHECK_TYPES.find((t) => t === s.type)
  const enabled = s.enabled === true || s.enabled === 'true' ? true : s.enabled === false || s.enabled === 'false' ? false : undefined
  return { ...(type && { type }), ...(enabled !== undefined && { enabled }) }
}
