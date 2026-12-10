import { createFileRoute } from '@tanstack/react-router'
import { MonitorsPage } from '@/features/monitors/monitor-table'
import { validateMonitorSearch } from '@/features/monitors/search'

export const Route = createFileRoute('/_app/monitors/')({
  staticData: { consoleHeader: 'custom' },
  validateSearch: validateMonitorSearch,
  component: MonitorsPage,
})
