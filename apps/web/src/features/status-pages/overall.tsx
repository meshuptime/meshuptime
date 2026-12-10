import { createContext, useContext, useEffect, useState, type ReactNode } from 'react'
import type { components } from '@/api/schema'
import { LocalTime } from '@/components/local-time'
import { Badge } from '@/components/ui/badge'
import { Window } from '@/features/announcements/announcements-page'
import type { Tone } from '@/lib/format'
import { TONE_CLASSES } from '@/lib/tone-classes'
import { cn } from '@/lib/utils'
import { livePollingMaxMs, type PublicSummary, type StatusPage, type StatusPageLive } from './queries'

type Overall = components['schemas']['OverallStateDto']
type ComponentState = components['schemas']['ComponentStateDto']

/** The API's state, not ours: the tone only picks a colour, and the words are the API's own value. */
function overallTone(o: Overall | ComponentState): Tone {
  switch (o) {
    case 'operational':
      return 'ok'
    case 'degraded':
      return 'warn'
    case 'partial_outage':
    case 'major_outage':
    case 'outage':
      return 'down'
    case 'maintenance':
    case 'unknown':
      return 'muted'
  }
}

const words = (s: string) => s.replaceAll('_', ' ')

export function OverallBadge({ state, testId, muted = false }: { state: Overall | ComponentState; testId?: string; muted?: boolean }) {
  return (
    <Badge variant="secondary" className={cn('border-0', TONE_CLASSES[muted ? 'muted' : overallTone(state)])} data-testid={testId}>
      {words(state)}
    </Badge>
  )
}

const Stalled = createContext(false)

/**
 * `signature` names the null episode (null when nothing is null; a write changes it, for it changes the ETag). Past the
 * polling bound without it changing, the board may be stalled, so null stops claiming progress.
 */
export function StalledProvider({ signature, children }: { signature: string | null; children: ReactNode }) {
  const [stalledFor, setStalledFor] = useState<string | null>(null)
  useEffect(() => {
    if (signature === null) return
    const t = setTimeout(() => setStalledFor(signature), livePollingMaxMs())
    return () => clearTimeout(t)
  }, [signature])
  return <Stalled.Provider value={signature !== null && stalledFor === signature}>{children}</Stalled.Provider>
}

/** A page's `live` is null until the board has computed the page's current version. */
export function NotComputed() {
  const stalled = useContext(Stalled)
  return (
    <span className="text-muted-foreground" title="The board hasn't computed this version yet">
      {stalled ? 'Not computed yet' : 'Computing…'}
    </span>
  )
}

export const LiveOverall = ({ live }: { live: StatusPageLive | null }) =>
  live ? <OverallBadge state={live.overall} /> : <NotComputed />

const COMPONENT_STATES: ComponentState[] = ['operational', 'degraded', 'outage', 'maintenance', 'unknown']

function Figure({ label, value, id }: { label: string; value: number; id: string }) {
  return (
    <div>
      <div className="text-muted-foreground text-xs">{label}</div>
      <div className="text-lg font-semibold tabular-nums" data-testid={id}>
        {value}
      </div>
    </div>
  )
}

/** The board's counts for a page, as the API gives them. */
export function LiveDetails({ live }: { live: StatusPageLive | null }) {
  if (!live) {
    return (
      <p className="text-sm">
        <NotComputed /> (the board computes a version within a second or two of a write).
      </p>
    )
  }
  return (
    <div className="space-y-3">
      <div className="flex items-center gap-2 text-sm">
        <span className="text-muted-foreground">Overall</span>
        <OverallBadge state={live.overall} />
      </div>
      <div className="grid grid-cols-3 gap-4 sm:grid-cols-5">
        {COMPONENT_STATES.map((s) => (
          <Figure key={s} label={`Components ${s}`} value={live.components[s]} id={`live-components-${s}`} />
        ))}
      </div>
      <div className="grid grid-cols-2 gap-4 sm:grid-cols-4">
        <Figure label="Active incidents" value={live.active_incidents} id="live-incidents" />
        <Figure label="Active maintenance" value={live.active_maintenance} id="live-maintenance-active" />
        <Figure label="Upcoming maintenance" value={live.upcoming_maintenance} id="live-maintenance-upcoming" />
        <Figure label="Active announcements" value={live.active_announcements} id="live-announcements" />
      </div>
    </div>
  )
}

type Update = PublicSummary['incidents']['active'][number]['updates'][number]

function Updates({ updates }: { updates: Update[] }) {
  if (updates.length === 0) return null
  return (
    <ul className="text-muted-foreground mt-1 space-y-1 border-l pl-3 text-xs">
      {updates.map((u, i) => (
        <li key={i}>
          <Badge variant="outline">{u.status}</Badge> <LocalTime iso={u.at} />
          {u.message && <p className="whitespace-pre-wrap">{u.message}</p>}
        </li>
      ))}
    </ul>
  )
}

