import { Badge } from '@/components/ui/badge'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { TONE_CLASSES } from '@/lib/tone-classes'
import { cn } from '@/lib/utils'
import { useLiveStatus, type LiveStatus, type LiveTopic } from './status'

const TOPIC_LABEL: Record<LiveTopic, string> = {
  health: 'monitor health',
  incidents: 'incidents',
  mesh: 'mesh membership',
  status_pages: 'status pages',
  announcements: 'announcements',
}

const list = (items: string[]) =>
  items.length < 2 ? (items[0] ?? '') : `${items.slice(0, -1).join(', ')} and ${items.at(-1)}`

// Short on purpose: the full per-view list is in the docs' "Live updates" section.
const POLLING =
  'Live views refresh every 10 s instead; lists and settings refresh when you act or come back to the tab.'

const STOPPED: Record<Extract<LiveStatus, { state: 'stopped' }>['reason'], string> = {
  revoked: 'this session can no longer receive live updates',
  forbidden: 'this session can no longer receive live updates',
  unauthenticated: 'the session has ended',
  rejected: 'the node refused the live event stream request',
}

const RETRYING: Record<Extract<LiveStatus, { state: 'retrying' }>['reason'], string> = {
  ended: 'the live event stream ended and is reconnecting',
  failed: 'the live event stream is unavailable; it is retried with backoff',
  busy: 'the node holds as many live streams as it allows; this tab retries later',
}

/** What the top-bar badge says when hovered or focused: what is live, or why it is not. */
function explainLive(s: LiveStatus): string {
  switch (s.state) {
    case 'live':
      return `Live: changes to ${list(s.topics.map((t) => TOPIC_LABEL[t]))} arrive as they happen (and re-check every minute). The Mesh page, probe details, system health and the notification log still refresh every 10 s.`
    case 'connecting':
      return `Polling while the live event stream connects. ${POLLING}`
    case 'retrying':
      return `Polling: ${RETRYING[s.reason]}. ${POLLING}`
    case 'paused':
      return `Polling: the tab was in the background, so its live event stream was closed; it reconnects now. ${POLLING}`
    case 'stopped':
      return `Polling: ${STOPPED[s.reason]}. ${POLLING}`
    case 'off':
      return `Polling: this account can read none of the live-update topics. ${POLLING}`
  }
}

/** "Live" only while the event stream is open; "Polling" otherwise. */
export function LiveIndicator() {
  const status = useLiveStatus()
  const live = status.state === 'live'
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Badge
          variant="secondary"
          tabIndex={0}
          data-live={live}
          className={cn('cursor-default border-0', live ? TONE_CLASSES.ok : TONE_CLASSES.muted)}
        >
          <span aria-hidden className={cn('size-1.5 rounded-full', live ? 'bg-emerald-500' : 'bg-muted-foreground/60')} />
          {live ? 'Live' : 'Polling'}
        </Badge>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs">{explainLive(status)}</TooltipContent>
    </Tooltip>
  )
}
