import { createFileRoute } from '@tanstack/react-router'
import { MonitorDetail } from '@/features/monitors/monitor-detail'

export const Route = createFileRoute('/_app/monitors/$id')({
  staticData: { consoleHeader: 'custom' },
  component: function MonitorRoute() {
    const { id } = Route.useParams()
    return <MonitorDetail id={id} />
  },
})