const affects = (c: string[]) =>
  c.length === 0 ? null : <p className="text-muted-foreground text-xs">{`Affects: ${c.join(', ')}`}</p>

function Heading({ children }: { children: string }) {
  return <h4 className="mb-1 text-sm font-medium">{children}</h4>
}

/** A page's problems, as the API gives them. */
export function ProblemList({ problems }: { problems: StatusPage['problems'] }) {
  return (
    <ul className="list-disc pl-5">
      {problems.map((p) => (
        <li key={`${p.code}:${p.path}`}>
          <Badge variant="outline">{p.code}</Badge> <span className="font-mono text-xs">{p.path}</span>
          <div>{p.message}</div>
        </li>
      ))}
    </ul>
  )
}

/** A read-only view of the public summary, in the API's words. Operator text is rendered as text. */
export function PublicSummaryView({ summary: s }: { summary: PublicSummary }) {
  const { incidents, maintenance } = s
  return (
    <div className="space-y-4 text-sm">
      <div>
        <h4 className="font-medium">{s.page.title}</h4>
        {s.page.description && <p className="whitespace-pre-wrap">{s.page.description}</p>}
        {s.page.home_url && <p className="font-mono text-xs break-all">{s.page.home_url}</p>}
        <p className="text-muted-foreground text-xs">
          Uptime days: <span data-testid="preview-uptime-days">{s.page.uptime_days}</span>
        </p>
      </div>
      <div className="flex items-center gap-2">
        <span className="text-muted-foreground">Overall</span>
        <OverallBadge state={s.overall} testId="preview-overall" />
      </div>
      {s.sections.map((sec, i) => (
        <div key={i}>
          <div className="mb-1 flex items-center gap-2">
            <h4 className="font-medium">{sec.name}</h4>
            <OverallBadge state={sec.state} />
          </div>
          <ul className="divide-y rounded-lg border">
            {sec.components.map((c) => (
              <li key={c.id} className="flex items-center justify-between gap-3 px-3 py-2">
                <span>{c.name}</span>
                <span className="flex items-center gap-2">
                  {c.uptime?.percent != null && <span className="text-muted-foreground text-xs">{`${c.uptime.percent}%`}</span>}
                  <OverallBadge state={c.state} />
                </span>
              </li>
            ))}
          </ul>
        </div>
      ))}
      {incidents.active.length > 0 && (
        <div>
          <Heading>Active incidents</Heading>
          <ul className="space-y-2">
            {incidents.active.map((i) => (
              <li key={i.id} className="rounded-lg border p-2">
                <span className="font-medium">{i.title}</span> <Badge variant="outline">{i.status}</Badge>{' '}
                {i.impact && <Badge variant="outline">{i.impact}</Badge>}
                <div className="text-muted-foreground text-xs">
                  Started <span data-testid="incident-started"><LocalTime iso={i.started_at} /></span>
                </div>
                {affects(i.components)}
                <Updates updates={i.updates} />
              </li>
            ))}
          </ul>
        </div>
      )}
      {incidents.recent.length > 0 && (
        <div>
          <Heading>Recently resolved</Heading>
          <ul className="space-y-1">
            {incidents.recent.map((i) => (
              <li key={i.id}>
                {i.title}{' '}
                <span className="text-muted-foreground text-xs">
                  resolved <LocalTime iso={i.resolved_at} />
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}
      {(['active', 'upcoming'] as const).map(
        (k) =>
          maintenance[k].length > 0 && (
            <div key={k}>
              <Heading>{k === 'active' ? 'Maintenance in progress' : 'Upcoming maintenance'}</Heading>
              <ul className="space-y-2">
                {maintenance[k].map((m) => (
                  <li key={m.id} className="rounded-lg border p-2">
                    <span className="font-medium">{m.title}</span> <Badge variant="outline">{words(m.phase)}</Badge>
                    <div className="text-muted-foreground text-xs">
                      <LocalTime iso={m.starts_at} /> to <LocalTime iso={m.ends_at} />
                    </div>
                    {affects(m.components)}
                    <Updates updates={m.updates} />
                  </li>
                ))}
              </ul>
            </div>
          ),
      )}
      {s.announcements.length > 0 && (
        <div>
          <Heading>Announcements</Heading>
          <ul className="space-y-2">
            {s.announcements.map((a) => (
              <li key={a.id} className="rounded-lg border p-2">
                <span className="font-medium">{a.title}</span> <Badge variant="outline">{a.severity}</Badge>
                <div className="text-muted-foreground text-xs" data-testid="announcement-window">
                  <Window a={a} />
                </div>
                <p className="whitespace-pre-wrap">{a.body}</p>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  )
}
