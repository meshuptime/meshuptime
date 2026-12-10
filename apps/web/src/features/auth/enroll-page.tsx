import { useQueryClient } from '@tanstack/react-query'
import { useRouter } from '@tanstack/react-router'
import { useState } from 'react'
import { clearEnrollmentToken } from '@/auth/enroll-token'
import { sessionQuery } from '@/auth/session'
import { enrollWithToken, passkeyErrorMessage } from '@/auth/webauthn'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { AuthLayout } from './auth-layout'

/** Accepts a bare token or a pasted enrollment link containing `#token=…`. */
function extractToken(raw: string): string {
  const trimmed = raw.trim()
  const hashAt = trimmed.indexOf('#')
  if (hashAt >= 0) return new URLSearchParams(trimmed.slice(hashAt + 1)).get('token') ?? trimmed
  return trimmed
}

export function EnrollPage({ initialToken }: { initialToken: string | null }) {
  const router = useRouter()
  const qc = useQueryClient()
  const [token, setToken] = useState(initialToken ?? '')
  const [name, setName] = useState('Passkey')
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<string | null>(null)

  async function submit() {
    setBusy(true)
    setMessage(null)
    try {
      const session = await enrollWithToken(extractToken(token), name.trim() || 'Passkey')
      clearEnrollmentToken()
      qc.setQueryData(sessionQuery.queryKey, session)
      router.history.push('/')
    } catch (e) {
      setMessage(passkeyErrorMessage(e, 'register'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <AuthLayout>
      <form
        className="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault()
          void submit()
        }}
      >
        {initialToken === null && (
          <div className="flex flex-col gap-2">
            <Label htmlFor="token">Enrollment token</Label>
            <Input
              id="token"
              value={token}
              onChange={(e) => setToken(e.target.value)}
              placeholder="mue_…"
              autoComplete="off"
              spellCheck={false}
            />
          </div>
        )}
        <div className="flex flex-col gap-2">
          <Label htmlFor="passkey-name">Passkey name</Label>
          <Input id="passkey-name" value={name} onChange={(e) => setName(e.target.value)} />
        </div>
        <Button type="submit" disabled={busy || token.trim() === ''}>
          Create passkey
        </Button>
        {message && (
          <Alert variant="destructive" role="alert">
            <AlertDescription>{message}</AlertDescription>
          </Alert>
        )}
      </form>
    </AuthLayout>
  )
}
