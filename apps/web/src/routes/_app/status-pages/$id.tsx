import { createFileRoute } from '@tanstack/react-router'
import { StatusPageDetail } from '@/features/status-pages/page-detail'

export const Route = createFileRoute('/_app/status-pages/$id')({
  component: function StatusPageRoute() {
    const { id } = Route.useParams()
    return <StatusPageDetail id={id} />
  },
})
