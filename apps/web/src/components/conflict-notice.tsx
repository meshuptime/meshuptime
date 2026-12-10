import type { ApiError } from '@/api/errors'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'

/** 409: the action isn't allowed in the current state. Calm, not an error. `what` names the refreshed view. */
export function ConflictNotice({ error, what }: { error: ApiError; what: string }) {
  return (
    <Alert role="status">
      <AlertTitle>That isn’t possible right now</AlertTitle>
      <AlertDescription>
        <p>{error.detail ?? error.title}</p>
        <p>The {what} has been refreshed.</p>
      </AlertDescription>
    </Alert>
  )
}
