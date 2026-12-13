import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

/** Stack when the card is too narrow for a label beside a readable value. */
export function DetailRow({ label, children, mono = false }: { label: string; children: ReactNode; mono?: boolean }) {
  return (
    <div className="flex flex-wrap gap-x-4 gap-y-1 py-2 text-sm wrap-anywhere">
      <dt className="min-w-0 flex-[1_1_7rem] text-muted-foreground">{label}</dt>
      <dd className={cn('min-w-0 flex-[2_1_14rem]', mono && 'font-mono')}>{children}</dd>
    </div>
  )
}

export function CodeRow({ label, value }: { label: string; value: ReactNode }) {
  return <DetailRow label={label} mono>{value}</DetailRow>
}
