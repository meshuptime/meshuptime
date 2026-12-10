import { useQueryClient } from '@tanstack/react-query'
import { useRouter } from '@tanstack/react-router'
import { type ReactNode, useEffect, useRef, useState } from 'react'
import { ApiError, configureApi } from '@/api/client'
import { sessionStore } from '@/api/session-store'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { sessionQuery } from './session'
import { passkeyErrorMessage, signInWithPasskey } from './webauthn'

interface Pending {
  resolve(): void
  reject(e: unknown): void
}

const cancelled = () =>
  new ApiError({
    status: 403,
    code: 'reauthentication-cancelled',
    title: 'Re-authentication was cancelled',
  })

/** Wires the API client's hooks: re-auth dialog, 401 redirect and session refresh. */
export function ReauthProvider({ children }: { children: ReactNode }) {
  const router = useRouter()
  const qc = useQueryClient()
  const pendingRef = useRef<Pending | null>(null)
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<string | null>(null)

  useEffect(() => {
    configureApi({
      reauthenticate: () =>
        new Promise<void>((resolve, reject) => {
          pendingRef.current = { resolve, reject }
          setMessage(null)
          setOpen(true)
        }),
      onUnauthenticated() {
        qc.clear()
        sessionStore.set(null)
        const { pathname, searchStr } = router.state.location
        if (pathname === '/login' || pathname === '/enroll') return
        void router.navigate({ to: '/login', search: { redirect: pathname + searchStr } })
      },
      async refreshSession() {
        await qc.fetchQuery({ ...sessionQuery, staleTime: 0 })
      },
    })
  }, [qc, router])

  function settle(outcome: 'ok' | 'cancel') {
    const pending = pendingRef.current
    pendingRef.current = null
    setOpen(false)
    if (outcome === 'ok') pending?.resolve()
    else pending?.reject(cancelled())
  }

  async function confirm() {
    setBusy(true)
    setMessage(null)
    try {
      const session = await signInWithPasskey({ autofill: false })
      qc.setQueryData(sessionQuery.queryKey, session)
      settle('ok')
    } catch (e) {
      setMessage(passkeyErrorMessage(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      {children}
      <Dialog open={open} onOpenChange={(next) => !next && settle('cancel')}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Confirm with your passkey</DialogTitle>
            <DialogDescription>
              This action needs a recent sign-in. Use your passkey to continue.
            </DialogDescription>
          </DialogHeader>
          {message && (
            <Alert variant="destructive">
              <AlertDescription>{message}</AlertDescription>
            </Alert>
          )}
          <DialogFooter>
            <Button variant="outline" onClick={() => settle('cancel')}>
              Cancel
            </Button>
            <Button onClick={() => void confirm()} disabled={busy}>
              Use passkey
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  )
}
