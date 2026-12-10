import { type ErrorComponentProps, Link, useRouter } from '@tanstack/react-router'
import { useEffect } from 'react'
import { ApiError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Button, buttonVariants } from '@/components/ui/button'

const RETRY_MS = 4000

/** A 502/503/504 or a failed fetch: the node is starting, restarting or unreachable. */
function isUnreachable(error: unknown): boolean {
  if (error instanceof ApiError) return error.code === 'unavailable' || error.status === 502 || error.status === 503
  return error instanceof TypeError
}

/** Root error boundary: calm, with a retry, instead of TanStack's default error dump. */
export function RouteError({ error, reset }: ErrorComponentProps) {
  const router = useRouter()
  const unreachable = isUnreachable(error)

  function retry() {
    reset()
    void router.invalidate()
  }

  useEffect(() => {
    if (!unreachable) return
    const t = setTimeout(retry, RETRY_MS)
    return () => clearTimeout(t)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [unreachable, error])

  return (
    <div className="mx-auto flex max-w-md flex-col items-start gap-4 p-8" role="alert">
      {unreachable ? (
        <>
          <h1 className="text-lg font-semibold">Can't reach the node. Retrying…</h1>
          <p className="text-muted-foreground text-sm">It may be starting up. This page tries again on its own.</p>
        </>
      ) : (
        <>
          <h1 className="text-lg font-semibold">Something went wrong</h1>
          <ProblemNotice error={error} />
        </>
      )}
      <Button onClick={retry}>Retry now</Button>
    </div>
  )
}

export function RouteNotFound() {
  return (
    <div className="mx-auto flex max-w-md flex-col items-start gap-4 p-8">
      <h1 className="text-lg font-semibold">Page not found</h1>
      <p className="text-muted-foreground text-sm">There is nothing at this address.</p>
      <Link to="/" className={buttonVariants({ variant: 'outline' })}>
        Back to the overview
      </Link>
    </div>
  )
}
