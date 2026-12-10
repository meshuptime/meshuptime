import { createFileRoute } from '@tanstack/react-router'
import { StatusPagesPage } from '@/features/status-pages/status-pages-page'
import { validateStatusPageSearch } from '@/features/status-pages/search'

export const Route = createFileRoute('/_app/status-pages/')({
  validateSearch: validateStatusPageSearch,
  component: StatusPagesPage,
})
