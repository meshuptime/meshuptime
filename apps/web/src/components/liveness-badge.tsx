import { Badge } from '@/components/ui/badge'
import { livenessTone, type Liveness } from '@/lib/format'
import { TONE_CLASSES } from '@/lib/tone-classes'
import { cn } from '@/lib/utils'

export function LivenessBadge({ liveness }: { liveness: Liveness }) {
  return (
    <Badge variant="secondary" className={cn('border-0', TONE_CLASSES[livenessTone(liveness)])}>
      {liveness}
    </Badge>
  )
}
