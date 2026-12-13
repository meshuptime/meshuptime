import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

/** Fit the available card width, including when a sidebar or another panel shares the viewport. */
export function StatGrid({ children, className, compact = false }: { children: ReactNode; className?: string; compact?: boolean }) {
  return (
    <div className={cn(
      'grid gap-x-3 gap-y-4 *:min-w-0',
      compact
        ? 'grid-cols-[repeat(auto-fit,minmax(min(100%,5.5rem),1fr))]'
        : 'grid-cols-[repeat(auto-fit,minmax(min(100%,6.25rem),1fr))]',
      className,
    )}>
      {children}
    </div>
  )
}

export function Stat({ label, value, id }: { label: ReactNode; value: ReactNode; id?: string }) {
  return (
    <dl className="@container/stat flex h-full min-w-0 flex-col justify-between gap-1 wrap-anywhere">
      <dt className="text-xs text-balance text-muted-foreground">{label}</dt>
      <dd className="text-base leading-6 font-semibold tabular-nums @min-[7rem]/stat:text-lg" data-testid={id}>
        {value}
      </dd>
    </dl>
  )
}
