import { QueryClientProvider } from '@tanstack/react-query'
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router'
import { render } from '@testing-library/react'
import { createAppRouter, createQueryClient } from '@/router'

/** Renders the real route tree at `url` with a fresh query client and memory history. */
export async function renderApp(url: string) {
  const qc = createQueryClient()
  // Merge: setDefaultOptions replaces the whole object, which would drop the production mutation onError toast.
  const defaults = qc.getDefaultOptions()
  qc.setDefaultOptions({ ...defaults, queries: { ...defaults.queries, retry: false } })
  const router = createAppRouter(qc, createMemoryHistory({ initialEntries: [url] }))
  await router.load()
  const utils = render(
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  )
  return { ...utils, router, qc }
}

export const session = {
  principal: { kind: 'user', id: 'u1', username: 'admin', role: 'admin' },
  via: 'session',
  permissions: ['monitors:read', 'users:read'],
  csrf_token: 'csrf-1',
}
