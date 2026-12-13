import { useQuery } from '@tanstack/react-query'
import { Checkbox } from '@/components/ui/checkbox'
import { monitorLabel, monitorNamesQuery } from './queries'

/** A multi-select of the existing monitors. Ids already selected but unknown to the list stay listed. */
export function MonitorPicker({
  value,
  onChange,
  idPrefix,
}: {
  value: string[]
  onChange: (next: string[]) => void
  idPrefix: string
}) {
  const { data: names, isPending, isError } = useQuery(monitorNamesQuery())
  if (isPending) return <p className="text-muted-foreground text-sm">Loading monitors…</p>
  if (isError) return <p className="text-muted-foreground text-sm">Couldn’t load the monitor list.</p>
  const ids = [...names.keys(), ...value.filter((v) => !names.has(v))]
  if (ids.length === 0) return <p className="text-muted-foreground text-sm">There are no monitors yet.</p>
  return (
    <div className="max-h-48 space-y-1.5 overflow-y-auto rounded-lg border p-2" role="group" aria-label="Monitors">
      {ids.map((id) => {
        const checked = value.includes(id)
        const domId = `${idPrefix}-${id}`
        return (
          <div key={id} className="flex items-center gap-2 text-sm">
            <Checkbox
              id={domId}
              checked={checked}
              onCheckedChange={(c) => onChange(c === true ? [...value, id] : value.filter((v) => v !== id))}
            />
            <label htmlFor={domId} className="flex min-h-8 min-w-0 flex-1 cursor-pointer items-center wrap-anywhere">
              {monitorLabel(names, id)}
            </label>
          </div>
        )
      })}
    </div>
  )
}
