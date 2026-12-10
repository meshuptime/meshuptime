import type { components } from '@/api/schema'
import { Stat } from '@/components/stat'
import { ImpactBadge } from './badges'
import { INCIDENT_IMPACTS } from './tones'

/** The API's incident summary, shown as given: open total by impact and by kind, and maintenance windows by phase. */
export function IncidentSummaryCounts({ summary: s, hideTotal = false, stale = false }: {
  summary: components['schemas']['IncidentSummaryResponse']
  hideTotal?: boolean
  stale?: boolean
}) {
  return (
    <div className="space-y-4">
      <div className="grid grid-cols-3 gap-4 sm:grid-cols-5">
        {!hideTotal && <Stat label="Open" value={s.open.total} id="incidents-open" />}
        {INCIDENT_IMPACTS.map((i) => (
          <Stat key={i} label={<ImpactBadge impact={i} muted={stale || s.open.by_impact[i] === 0} />} value={s.open.by_impact[i]} id={`impact-${i}`} />
        ))}
        <Stat label="No impact" value={s.open.by_impact.none} id="impact-none" />
      </div>
      <div className="grid grid-cols-3 gap-4">
        <Stat label="Automatic" value={s.open.by_kind.auto} id="kind-auto" />
        <Stat label="Manual" value={s.open.by_kind.manual} id="kind-manual" />
        <Stat label="Maintenance windows" value={s.open.by_kind.maintenance} id="kind-maintenance" />
      </div>
      <div className="grid grid-cols-2 gap-4">
        <Stat label="Maintenance scheduled" value={s.maintenance.scheduled} id="maintenance-scheduled" />
        <Stat label="Maintenance in progress" value={s.maintenance.in_progress} id="maintenance-in-progress" />
      </div>
    </div>
  )
}
