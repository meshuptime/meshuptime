import { ApiError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertTitle } from '@/components/ui/alert'

/** ProblemNotice, with calm text for the last-passkey guard and a cancelled re-authentication. */
export function AccountProblem({ error }: { error: unknown }) {
  if (error instanceof ApiError && error.code === 'last-passkey') {
    return (
      <Alert variant="destructive">
        <AlertTitle>You can't remove your last passkey</AlertTitle>
      </Alert>
    )
  }
  if (error instanceof ApiError && error.code === 'reauthentication-cancelled') {
    return (
      <Alert>
        <AlertTitle>Cancelled. Nothing was changed.</AlertTitle>
      </Alert>
    )
  }
  return <ProblemNotice error={error} />
}
