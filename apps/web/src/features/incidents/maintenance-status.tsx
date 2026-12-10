import { LocalTime } from '@/components/local-time'
import { PhaseBadge } from '@/features/incidents/badges'
import type { IncidentResponse } from '@/features/incidents/queries'

/** A maintenance window's phase and its window, as the API returns them. */
export function MaintenanceStatus({ i }: { i: IncidentResponse }) {
  return (
    <>
      <PhaseBadge phase={i.phase} />
      {i.window && (
        <span className="text-muted-foreground text-xs">
          <LocalTime iso={i.window.starts_at} /> to <LocalTime iso={i.window.ends_at} />
        </span>
      )}
    </>
  )
}
