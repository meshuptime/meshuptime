import { Link } from '@tanstack/react-router'
import { ArrowRightIcon } from 'lucide-react'
import { useId, type ReactNode } from 'react'
import { ProblemNotice } from '@/components/problem-notice'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'

export const overviewLink = 'rounded-sm font-medium underline-offset-4 hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring'

export function OverviewLink({
  to,
  children,
}: {
  to: '/monitors' | '/incidents' | '/mesh' | '/system' | '/audit'
  children: ReactNode
}) {
  return (
    <Link to={to} className={cn(overviewLink, 'inline-flex min-h-8 items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground max-md:min-h-11')}>
      {children}
      <ArrowRightIcon aria-hidden className="size-3.5 shrink-0" />
    </Link>
  )
}

export function Panel({
  title,
  level = 2,
  action,
  grouped = false,
  children,
}: {
  title: ReactNode
  level?: 2 | 3
  action?: ReactNode
  grouped?: boolean
  children: ReactNode
}) {
  const id = useId()
  const Heading = level === 2 ? 'h2' : 'h3'
  return (
    <section
      aria-labelledby={id}
      data-slot="card"
      className={cn('@container min-w-0', !grouped && 'rounded-lg border bg-card text-card-foreground')}
    >
      <div className="flex min-h-12 flex-wrap items-center justify-between gap-x-4 border-b px-4 py-2 sm:px-5">
        <Heading id={id} data-slot="card-title" className={cn('py-1 font-semibold tracking-tight', level === 2 ? 'text-base' : 'text-sm')}>
          {title}
        </Heading>
        {action}
      </div>
      <div className="px-4 py-4 sm:px-5">{children}</div>
    </section>
  )
}

type QueryState = { isPending: boolean; isError: boolean; error: unknown; data: unknown; dataUpdatedAt: number }

export function QueryBody({
  query,
  label,
  loading = <Skeleton className="h-20 w-full" />,
  children,
}: {
  query: QueryState
  label: string
  loading?: ReactNode
  children: ReactNode
}) {
  if (query.isPending) {
    return (
      <div role="status">
        <span className="sr-only">Loading {label.toLowerCase()}</span>
        <div aria-hidden>{loading}</div>
      </div>
    )
  }
  if (!query.isError) return children
  const hasData = query.data !== undefined
  const lastFetched = new Date(query.dataUpdatedAt)
  return (
    <>
      <div className="mb-3 space-y-2">
        <p role="status" className="flex flex-wrap items-center gap-2 text-sm">
          {hasData ? (
            <>
              <Badge variant="secondary">Stale</Badge>
              <span className="text-muted-foreground">
                {label} last fetched <time dateTime={lastFetched.toISOString()}>{lastFetched.toLocaleString()}</time>
              </span>
            </>
          ) : <span className="font-medium">{label} unavailable</span>}
        </p>
        <ProblemNotice error={query.error} />
      </div>
      {hasData && children}
    </>
  )
}

export function EmptyState({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="rounded-lg border border-dashed border-foreground/20 px-4 py-5 sm:px-5">
      <p className="text-sm font-medium">{title}</p>
      {children && <div className="mt-1 space-y-4 text-sm text-muted-foreground">{children}</div>}
    </div>
  )
}
