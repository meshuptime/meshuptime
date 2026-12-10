import { QueryClient } from '@tanstack/react-query'
import { createRouter, type RouterHistory } from '@tanstack/react-router'
import { toast } from 'sonner'
import { ApiError } from '@/api/errors'
import { RouteError, RouteNotFound } from '@/components/route-errors'
import { routeTree } from './routeTree.gen'

const TRY_AGAIN_CODES = new Set(['rate-limited', 'storage-unavailable'])

/** Toast text: the problem title, a retry hint where one applies, and the request id. */
export function mutationErrorMessage(error: unknown): string {
  if (!(error instanceof ApiError)) return error instanceof Error ? error.message : 'Something went wrong'
  const parts = [error.title]
  if (TRY_AGAIN_CODES.has(error.code) && error.retryAfterSeconds !== undefined) {
    parts.push(`Try again in ${error.retryAfterSeconds} s`)
  }
  if (error.requestId) parts.push(`Request ${error.requestId}`)
  return parts.join('. ')
}

export function createQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: { retry: 1, refetchOnWindowFocus: true },
      // A mutation that sets its own onError has handled the error and skips this toast.
      mutations: { retry: 0, onError: (error) => void toast.error(mutationErrorMessage(error)) },
    },
  })
}

export const queryClient = createQueryClient()

export function createAppRouter(qc: QueryClient = queryClient, history?: RouterHistory) {
  return createRouter({
    routeTree,
    context: { queryClient: qc },
    defaultPreload: 'intent',
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: RouteNotFound,
    scrollRestoration: !history,
    history,
  })
}

declare module '@tanstack/react-router' {
  interface Register {
    router: ReturnType<typeof createAppRouter>
  }
}
