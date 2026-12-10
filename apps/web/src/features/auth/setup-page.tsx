import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useRouter } from '@tanstack/react-router'
import { EyeIcon, EyeOffIcon } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { api, ApiError, unwrap } from '@/api/client'
import { authConfigQuery } from '@/auth/config'
import { sessionQuery } from '@/auth/session'
import { enrollWithToken, passkeyErrorMessage } from '@/auth/webauthn'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Skeleton } from '@/components/ui/skeleton'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { AuthLayout } from './auth-layout'

interface Values {
  bootstrapToken: string
  username: string
  displayName: string
  passkeyName: string
}

interface FieldErrors {
  token?: string
  username?: string
  displayName?: string
}

/** The ceremony failed after `/setup` succeeded: the form stays and "Try again" repeats both steps. */
class CeremonyError extends Error {
  readonly reason: unknown
  constructor(reason: unknown) {
    super('ceremony failed')
    this.reason = reason
  }
}

/**
 * One attempt: `/setup` (bootstrap token in the Authorization header only), then the enrollment ceremony. The
 * enrollment token lives in this closure and nowhere else.
 */
async function attempt(v: Values) {
  const displayName = v.displayName.trim()
  const created = await unwrap(
    api.POST('/api/v1/setup', {
      headers: { Authorization: `Bearer ${v.bootstrapToken.trim()}` },
      body: { username: v.username.trim(), ...(displayName ? { display_name: displayName } : {}) },
    }),
  )
  try {
    return await enrollWithToken(created.enrollment.token, v.passkeyName.trim() || 'Passkey')
  } catch (e) {
    throw new CeremonyError(e)
  }
}

function fieldFor(e: ApiError): keyof FieldErrors | null {
  for (const f of e.fieldErrors) {
    if (f.field.endsWith('display_name')) return 'displayName'
    if (f.field.endsWith('username')) return 'username'
  }
  return null
}

function fieldErrors(e: ApiError): FieldErrors {
  const out: FieldErrors = {}
  for (const f of e.fieldErrors) {
    if (f.field.endsWith('display_name')) out.displayName ??= f.message
    else if (f.field.endsWith('username')) out.username ??= f.message
  }
  return out
}

/** Calm notices shared by the setup call and the ceremony: rate limiting and an unavailable node. */
function transientNotice(e: ApiError): string | null {
  if (e.status === 429) {
    const wait = e.retryAfterSeconds
    return `Too many attempts from this address. ${wait !== undefined ? `Try again in ${Math.ceil(wait)} seconds.` : 'Wait a moment and try again.'}`
  }
  if (e.status === 502 || e.status === 503 || e.status === 504) return 'The node is unavailable right now. Try again in a moment.'
  return null
}

