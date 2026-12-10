import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { getRouteApi, Link } from '@tanstack/react-router'
import { useMemo, useState } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { ApiError } from '@/api/errors'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { ConflictNotice } from '@/components/conflict-notice'
import { LocalTime } from '@/components/local-time'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import {
  canRetry,
  channelLabel,
  channelNamesQuery,
  isDueNow,
  logQuery,
  useRetryNotification,
  type Notification,
} from './log-queries'
import { ON_EVENTS, STATES, validateLogSearch } from './log-search'
import { NotificationStateBadge } from './state-badge'

const route = getRouteApi('/_app/notifications/')

const PREVIEW = 40

/** Short text is shown as is; longer text is clipped, with the full text one click away (no hover needed). */
function LastDetail({ text }: { text: string }) {
  if (text.length <= PREVIEW) return <span className="text-sm">{text}</span>
  return (
    <details className="max-w-xs text-sm">
      <summary className="cursor-pointer">
        <span>{`${text.slice(0, PREVIEW)}…`}</span> <span className="text-muted-foreground underline">Show full detail</span>
      </summary>
      <p className="mt-1 break-words whitespace-pre-wrap">{text}</p>
    </details>
  )
}

function NextAttempt({ n }: { n: Notification }) {
  if (n.state !== 'pending') return <span className="text-muted-foreground">—</span>
  if (isDueNow(n)) return <span>due now</span>
  return <LocalTime iso={n.next_attempt_at} />
}

