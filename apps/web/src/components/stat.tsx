import type { ReactNode } from 'react'

export function Stat({ label, value, id }: { label: ReactNode; value: ReactNode; id?: string }) {
  return (
    <div>
      <div className="text-muted-foreground text-xs">{label}</div>
      <div className="text-xl font-semibold tabular-nums" data-testid={id}>
        {value}
      </div>
    </div>
  )
}
