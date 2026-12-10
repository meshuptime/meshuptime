import { createFileRoute } from '@tanstack/react-router'
import { IncidentDetail } from '@/features/incidents/incident-detail'
import { validateIncidentSearch } from '@/features/incidents/search'

export const Route = createFileRoute('/_app/incidents/$id')({
  staticData: { consoleHeader: 'custom' },
  validateSearch: validateIncidentSearch,
  component: function IncidentRoute() {
    const { id } = Route.useParams()
    const search = Route.useSearch({ select: validateIncidentSearch })
    return <IncidentDetail id={id} listSearch={search} />
  },
})
