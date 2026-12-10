import { AlertCircleIcon } from 'lucide-react'
import { ApiError } from '@/api/errors'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'

const SCOPE = /\b[a-z]+:(?:read|write)\b/

/** Inline error display for a failed query or mutation. */
export function ProblemNotice({ error }: { error: unknown }) {
  if (!(error instanceof ApiError)) {
    return (
      <Alert variant="destructive">
        <AlertCircleIcon />
        <AlertTitle>Something went wrong</AlertTitle>
        <AlertDescription>{error instanceof Error ? error.message : String(error)}</AlertDescription>
      </Alert>
    )
  }
  if (error.code === 'forbidden') {
    const scope = error.detail?.match(SCOPE)?.[0]
    return (
      <Alert variant="destructive">
        <AlertCircleIcon />
        <AlertTitle>Not allowed</AlertTitle>
        <AlertDescription>
          {scope ? (
            <>
              Your account is missing the <code className="font-mono">{scope}</code> scope.
            </>
          ) : (
            (error.detail ?? 'Your account is missing a required scope.')
          )}
        </AlertDescription>
      </Alert>
    )
  }
  return (
    <Alert variant="destructive">
      <AlertCircleIcon />
      <AlertTitle>{error.title}</AlertTitle>
      <AlertDescription>
        {error.detail && <p>{error.detail}</p>}
        {error.retryAfterSeconds !== undefined && <p>Try again in {error.retryAfterSeconds} s</p>}
        {error.requestId && <p className="font-mono text-xs">Request {error.requestId}</p>}
      </AlertDescription>
    </Alert>
  )
}
