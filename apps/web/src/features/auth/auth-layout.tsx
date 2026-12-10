import type { ReactNode } from 'react'
import { Logo } from '@/components/brand/logo'
import { Wordmark } from '@/components/brand/wordmark'

export function AuthLayout({ children }: { children: ReactNode }) {
  return (
    <main className="flex min-h-screen flex-col items-center justify-center gap-6 p-6">
      <div className="flex flex-col items-center gap-3">
        <Logo className="size-16" />
        <Wordmark className="text-3xl" />
        <p className="text-muted-foreground">Distributed by design.</p>
      </div>
      <div className="w-full max-w-sm">{children}</div>
    </main>
  )
}
