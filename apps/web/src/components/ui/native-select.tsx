import * as React from 'react'
import { cn } from 'cn'

/** A styled native `<select>`: accessible by default and cheap to test. */
function NativeSelect({ className, ...props }: React.ComponentProps<'select'>) {
  return (
    <select
      data-slot="native-select"
      className={cn(
        'h-8 w-full min-w-0 rounded-lg border border-input bg-transparent px-2 py-1 text-sm outline-none transition-colors focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive dark:bg-input/30 dark:[&>option]:bg-popover',
        className,
      )}
      {...props}
    />
  )
}

export { NativeSelect }
