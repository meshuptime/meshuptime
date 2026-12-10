import { createFileRoute } from '@tanstack/react-router'
import { takeEnrollmentToken } from '@/auth/enroll-token'
import { EnrollPage } from '@/features/auth/enroll-page'

export const Route = createFileRoute('/enroll')({
  beforeLoad: ({ location }) => ({ token: takeEnrollmentToken(location.hash) }),
  component: function Enroll() {
    const { token } = Route.useRouteContext()
    return <EnrollPage initialToken={token} />
  },
})
