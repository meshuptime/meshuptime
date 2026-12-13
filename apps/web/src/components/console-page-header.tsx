import { Link, type LinkProps } from '@tanstack/react-router'
import { ArrowLeftIcon } from 'lucide-react'
import type { ReactNode } from 'react'

declare module '@tanstack/react-router' {
  interface StaticDataRouteOption {
    /** This route owns the title, description, or actions in the shared page header. */
    consoleHeader?: 'custom'
  }
}

export function ConsolePageHeader({
  id,
  title,
  description,
  back,
  meta,
  actions,
}: {
  id?: string
  title: string
  description?: string
  back?: ReactNode
  meta?: ReactNode
  actions?: ReactNode
}) {
  return (
    <header data-slot="console-page-header" className="space-y-3">
      {back}
      <div className="flex flex-wrap items-end justify-between gap-x-6 gap-y-3">
        <div className="min-w-0 space-y-1">
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
            <h1 id={id} className="min-w-0 text-2xl leading-tight font-semibold tracking-tight wrap-anywhere sm:text-[1.75rem]">
              {title}
            </h1>
            {meta}
          </div>
          {description && <p className="max-w-prose text-sm text-muted-foreground">{description}</p>}
        </div>
        {actions && <div className="flex flex-wrap items-center gap-2 max-md:*:min-h-11">{actions}</div>}
      </div>
    </header>
  )
}

/** Actions wrap as a group before they can squeeze out the record title. */
export function DetailHeader({ title, meta, actions }: { title: string; meta: ReactNode; actions?: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-3">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <h2 className="min-w-0 text-lg font-semibold wrap-anywhere">{title}</h2>
        {meta}
      </div>
      {actions && <div className="flex flex-wrap items-center gap-2 max-md:*:min-h-11">{actions}</div>}
    </div>
  )
}

export function ConsoleBackLink({ to, search, children }: Pick<LinkProps, 'search'> & { to: '/nodes' | '/incidents' | '/monitors' | '/users'; children: ReactNode }) {
  return (
    <Link to={to} search={search} className="inline-flex min-h-8 items-center gap-1.5 rounded-sm text-sm font-medium text-muted-foreground underline-offset-4 hover:text-foreground hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring max-md:min-h-11">
      <ArrowLeftIcon aria-hidden className="size-4" />
      {children}
    </Link>
  )
}
