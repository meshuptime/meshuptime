import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useState } from 'react'
import { useForm } from 'react-hook-form'
import { ApiError } from '@/api/errors'
import { can, sessionQuery } from '@/auth/session'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ConsoleBackLink, ConsolePageHeader } from '@/components/console-page-header'
import { ProblemNotice } from '@/components/problem-notice'
import { ShowOnceDialog } from '@/components/show-once-dialog'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { applyFieldErrors } from '@/lib/forms'
import { formatRelative } from '@/lib/format'
import { enrollmentLink } from './enrollment-link'
import {
  passkeysQuery,
  ROLES,
  useDeleteUser,
  useIssueEnrollment,
  usePatchUser,
  useRemovePasskey,
  useRevokeSessions,
  userLabel,
  userQuery,
  type Role,
  type UserDto,
  type UserPatchRequest,
} from './queries'
import { UserProblem } from './user-problem'
import { StatusBadge } from './users-page'

interface ProfileValues {
  display_name: string
  email: string
  role: Role
  status: 'active' | 'disabled'
}

function initialValues(u: UserDto): ProfileValues {
  return {
    display_name: u.display_name ?? '',
    email: u.email ?? '',
    role: u.role ?? 'viewer',
    status: u.status === 'disabled' ? 'disabled' : 'active',
  }
}

/** Only the fields that differ from the loaded user; an emptied profile field is `null`. */
function diff(u: UserDto, v: ProfileValues): UserPatchRequest {
  const patch: UserPatchRequest = {}
  const before = initialValues(u)
  const dn = v.display_name.trim()
  const em = v.email.trim()
  if (dn !== before.display_name) patch.display_name = dn === '' ? null : dn
  if (em !== before.email) patch.email = em === '' ? null : em
  if (v.role !== before.role) patch.role = v.role
  if (v.status !== before.status) patch.status = v.status
  return patch
}

function ProfileForm({ user, canWrite }: { user: UserDto; canWrite: boolean }) {
  const patch = usePatchUser(user.id)
  const form = useForm<ProfileValues>({ defaultValues: initialValues(user) })
  const [error, setError] = useState<unknown>(null)
  const [unmatched, setUnmatched] = useState<{ field: string; message: string }[]>([])
  const deleted = user.status === 'deleted'
  const readOnly = !canWrite || deleted

  async function submit(v: ProfileValues) {
    setError(null)
    setUnmatched([])
    const body = diff(user, v)
    if (Object.keys(body).length === 0) return
    try {
      const updated = await patch.mutateAsync(body)
      form.reset(initialValues(updated))
    } catch (e) {
      if (e instanceof ApiError && e.fieldErrors.length > 0) setUnmatched(applyFieldErrors(form, e))
      setError(e)
    }
  }

  const errors = form.formState.errors
  return (
    <form onSubmit={form.handleSubmit(submit)} className="max-w-md space-y-4" noValidate>
      <div className="space-y-1.5">
        <Label htmlFor="ud-display">Display name</Label>
        <Input id="ud-display" disabled={readOnly} {...form.register('display_name')} />
        {errors.display_name && <p className="text-destructive text-sm">{errors.display_name.message}</p>}
      </div>
      <div className="space-y-1.5">
        <Label htmlFor="ud-email">Email</Label>
        <Input id="ud-email" type="email" disabled={readOnly} {...form.register('email')} />
        {errors.email && <p className="text-destructive text-sm">{errors.email.message}</p>}
      </div>
      <div className="space-y-1.5">
        <Label htmlFor="ud-role">Role</Label>
        <NativeSelect id="ud-role" disabled={readOnly} {...form.register('role')}>
          {ROLES.map((r) => (
            <option key={r} value={r}>
              {r}
            </option>
          ))}
        </NativeSelect>
      </div>
      {!deleted && (
        <div className="space-y-1.5">
          <Label htmlFor="ud-status">Status</Label>
          <NativeSelect id="ud-status" disabled={readOnly} {...form.register('status')}>
            <option value="active">active</option>
            <option value="disabled">disabled</option>
          </NativeSelect>
        </div>
      )}
      {error != null && (
        <div className="space-y-1">
          <UserProblem error={error} />
          {unmatched.map((f) => (
            <p key={f.field} className="text-destructive text-sm">
              {f.field}: {f.message}
            </p>
          ))}
        </div>
      )}
      {!readOnly && (
        <Button type="submit" disabled={patch.isPending}>
          Save
        </Button>
      )}
    </form>
  )
}

