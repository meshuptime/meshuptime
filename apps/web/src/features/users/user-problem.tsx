import { ApiError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertTitle } from '@/components/ui/alert'

/** ProblemNotice, with friendlier text for the last-admin guard. */
export function UserProblem({ error }: { error: unknown }) {
  if (error instanceof ApiError && error.code === 'last-admin') {
    return (
      <Alert variant="destructive">
        <AlertTitle>There must be at least one active admin</AlertTitle>
      </Alert>
    )
  }
  return <ProblemNotice error={error} />
}
