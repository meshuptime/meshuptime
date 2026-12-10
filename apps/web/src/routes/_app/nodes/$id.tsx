import { createFileRoute } from '@tanstack/react-router'
import { NodeDetail } from '@/features/nodes/node-detail'

export const Route = createFileRoute('/_app/nodes/$id')({
  staticData: { consoleHeader: 'custom' },
  component: function NodeRoute() {
    const { id } = Route.useParams()
    return <NodeDetail id={id} />
  },
})
