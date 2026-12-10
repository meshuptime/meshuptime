import { useQuery } from '@tanstack/react-query'
import { TriangleAlertIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { formatRelative } from '@/lib/format'
import { allRevisionsQuery } from './queries'
import type { MonitorResponse, MonitorWrite } from './schema'

/**
 * Lists concurrent edits from other nodes that lost to the current revision. A conflict
 * carries no configuration, so each choice is looked up in the revision history.
 */
export function ConflictsBanner({
  monitor,
  current,
  canWrite,
  pending,
  onChoose,
}: {
  monitor: MonitorResponse
  /** The current configuration; null when this node cannot read it. */
  current: MonitorWrite | null
  canWrite: boolean
  pending: boolean
  /** PUT this configuration with the current ETag; that also clears the conflicts. */
  onChoose: (spec: MonitorWrite) => void
}) {
  const revisions = useQuery(allRevisionsQuery(monitor.id, monitor.conflicts.length > 0))
  if (monitor.conflicts.length === 0) return null
  const byId = new Map((revisions.data?.items ?? []).map((r) => [r.id, r]))

  return (
    <section aria-label="Conflicting revisions">
      <Alert>
        <TriangleAlertIcon />
        <AlertTitle>
          {monitor.conflicts.length} conflicting {monitor.conflicts.length === 1 ? 'revision' : 'revisions'}
        </AlertTitle>
        <AlertDescription>
          <p>
            Other nodes edited this monitor at the same time. The current revision is shown; pick which configuration to keep.
          </p>
          <ul className="mt-2 space-y-2">
            {monitor.conflicts.map((c) => {
              const spec = byId.get(c.id)?.spec ?? null
              const loading = revisions.isPending
              return (
                <li key={c.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-md border p-2">
                  <div className="min-w-0 flex-1">
                    <code className="text-xs break-all">{c.id}</code>
                    <div className="text-muted-foreground text-xs">
                      {c.kind} on node <span className="font-mono">{c.author_node_id.slice(0, 8)}</span>,{' '}
                      {formatRelative(c.created_at)}
                      {spec && <> · {spec.name}</>}
                    </div>
                    {!loading && !spec && (
                      <div className="text-xs">This node cannot read this revision&apos;s configuration.</div>
                    )}
                  </div>
                  {canWrite && (
                    <Button size="sm" variant="outline" disabled={pending || !spec} onClick={() => spec && onChoose(spec)}>
                      Use this revision
                    </Button>
                  )}
                </li>
              )
            })}
          </ul>
          {canWrite && (
            <Button className="mt-2" size="sm" disabled={pending || !current} onClick={() => current && onChoose(current)}>
              Keep current
            </Button>
          )}
        </AlertDescription>
      </Alert>
    </section>
  )
}