export function LogPage() {
  // The leaf match is the parent's raw URL with the validator's output merged over it, so keys the validator omits
  // keep their junk values: re-validate so only known, valid params reach a request.
  const search = route.useSearch({ select: validateLogSearch })
  const navigate = route.useNavigate()
  const { data: session } = useQuery(sessionQuery)
  const channels = useQuery(channelNamesQuery())
  const query = useInfiniteQuery(
    logQuery({ state: search.state, channel: search.channel, on: search.on, announcement: search.announcement }),
  )
  const retry = useRetryNotification()
  const [retryError, setRetryError] = useState<unknown>(null)
  const canWrite = !!session && can(session, 'notifications:write')
  const names = channels.data
  const { mutate, isPending } = retry

  const columns = useMemo<CursorColumn<Notification>[]>(() => {
    const cols: CursorColumn<Notification>[] = [
      {
        id: 'created',
        header: 'Created',
        cell: ({ row }) => (
          <span className="text-sm whitespace-nowrap">
            <LocalTime iso={row.original.created_at} />
          </span>
        ),
      },
      {
        id: 'channel',
        header: 'Channel',
        cell: ({ row }) => (
          <Link
            to="/notifications/channels/$id"
            params={{ id: row.original.channel_id }}
            className="block max-w-48 truncate hover:underline"
          >
            {channelLabel(names, row.original.channel_id)}
          </Link>
        ),
      },
      { id: 'on', header: 'On', cell: ({ row }) => row.original.on },
      {
        id: 'state',
        header: 'State',
        cell: ({ row }) => <NotificationStateBadge state={row.original.state} />,
      },
      { id: 'attempts', header: 'Attempts', cell: ({ row }) => row.original.attempts },
      {
        id: 'next',
        header: 'Next attempt',
        cell: ({ row }) => (
          <span className="text-sm whitespace-nowrap">
            <NextAttempt n={row.original} />
          </span>
        ),
      },
      {
        id: 'detail',
        header: 'Last detail',
        cell: ({ row }) =>
          row.original.last_detail ? (
            <LastDetail text={row.original.last_detail} />
          ) : (
            <span className="text-muted-foreground">—</span>
          ),
      },
      {
        id: 'incident',
        header: 'Incident',
        cell: ({ row }) =>
          row.original.incident_id ? (
            <Link
              to="/incidents/$id"
              params={{ id: row.original.incident_id }}
              aria-label={`Incident ${row.original.incident_id.slice(0, 8)}`}
              className="font-mono text-sm underline"
            >
              {row.original.incident_id.slice(0, 8)}
            </Link>
          ) : (
            <span className="text-muted-foreground">—</span>
          ),
      },
      {
        id: 'announcement',
        header: 'Announcement',
        cell: ({ row }) =>
          row.original.announcement_id ? (
            <Link
              to="/announcements/$id"
              params={{ id: row.original.announcement_id }}
              aria-label={`Announcement ${row.original.announcement_id.slice(0, 8)}`}
              className="font-mono text-sm underline"
            >
              {row.original.announcement_id.slice(0, 8)}
            </Link>
          ) : (
            <span className="text-muted-foreground">—</span>
          ),
      },
    ]
    if (canWrite) {
      cols.push({
        id: 'actions',
        header: () => <span className="sr-only">Actions</span>,
        cell: ({ row }) =>
          canRetry(row.original) ? (
            <Button
              size="sm"
              variant="outline"
              disabled={isPending}
              aria-label={`Retry notification for ${channelLabel(names, row.original.channel_id)} at ${new Date(row.original.created_at).toLocaleString()}`}
              onClick={() => {
                setRetryError(null)
                mutate(row.original.id, { onError: setRetryError })
              }}
            >
              Retry
            </Button>
          ) : null,
      })
    }
    return cols
  }, [names, canWrite, mutate, isPending])

  const filtered = search.state !== undefined || search.channel !== undefined || search.on !== undefined || search.announcement !== undefined
  const conflict = retryError instanceof ApiError && retryError.status === 409 ? retryError : null

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-end gap-3">
        <div className="space-y-1.5">
          <Label htmlFor="f-state">State</Label>
          <NativeSelect
            id="f-state"
            className="w-36"
            value={search.state ?? ''}
            onChange={(e) =>
              void navigate({ search: (p) => ({ ...p, state: validateLogSearch({ state: e.target.value }).state }) })
            }
          >
            <option value="">Any state</option>
            {STATES.map((s) => (
              <option key={s} value={s}>
                {s}
              </option>
            ))}
          </NativeSelect>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="f-channel">Channel</Label>
          <NativeSelect
            id="f-channel"
            className="w-48"
            value={search.channel ?? ''}
            onChange={(e) =>
              void navigate({ search: (p) => ({ ...p, channel: validateLogSearch({ channel: e.target.value }).channel }) })
            }
          >
            <option value="">Any channel</option>
            {[...(names ?? [])].map(([id, name]) => (
              <option key={id} value={id}>
                {name}
              </option>
            ))}
            {/* While names load or fail, the active channel still shows, by short id. */}
            {search.channel && !names?.has(search.channel) && (
              <option value={search.channel}>{channelLabel(names, search.channel)}</option>
            )}
          </NativeSelect>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="f-on">On</Label>
          <NativeSelect
            id="f-on"
            className="w-40"
            value={search.on ?? ''}
            onChange={(e) =>
              void navigate({ search: (p) => ({ ...p, on: validateLogSearch({ on: e.target.value }).on }) })
            }
          >
            <option value="">Any event</option>
            {ON_EVENTS.map((o) => (
              <option key={o} value={o}>
                {o}
              </option>
            ))}
          </NativeSelect>
        </div>
        {search.announcement && (
          <p className="flex items-center gap-2 text-sm">
            Announcement{' '}
            <Link
              to="/announcements/$id"
              params={{ id: search.announcement }}
              aria-label={`Filtered by announcement ${search.announcement.slice(0, 8)}`}
              className="font-mono underline"
            >
              {search.announcement.slice(0, 8)}
            </Link>
            <Button
              size="sm"
              variant="outline"
              onClick={() => void navigate({ search: (p) => ({ ...p, announcement: undefined }) })}
            >
              Clear announcement filter
            </Button>
          </p>
        )}
        <Link to="/notifications/channels" className="ml-auto text-sm underline">
          Manage channels
        </Link>
      </div>
      <p className="text-muted-foreground text-xs">Last 7 days, newest first.</p>
      {conflict && <ConflictNotice error={conflict} what="log" />}
      {retryError != null && !conflict && <ProblemNotice error={retryError} />}
      <CursorTable
        columns={columns}
        query={query}
        empty={filtered ? 'No notifications match these filters.' : 'No notifications yet.'}
      />
    </div>
  )
}
