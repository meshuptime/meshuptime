import { Outlet } from '@tanstack/react-router'
import { Toaster } from 'sonner'
import { ReauthProvider } from '@/auth/reauth'
import { useTheme } from '@/lib/theme'

/** Root layout: the Toaster follows the app theme (not the OS setting). */
export function RootLayout() {
  const theme = useTheme()
  return (
    <ReauthProvider>
      <Outlet />
      <Toaster theme={theme} />
    </ReauthProvider>
  )
}
