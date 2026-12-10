import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useRouter } from '@tanstack/react-router'
import { browserSupportsWebAuthnAutofill } from '@simplewebauthn/browser'
import { useCallback, useEffect, useState } from 'react'
import { authConfigQuery } from '@/auth/config'
import { safeRedirect } from '@/auth/redirect'
import { sessionQuery } from '@/auth/session'
import { passkeyErrorMessage, signInWithPasskey, type Session } from '@/auth/webauthn'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { AuthLayout } from './auth-layout'

export function LoginPage({ redirect, setupComplete }: { redirect?: string; setupComplete?: boolean }) {
  const router = useRouter()
  const qc = useQueryClient()
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<string | null>(null)
  const config = useQuery(authConfigQuery)
  const setupRequired = config.data?.setup_required === true
  useEffect(() => {
    if (setupRequired) void router.navigate({ to: '/setup', replace: true })
  }, [setupRequired, router])
  const enabled = config.data?.passkeys.enabled === true && !setupRequired
  const done = useCallback(
    (session: Session) => {
      qc.setQueryData(sessionQuery.queryKey, session)
      router.history.push(safeRedirect(redirect))
    },
    [qc, router, redirect],
  )

  // Conditional UI: the browser offers passkeys from the username field.
  useEffect(() => {
    if (!enabled) return
    const ac = new AbortController()
    void (async () => {
      if (!(await browserSupportsWebAuthnAutofill()) || ac.signal.aborted) return
      try {
        done(await signInWithPasskey({ autofill: true, signal: ac.signal }))
      } catch (e) {
        if (!ac.signal.aborted) setMessage(passkeyErrorMessage(e))
      }
    })()
    return () => ac.abort()
  }, [enabled, done])

  async function signIn() {
    setBusy(true)
    setMessage(null)
    try {
      done(await signInWithPasskey({ autofill: false }))
    } catch (e) {
      setMessage(passkeyErrorMessage(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <AuthLayout>
      <div className="flex flex-col gap-4">
        {setupComplete && enabled && (
          <Alert>
            <AlertDescription>Setup is already complete. Sign in with your passkey.</AlertDescription>
          </Alert>
        )}
        {config.data && !setupRequired && !enabled && (
          <Alert variant="destructive">
            <AlertDescription>Passkeys aren't configured on this node</AlertDescription>
          </Alert>
        )}
        {config.isError && (
          <Alert variant="destructive">
            <AlertDescription>Couldn't reach the node. Reload to try again.</AlertDescription>
          </Alert>
        )}
        {enabled && (
          <form
            className="flex flex-col gap-3"
            onSubmit={(e) => {
              e.preventDefault()
              void signIn()
            }}
          >
            <div className="flex flex-col gap-2">
              <Label htmlFor="username">Username</Label>
              <Input id="username" name="username" autoComplete="username webauthn" />
            </div>
            <Button type="submit" disabled={busy}>
              Sign in with a passkey
            </Button>
          </form>
        )}
        {message && (
          <Alert variant="destructive" role="alert">
            <AlertDescription>{message}</AlertDescription>
          </Alert>
        )}
      </div>
    </AuthLayout>
  )
}
