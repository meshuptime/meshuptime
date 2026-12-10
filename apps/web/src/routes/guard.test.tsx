import { QueryClientProvider } from '@tanstack/react-query'
import {
  createMemoryHistory,
  createRootRouteWithContext,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from '@tanstack/react-router'
import type { QueryClient } from '@tanstack/react-query'
import { render, screen, waitFor } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'
import { resetApiForTests } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { requireSession } from '@/auth/session'
import { createQueryClient } from '@/router'
import { server } from '../../test/msw'

function mount(url: string) {
  const qc = createQueryClient()
  qc.setDefaultOptions({ queries: { retry: false } })
  const root = createRootRouteWithContext<{ queryClient: QueryClient }>()({ component: Outlet })
  const guarded = createRoute({
    getParentRoute: () => root,
    id: '_app',
    beforeLoad: requireSession,
    component: Outlet,
  })
  const monitors = createRoute({ getParentRoute: () => guarded, path: '/monitors', component: () => <p>inside</p> })
  const login = createRoute({
    getParentRoute: () => root,
    path: '/login',
    validateSearch: (s: Record<string, unknown>) => ({ redirect: typeof s.redirect === 'string' ? s.redirect : undefined }),
    component: () => <p>login page</p>,
  })
  const router = createRouter({
    routeTree: root.addChildren([guarded.addChildren([monitors]), login]),
    context: { queryClient: qc },
    history: createMemoryHistory({ initialEntries: [url] }),
  })
  render(
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  )
  return router
}

beforeEach(() => {
  resetApiForTests()
  sessionStore.set(null)
})

describe('_app guard', () => {
  it('401 from session redirects to /login with redirect param', async () => {
    server.use(
      http.get('/api/v1/auth/session', () =>
        HttpResponse.json(
          { code: 'unauthorized', title: 'Unauthorized', status: 401 },
          { status: 401, headers: { 'content-type': 'application/problem+json' } },
        ),
      ),
    )
    const router = mount('/monitors?q=a')
    expect(await screen.findByText('login page')).toBeInTheDocument()
    expect(router.state.location.pathname).toBe('/login')
    expect(router.state.location.search).toEqual({ redirect: '/monitors?q=a' })
  })

  it('a valid session renders the outlet', async () => {
    server.use(
      http.get('/api/v1/auth/session', () =>
        HttpResponse.json({ principal: {}, via: 'session', permissions: [], csrf_token: 'c9' }),
      ),
    )
    mount('/monitors')
    expect(await screen.findByText('inside')).toBeInTheDocument()
    await waitFor(() => expect(sessionStore.csrfToken).toBe('c9'))
  })
})
