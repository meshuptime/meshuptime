import { createFileRoute } from '@tanstack/react-router'
import { ChannelDetail } from '@/features/notifications/channel-detail'

export const Route = createFileRoute('/_app/notifications/channels/$id')({
  component: function ChannelRoute() {
    const { id } = Route.useParams()
    return <ChannelDetail id={id} />
  },
})
