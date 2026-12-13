import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import type { components } from '@/api/schema'
import { LocalTime } from '@/components/local-time'
import { ImpactBadge } from './badges'
import { monitorLabel, monitorNamesQuery, type IncidentEvent } from './queries'

type EventKind = components['schemas']['EventKindDto']

const TITLES: Record<EventKind, string> = {
  detected: 'Detected',
  confirmed: 'Confirmed',
  opened: 'Opened',
  update: 'Update',
  acknowledged: 'Acknowledged',
  resolved: 'Resolved',
  reopened: 'Reopened',
  merged: 'Merged',
  scheduled: 'Maintenance scheduled',
  cancelled: 'Cancelled',
}

function Message({ text }: { text: string | null | undefined }) {
  return text ? <p className="text-sm break-words whitespace-pre-wrap">{text}</p> : null
}

function Details({ e }: { e: IncidentEvent }) {
  const { data: names } = useQuery(monitorNamesQuery())
  const monitors = e.monitors?.length ? (
    <p className="text-muted-foreground text-xs">Monitors: {e.monitors.map((m) => monitorLabel(names, m)).join(', ')}</p>
  ) : null
  switch (e.kind) {
    case 'detected':
      return (
        <p className="text-muted-foreground text-sm">
          {e.state ? `Owner saw ${e.state}` : 'Detected'}
          {e.reason ? ` (${e.reason})` : ''}
        </p>
      )
    case 'confirmed':
      return null
    case 'opened':
      return (
        <>
          {e.title && <p className="text-sm font-medium">{e.title}</p>}
          <Message text={e.message} />
          {monitors}
        </>
      )
    case 'update':
      return (
        <>
          <Message text={e.message} />
          {e.progress && <p className="text-muted-foreground text-xs">Progress: {e.progress}</p>}
          {monitors}
        </>
      )
    case 'acknowledged':
      return null
    case 'resolved':
      return (
        <>
          <Message text={e.message} />
          {e.by === 'auto' && <p className="text-muted-foreground text-xs">Resolved automatically</p>}
        </>
      )
    case 'reopened':
      return <Message text={e.message} />
    case 'merged':
      return e.into ? (
        <Link to="/incidents/$id" params={{ id: e.into }} className="text-sm underline">
          Merged into the surviving incident
        </Link>
      ) : null
    case 'scheduled':
      return (
        <>
          {e.title && <p className="text-sm font-medium">{e.title}</p>}
          <p className="text-muted-foreground text-xs">
            <LocalTime iso={e.starts_at} /> to <LocalTime iso={e.ends_at} />
          </p>
          <Message text={e.message} />
          {monitors}
        </>
      )
    case 'cancelled':
      return null
  }
}

/** The incident's events, oldest first as the API returns them. */
export function Timeline({ events }: { events: IncidentEvent[] }) {
  if (events.length === 0) return <p className="text-muted-foreground text-sm">No events yet.</p>
  return (
    <ol className="space-y-4 border-l pl-4 wrap-anywhere">
      {events.map((e) => (
        <li key={e.id} className="space-y-1">
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <span className="font-medium">{TITLES[e.kind] ?? e.kind}</span>
            {(e.kind === 'opened' || e.kind === 'update') && e.impact && <ImpactBadge impact={e.impact} />}
            <span className="text-muted-foreground text-xs">
              by <span className="font-mono">{e.author_principal}</span> · <LocalTime iso={e.at} />
            </span>
          </div>
          <Details e={e} />
        </li>
      ))}
    </ol>
  )
}
