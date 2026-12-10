import type { HTMLAttributes } from 'react'
import { cn } from '@/lib/utils'

/** "mesh" in ink, "uptime" in green. */
export function Wordmark({ className, ...props }: HTMLAttributes<HTMLSpanElement>) {
  return (
    <span className={cn('font-semibold tracking-tight', className)} {...props}>
      <span className="text-foreground">mesh</span>
      <span className="text-primary">uptime</span>
    </span>
  )
}
