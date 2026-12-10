import { Badge } from '@/components/ui/badge'
import { formatRelative } from '@/lib/format'
import { TONE_CLASSES } from '@/lib/tone-classes'
import { cn } from '@/lib/utils'
import { healthTone, reasonLabel, type MonitorHealth } from './health'

/**
 * Shown whenever the health query is in error; the poll retries on its own. With earlier data (`updatedAt`, ms)
 * the stale badges stay and the notice says how old they are.
 */
export function HealthFetchNotice({ failed, updatedAt }: { failed: boolean; updatedAt?: number }) {
  if (!failed) return null
  return (
    <p role="status" className="text-muted-foreground text-xs">
      {updatedAt
        ? `Couldn't refresh health (updated ${formatRelative(new Date(updatedAt).toISOString())}), retrying`
        : "Couldn't load health — retrying"}
    </p>
  )
}

/** The state, plus the reason as visible text when the state is `unknown`. */
export function HealthBadge({ health, showMissingLabel = false }: { health: MonitorHealth | undefined; showMissingLabel?: boolean }) {
  if (!health) {
    if (showMissingLabel) return <span data-testid="health-none" className="text-xs text-muted-foreground">Not reported</span>
    return (
      <span data-testid="health-none" role="img" aria-label="No health data" className="text-muted-foreground">
        —
      </span>
    )
  }
  return (
    <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
      <Badge variant="secondary" className={cn('border-0 capitalize', TONE_CLASSES[healthTone(health.state)])}>
        {health.state}
      </Badge>
      {health.state === 'unknown' && health.reason && (
        <span className="text-muted-foreground text-xs wrap-anywhere">{reasonLabel(health.reason)}</span>
      )}
    </span>
  )
}
