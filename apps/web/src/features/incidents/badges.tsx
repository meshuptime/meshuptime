import { Badge } from '@/components/ui/badge'
import { cn } from '@/lib/utils'
import { TONE_CLASSES as TONE } from '@/lib/tone-classes'
import { impactTone, lifecycleTone, phaseTone, type Impact, type Lifecycle, type Phase, type Progress } from './tones'

export function LifecycleBadge({ lifecycle }: { lifecycle: Lifecycle }) {
  return (
    <Badge variant="secondary" className={cn('border-0', TONE[lifecycleTone(lifecycle)])}>
      {lifecycle}
    </Badge>
  )
}

export function ImpactBadge({ impact, count, muted = false }: { impact: Impact | null | undefined; count?: number; muted?: boolean }) {
  if (!impact) return <span className="text-muted-foreground">—</span>
  return (
    <Badge variant="secondary" className={cn('border-0 tabular-nums', TONE[muted ? 'muted' : impactTone(impact)], !muted && impact === 'critical' && 'font-bold')}>
      {count === undefined ? impact : `${count.toLocaleString()} ${impact}`}
    </Badge>
  )
}

export function PhaseBadge({ phase }: { phase: Phase | null | undefined }) {
  if (!phase) return <span className="text-muted-foreground">—</span>
  return (
    <Badge variant="secondary" className={cn('border-0', TONE[phaseTone(phase)])}>
      {phase === 'in_progress' ? 'In progress' : phase}
    </Badge>
  )
}

export function ProgressBadge({ progress }: { progress: Progress | null | undefined }) {
  if (!progress) return <span className="text-muted-foreground">—</span>
  return <Badge variant="outline">{progress}</Badge>
}
