import { Alert, AlertDescription } from '@/components/ui/alert'

/** Shown in place of a card whose API answered 409 `not-applicable`. Calm, not an error. */
export function NotApplicableNotice() {
  return (
    <Alert>
      <AlertDescription>This node doesn't run checks. Point the console (MU_API_UPSTREAMS) at a node that does.</AlertDescription>
    </Alert>
  )
}
