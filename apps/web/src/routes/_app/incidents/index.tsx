import { createFileRoute } from '@tanstack/react-router'
import { IncidentsPage } from '@/features/incidents/incidents-page'
import { validateIncidentSearch } from '@/features/incidents/search'

export const Route = createFileRoute('/_app/incidents/')({
  staticData: { consoleHeader: 'custom' },
  validateSearch: validateIncidentSearch,
  component: IncidentsPage,
})