export function SetupPage() {
  const router = useRouter()
  const qc = useQueryClient()
  const config = useQuery(authConfigQuery)
  const [token, setToken] = useState('')
  const [reveal, setReveal] = useState(false)
  const [username, setUsername] = useState('')
  const [displayName, setDisplayName] = useState('')
  const [passkeyName, setPasskeyName] = useState('Passkey')
  const [errors, setErrors] = useState<FieldErrors>({})
  const [notice, setNotice] = useState<string | null>(null)
  const [retry, setRetry] = useState(false)
  /** `/setup` returned 201: the administrator exists, so the username must not change (a new name creates a second one). */
  const [created, setCreated] = useState(false)
  const leaving = useRef(false)

  // The form state is read when the mutation runs, so the bootstrap token is never a mutation variable.
  const setup = useMutation({
    gcTime: 0,
    // Every failure is shown inline by submit(); without this the client's default would add a global toast.
    onError: () => {},
    mutationFn: () => attempt({ bootstrapToken: token, username, displayName, passkeyName }),
  })

  const setupOpen = config.data?.setup_required
  useEffect(() => {
    if (setupOpen === false && !setup.isPending && !leaving.current) void router.navigate({ to: '/login', search: { setup: 'complete' }, replace: true })
  }, [setupOpen, router, setup.isPending])

  /** Setup is over: stop a stale cached config from sending /login back here. */
  function markSetupDone() {
    leaving.current = true
    qc.setQueryData(authConfigQuery.queryKey, (old) => (old ? { ...old, setup_required: false } : old))
  }

  async function submit() {
    setErrors({})
    setNotice(null)
    setRetry(false)
    try {
      const session = await setup.mutateAsync()
      markSetupDone()
      qc.setQueryData(sessionQuery.queryKey, session)
      router.history.push('/')
    } catch (e) {
      handle(e)
    } finally {
      setup.reset()
    }
  }

  function handle(e: unknown) {
    if (e instanceof CeremonyError) {
      setCreated(true)
      setRetry(true)
      const cause = e.reason
      const transient = cause instanceof ApiError ? transientNotice(cause) : null
      if (cause instanceof ApiError && cause.code === 'enrollment-invalid') {
        setNotice('The enrollment link expired before it was used. Try again.')
      } else if (cause instanceof ApiError && cause.code === 'passkeys-not-configured') {
        setNotice(passkeyErrorMessage(cause, 'register'))
      } else if (transient) {
        setNotice(transient)
      } else {
        setNotice(passkeyErrorMessage(cause, 'register'))
      }
      return
    }
    if (!(e instanceof ApiError)) {
      setNotice('Something went wrong. Try again.')
      return
    }
    switch (e.code) {
      case 'bootstrap-invalid':
      case 'unauthorized':
        setErrors({ token: 'This bootstrap token is wrong, malformed or revoked.' })
        // After a created admin, a revoked token usually means the earlier finish committed: setup may be over.
        if (created) void qc.invalidateQueries({ queryKey: authConfigQuery.queryKey })
        return
      case 'username-taken':
        setErrors({ username: 'That username is already taken. Choose another.' })
        return
      case 'setup-complete':
        markSetupDone()
        void router.navigate({ to: '/login', search: { setup: 'complete' }, replace: true })
        return
    }
    if (e.status === 422) {
      const found = fieldErrors(e)
      if (fieldFor(e)) setErrors(found)
      else setNotice(e.detail ?? e.title)
      return
    }
    const transient = transientNotice(e)
    if (transient) {
      setNotice(transient)
      return
    }
    if (e.status === 403) {
      setNotice("This request wasn't accepted: setup only takes the bootstrap token, not a signed-in session or API token.")
      return
    }
    setNotice(e.detail ?? 'Something went wrong. Try again.')
  }

  // Only a failed first load: a failed background refetch keeps its data and must not replace the filled form.
  if (config.isError && !config.data) {
    return (
      <AuthLayout>
        <Alert variant="destructive">
          <AlertDescription>Couldn't reach the node. Reload to try again.</AlertDescription>
        </Alert>
      </AuthLayout>
    )
  }
  if (setupOpen !== true && !setup.isPending && !created) {
    return (
      <AuthLayout>
        <div className="flex flex-col gap-3" aria-busy="true">
          <Skeleton className="h-8 w-full" />
          <Skeleton className="h-8 w-full" />
          <Skeleton className="h-8 w-full" />
        </div>
      </AuthLayout>
    )
  }

  const busy = setup.isPending
  const passkeysOff = config.data?.passkeys.enabled === false
  const canSubmit = token.trim() !== '' && username.trim() !== '' && !busy && !passkeysOff
  return (
    <AuthLayout>
      <form
        className="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault()
          void submit()
        }}
      >
        <div>
          <h1 className="text-lg font-semibold">Set up this node</h1>
          <p className="text-sm text-muted-foreground">Create the first administrator and register their passkey.</p>
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor="bootstrap-token">Bootstrap token</Label>
          <div className="flex gap-2">
            <Input
              id="bootstrap-token"
              type={reveal ? 'text' : 'password'}
              value={token}
              onChange={(e) => setToken(e.target.value)}
              autoComplete="one-time-code"
              data-1p-ignore
              data-lpignore="true"
              spellCheck={false}
              aria-invalid={errors.token ? true : undefined}
              aria-describedby="bootstrap-help"
            />
            <Button
              type="button"
              variant="outline"
              size="icon"
              aria-label={reveal ? 'Hide bootstrap token' : 'Show bootstrap token'}
              onClick={() => setReveal((r) => !r)}
            >
              {reveal ? <EyeOffIcon /> : <EyeIcon />}
            </Button>
          </div>
          {errors.token && <p className="text-sm text-destructive">{errors.token}</p>}
          <p id="bootstrap-help" className="text-xs text-muted-foreground">
            Either the token your operator supplied (<code>auth.bootstrap_token_file</code>, at least 32 bytes), or the one
            the first node logs once at startup: look for "meshuptime setup: bootstrap token generated". Installs without
            a browser can call the API instead.
          </p>
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor="username">Username</Label>
          <Input
            id="username"
            value={username}
            onChange={(e) => setUsername(e.target.value)}
            autoComplete="off"
            readOnly={created}
            autoCapitalize="none"
            spellCheck={false}
            aria-invalid={errors.username ? true : undefined}
          />
          {errors.username ? (
            <p className="text-sm text-destructive">{errors.username}</p>
          ) : (
            <p className="text-xs text-muted-foreground">3 to 64 characters: lowercase letters, digits, . _ and -</p>
          )}
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor="display-name">Display name (optional)</Label>
          <Input
            id="display-name"
            value={displayName}
            onChange={(e) => setDisplayName(e.target.value)}
            aria-invalid={errors.displayName ? true : undefined}
          />
          {errors.displayName && <p className="text-sm text-destructive">{errors.displayName}</p>}
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor="passkey-name">Passkey name</Label>
          <Input id="passkey-name" value={passkeyName} onChange={(e) => setPasskeyName(e.target.value)} />
        </div>
        {passkeysOff && (
          <Alert variant="destructive">
            <AlertDescription>Passkeys aren't configured on this node, so an administrator can't be set up here.</AlertDescription>
          </Alert>
        )}
        <Button type="submit" disabled={!canSubmit}>
          {retry ? 'Try again' : 'Create administrator'}
        </Button>
        {notice && (
          <Alert variant="destructive" role="alert">
            <AlertDescription>{notice}</AlertDescription>
          </Alert>
        )}
      </form>
    </AuthLayout>
  )
}
