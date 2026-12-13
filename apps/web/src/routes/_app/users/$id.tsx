import { createFileRoute } from '@tanstack/react-router'
import { UserDetail } from '@/features/users/user-detail'

export const Route = createFileRoute('/_app/users/$id')({
  staticData: { consoleHeader: 'custom' },
  component: function UserRoute() {
    const { id } = Route.useParams()
    return <UserDetail id={id} />
  },
})
