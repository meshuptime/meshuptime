import { useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useState } from 'react'
import { sessionStore } from '@/api/session-store'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { AccountProblem } from './account-problem'
import { useRevokeAllSessions } from './queries'

export function SessionsCard() {
  const qc = useQueryClient()
  const navigate = useNavigate()
  const revoke = useRevokeAllSessions()
  const [open, setOpen] = useState(false)
  const [error, setError] = useState<unknown>(null)

  async function signOutEverywhere() {
    setError(null)
    try {
      await revoke.mutateAsync()
    } catch (e) {
      setError(e)
      return
    }
    // Same teardown as the user menu's sign out; this session is gone too.
    qc.clear()
    sessionStore.set(null)
    await navigate({ to: '/login', search: { redirect: undefined } })
  }

  return (
    <Card role="region" aria-label="Sessions">
      <CardHeader>
        <CardTitle>Sessions</CardTitle>
        <CardDescription>
          Ends every session of your account, this one included. API tokens are not affected.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        <Button
          variant="destructive"
          onClick={() => {
            setError(null)
            setOpen(true)
          }}
        >
          Sign out everywhere
        </Button>
        {error != null && <AccountProblem error={error} />}
      </CardContent>
      <ConfirmDialog
        open={open}
        onOpenChange={setOpen}
        title="Sign out everywhere"
        body="You will be signed out on every device, including this one, and will need to sign in again."
        confirmLabel="Sign out all sessions"
        destructive
        onConfirm={signOutEverywhere}
      />
    </Card>
  )
}
