import { Badge } from '@/components/ui/badge'
import { TONE_CLASSES } from '@/lib/tone-classes'
import { cn } from '@/lib/utils'
import { notificationTone, type NotificationState } from './log-queries'

export function NotificationStateBadge({ state }: { state: NotificationState }) {
  return (
    <Badge variant="secondary" className={cn('border-0', TONE_CLASSES[notificationTone(state)])}>
      {state}
    </Badge>
  )
}