function Passkeys({ id, canWrite }: { id: string; canWrite: boolean }) {
  const query = useQuery(passkeysQuery(id))
  const remove = useRemovePasskey(id)
  const [target, setTarget] = useState<{ id: string; name: string } | null>(null)
  const [error, setError] = useState<unknown>(null)

  async function doRemove() {
    if (!target) return
    setError(null)
    try {
      await remove.mutateAsync(target.id)
    } catch (e) {
      setError(e)
    }
  }

  return (
    <Card role="region" aria-label="Passkeys">
      <CardHeader>
        <CardTitle>Passkeys</CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        {query.isPending ? (
          <Skeleton className="h-16 w-full" />
        ) : query.isError ? (
          <ProblemNotice error={query.error} />
        ) : query.data.items.length === 0 ? (
          <p className="text-muted-foreground text-sm">No passkeys registered.</p>
        ) : (
          <Table scrollLabel="Registered passkeys">
            <TableHeader>
              <TableRow>
                <TableHead>Name</TableHead>
                <TableHead>Added</TableHead>
                {canWrite && <TableHead className="w-24" />}
              </TableRow>
            </TableHeader>
            <TableBody>
              {query.data.items.map((p) => (
                <TableRow key={p.id}>
                  <TableCell className="min-w-24 whitespace-normal wrap-anywhere">{p.name}</TableCell>
                  <TableCell>{formatRelative(p.created_at)}</TableCell>
                  {canWrite && (
                    <TableCell>
                      <Button
                        variant="outline"
                        size="sm"
                        aria-label={`Remove passkey ${p.name}`}
                        onClick={() => {
                          setError(null)
                          setTarget({ id: p.id, name: p.name })
                        }}
                      >
                        Remove
                      </Button>
                    </TableCell>
                  )}
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
        {error != null && <ProblemNotice error={error} />}
      </CardContent>
      <ConfirmDialog
        open={target !== null}
        onOpenChange={(o) => !o && setTarget(null)}
        title="Remove passkey"
        body={`Remove "${target?.name ?? ''}"? If it is the user's last passkey they can't sign in until you issue a new enrollment link.`}
        confirmLabel="Remove passkey"
        destructive
        onConfirm={doRemove}
      />
    </Card>
  )
}

export function UserDetail({ id }: { id: string }) {
  const { data: session } = useQuery(sessionQuery)
  const query = useQuery(userQuery(id))
  const navigate = useNavigate()
  const issue = useIssueEnrollment(id)
  const revoke = useRevokeSessions(id)
  const del = useDeleteUser(id)
  const [link, setLink] = useState<{ url: string; expiresAt: string } | null>(null)
  const [confirm, setConfirm] = useState<'revoke' | 'delete' | null>(null)
  const [actionError, setActionError] = useState<unknown>(null)
  const [notice, setNotice] = useState<string | null>(null)

  const back = <ConsoleBackLink to="/users">Back to users</ConsoleBackLink>
  if (!query.data) return (
    <>
      <ConsolePageHeader title="User details" back={back} />
      {query.isPending ? <Skeleton className="h-60 w-full" /> : <ProblemNotice error={query.error} />}
    </>
  )

  const user = query.data
  const canWrite = !!session && can(session, 'users:write')
  const deleted = user.status === 'deleted'

  async function run(fn: () => Promise<void>) {
    setActionError(null)
    setNotice(null)
    try {
      await fn()
    } catch (e) {
      setActionError(e)
    }
  }

  return (
    <div className="space-y-4">
      {query.isError && <ProblemNotice error={query.error} />}
      <ConsolePageHeader
        title={userLabel(user)}
        back={back}
        meta={<StatusBadge status={user.status} />}
        actions={canWrite && !deleted && (
          <>
            <Button
              variant="outline"
              disabled={issue.isPending}
              onClick={() =>
                void run(async () => {
                  const e = await issue.mutateAsync()
                  setLink({ url: enrollmentLink(e.token), expiresAt: e.expires_at })
                  issue.reset() // drop the secret from mutation state; only the dialog keeps it
                })
              }
            >
              Issue enrollment link
            </Button>
            <Button variant="outline" onClick={() => setConfirm('revoke')}>
              Revoke sessions
            </Button>
            <Button variant="destructive" onClick={() => setConfirm('delete')}>
              Delete user
            </Button>
          </>
        )}
      />
      {deleted && <p className="text-muted-foreground text-sm">This user was deleted and can't be changed.</p>}
      {actionError != null && <UserProblem error={actionError} />}
      {notice && <p className="text-sm">{notice}</p>}

      <ProfileForm key={`${user.display_name}|${user.email}|${user.role}|${user.status}`} user={user} canWrite={canWrite} />
      {!deleted && <Passkeys id={id} canWrite={canWrite} />}

      {link && (
        <ShowOnceDialog
          title="Enrollment link"
          secret={link.url}
          description={`Shown once. Send it to ${userLabel(user)} so they can register a passkey. Expires ${new Date(link.expiresAt).toLocaleString()}.`}
          onDone={() => setLink(null)}
        />
      )}
      <ConfirmDialog
        open={confirm === 'revoke'}
        onOpenChange={(o) => !o && setConfirm(null)}
        title="Revoke sessions"
        body={`Sign ${userLabel(user)} out everywhere. They will need to sign in again.`}
        confirmLabel="Revoke all sessions"
        destructive
        onConfirm={() =>
          run(async () => {
            await revoke.mutateAsync()
            setNotice('Sessions revoked.')
          })
        }
      />
      <ConfirmDialog
        open={confirm === 'delete'}
        onOpenChange={(o) => !o && setConfirm(null)}
        title="Delete user"
        body={`Delete ${userLabel(user)}? Their passkeys and sessions stop working.`}
        confirmLabel="Delete"
        destructive
        onConfirm={() =>
          run(async () => {
            await del.mutateAsync()
            await navigate({ to: '/users' })
          })
        }
      />
    </div>
  )
}
