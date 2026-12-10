import { Badge } from '@/components/ui/badge'
import { useNodeName } from '@/features/monitors/node-name'

/** The nodes that can deliver the channel, by name; says so plainly when there are none. */
export function DeliverableBy({ ids }: { ids: string[] }) {
  const nodeName = useNodeName()
  if (ids.length === 0) return <span className="text-amber-600 dark:text-amber-400">No node</span>
  return <span>{ids.map(nodeName).join(', ')}</span>
}

export function EnabledBadge({ enabled }: { enabled: boolean }) {
  return <Badge variant={enabled ? 'secondary' : 'outline'}>{enabled ? 'enabled' : 'disabled'}</Badge>
}
