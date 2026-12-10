import { CircleAlertIcon, type LucideIcon } from 'lucide-react'
import type { ReactNode } from 'react'
import { ApiError } from '@/api/errors'
import { LocalTime } from '@/components/local-time'
import { Button } from '@/components/ui/button'

export function CollectionState({
  title, description, icon: Icon, actions, failure = false,
}: {
  title: string
  description?: string
  icon: LucideIcon
  actions?: ReactNode
  failure?: boolean
}) {
  return (
    <div className="grid place-items-center rounded-lg border bg-card px-5 py-10 text-center">
      <div className="flex max-w-sm flex-col items-center gap-2" role={failure ? 'alert' : undefined}>
        <div className="mb-1 grid size-9 place-items-center rounded-lg border bg-muted/50">
          <Icon aria-hidden className={failure ? 'size-4 text-destructive' : 'size-4 text-muted-foreground'} />
        </div>
        <p className="text-sm font-semibold">{title}</p>
        {description && <p className="text-sm text-muted-foreground">{description}</p>}
      </div>
      {actions && <div className="mt-4 flex flex-wrap justify-center gap-2">{actions}</div>}
    </div>
  )
}

export function QueryRetry({ reload, fetching }: { reload: () => void; fetching: boolean }) {
  return (
    <Button variant="outline" className="max-md:min-h-11" disabled={fetching} onClick={reload}>
      {fetching ? 'Retrying…' : 'Retry'}
    </Button>
  )
}

export function CollectionFailure({
  title, error, reload, fetching,
}: {
  title: string
  error: unknown
  reload: () => void
  fetching: boolean
}) {
  const problem = error instanceof ApiError ? error : undefined
  const description = problem?.status === 403
    ? 'Your account doesn’t have access. Ask an administrator to check your permissions.'
    : 'The serving node didn’t return this data. Try again to reload it.'
  return (
    <CollectionState
      title={title}
      description={problem?.requestId ? `${description} Request ID: ${problem.requestId}` : description}
      icon={CircleAlertIcon}
      failure
      actions={problem?.status !== 403 && <QueryRetry reload={reload} fetching={fetching} />}
    />
  )
}

export function StaleCollectionNotice({
  updatedAt, reload, fetching,
}: {
  updatedAt: number
  reload: () => void
  fetching: boolean
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border bg-muted/40 px-3 py-2">
      <div role="status" className="flex min-w-0 items-start gap-2.5 text-sm">
        <CircleAlertIcon aria-hidden className="mt-0.5 size-4 shrink-0 text-amber-800 dark:text-amber-400" />
        <div>
          <p className="font-medium">Couldn’t refresh. Showing last known data.</p>
          <p className="text-muted-foreground">Last fetched <LocalTime iso={new Date(updatedAt).toISOString()} /></p>
        </div>
      </div>
      <QueryRetry reload={reload} fetching={fetching} />
    </div>
  )
}
