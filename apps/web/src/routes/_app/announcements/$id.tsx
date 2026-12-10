import { createFileRoute } from '@tanstack/react-router'
import { AnnouncementDetail } from '@/features/announcements/announcement-detail'

export const Route = createFileRoute('/_app/announcements/$id')({
  component: function AnnouncementRoute() {
    const { id } = Route.useParams()
    return <AnnouncementDetail id={id} />
  },
})
