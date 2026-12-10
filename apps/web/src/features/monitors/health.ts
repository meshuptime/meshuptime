import type { components } from '@/api/schema'
import type { Tone } from '@/lib/format'

export type MonitorHealth = components['schemas']['MonitorHealthResponse']

/** The six states the API documents; anything else renders muted. */
export const HEALTH_STATES = ['operational', 'degraded', 'down', 'unknown', 'maintenance', 'paused'] as const

export function healthTone(state: string): Tone {
  switch (state) {
    case 'operational':
      return 'ok'
    case 'degraded':
      return 'warn'
    case 'down':
      return 'down'
    default:
      return 'muted'
  }
}

/** `awaiting_first_ping` -> "awaiting first ping". */
export function reasonLabel(reason: string): string {
  return reason.replaceAll('_', ' ')
}
