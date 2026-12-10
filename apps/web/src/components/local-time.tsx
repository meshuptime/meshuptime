import { formatRelative } from '@/lib/format'

/** Local date and time (or a compact age in a list), with the UTC instant in the tooltip. */
export function LocalTime({ iso, relative = false }: { iso: string | null | undefined; relative?: boolean }) {
  if (!iso) return <span className="text-muted-foreground">—</span>
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return <span>{iso}</span>
  const local = d.toLocaleString()
  return (
    <time dateTime={d.toISOString()} title={`${d.toISOString().replace('.000Z', 'Z')} (UTC)`} aria-label={relative ? local : undefined}>
      {relative ? formatRelative(iso, undefined, 'narrow') : local}
    </time>
  )
}
