import { createFileRoute, Outlet } from '@tanstack/react-router'
import { requireSession } from '@/auth/session'
import { AppShell } from '@/components/app-shell'
import { RouteNotFound } from '@/components/route-errors'
import { LiveUpdates } from '@/live/live-updates'

// Guarded layout: no session redirects to /login; otherwise every screen renders in the shell. The live event stream
// lives exactly as long as this layout: signing out (or the 401 flow) leaves it, which closes the stream.
export const Route = createFileRoute('/_app')({
  beforeLoad: requireSession,
  notFoundComponent: RouteNotFound,
  component: () => (
    <LiveUpdates>
      <AppShell>
        <Outlet />
      </AppShell>
    </LiveUpdates>
  ),
})
