import type { components } from '@/api/schema'
import type { Tone } from '@/lib/format'

export type Lifecycle = components['schemas']['LifecycleDto']
export type Impact = components['schemas']['ImpactDto']
export type Progress = components['schemas']['ProgressDto']
export type IncidentKind = components['schemas']['IncidentKindDto']
export const INCIDENT_IMPACTS = ['critical', 'major', 'minor'] as const satisfies readonly Impact[]

export function lifecycleTone(l: Lifecycle): Tone {
  switch (l) {
    case 'provisional':
      return 'warn'
    case 'open':
      return 'down'
    case 'resolved':
      return 'ok'
    case 'merged':
      return 'muted'
  }
}

export type Phase = components['schemas']['PhaseDto']

export function phaseTone(p: Phase): Tone {
  switch (p) {
    case 'scheduled':
      return 'muted'
    case 'in_progress':
      return 'warn'
    case 'completed':
      return 'ok'
    case 'cancelled':
      return 'muted'
  }
}

export function impactTone(i: Impact): Tone {
  return i === 'minor' ? 'warn' : 'down'
}
