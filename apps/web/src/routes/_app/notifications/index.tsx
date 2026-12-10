import { createFileRoute } from '@tanstack/react-router'
import { LogPage } from '@/features/notifications/log-page'
import { validateLogSearch } from '@/features/notifications/log-search'

export const Route = createFileRoute('/_app/notifications/')({
  validateSearch: validateLogSearch,
  component: LogPage,
})
