import { zodResolver } from '@hookform/resolvers/zod'
import { useState } from 'react'
import { useForm } from 'react-hook-form'
import { z } from 'zod'
import { ApiError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { ShowOnceDialog } from '@/components/show-once-dialog'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { applyFieldErrors } from '@/lib/forms'
import { enrollmentLink } from './enrollment-link'
import { ROLES, useCreateUser, type NewUserRequest } from './queries'

const schema = z.object({
  username: z.string().regex(/^[A-Za-z0-9._@+-]{3,64}$/, 'Use 3–64 characters: letters, digits and . _ @ + -'),
  role: z.enum(['admin', 'editor', 'viewer']),
  display_name: z.string().trim().max(128),
  email: z.string().trim().max(254),
})
type Values = z.infer<typeof schema>

type Outcome = { kind: 'link'; link: string; expiresAt: string } | { kind: 'replayed' }

export function NewUserDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const create = useCreateUser()
  const form = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { username: '', role: 'viewer', display_name: '', email: '' },
  })
  const [formError, setFormError] = useState<unknown>(null)
  const [outcome, setOutcome] = useState<Outcome | null>(null)

  function close() {
    form.reset()
    setFormError(null)
    setOutcome(null)
    onOpenChange(false)
  }

  async function submit(v: Values) {
    setFormError(null)
    const body: NewUserRequest = { username: v.username.toLowerCase(), role: v.role }
    if (v.display_name) body.display_name = v.display_name
    if (v.email) body.email = v.email
    try {
      const res = await create.mutateAsync(body)
      create.reset() // drop the secret from mutation state; only the dialog keeps it
      setOutcome(
        res.enrollment
          ? { kind: 'link', link: enrollmentLink(res.enrollment.token), expiresAt: res.enrollment.expires_at }
          : { kind: 'replayed' },
      )
    } catch (err) {
      if (err instanceof ApiError && err.code === 'username-taken') {
        form.setError('username', { type: 'server', message: 'That username is taken' })
      } else if (err instanceof ApiError && applyFieldErrors(form, err).length === 0 && err.fieldErrors.length > 0) {
        // every error landed on a field
      } else {
        setFormError(err)
      }
    }
  }

  if (outcome?.kind === 'link') {
    return (
      <ShowOnceDialog
        title="Enrollment link"
        secret={outcome.link}
        description={`Shown once. Send it to the new user so they can register a passkey. Expires ${new Date(outcome.expiresAt).toLocaleString()}.`}
        onDone={close}
      />
    )
  }
  if (outcome?.kind === 'replayed') {
    return (
      <Dialog open>
        <DialogContent showCloseButton={false}>
          <DialogHeader>
            <DialogTitle>User created</DialogTitle>
            <DialogDescription>This link was already shown. Issue a new one.</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button onClick={close}>Done</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    )
  }

  const errors = form.formState.errors
  return (
    <Dialog open={open} onOpenChange={(o) => (o ? onOpenChange(true) : close())}>
      <DialogContent>
        <form onSubmit={form.handleSubmit(submit)} className="space-y-4" noValidate>
          <DialogHeader>
            <DialogTitle>New user</DialogTitle>
            <DialogDescription>
              Creates the account and an enrollment link the user opens to register a passkey.
            </DialogDescription>
          </DialogHeader>
          <div className="space-y-1.5">
            <Label htmlFor="nu-username">Username</Label>
            <Input id="nu-username" autoFocus aria-invalid={!!errors.username} {...form.register('username')} />
            {errors.username && <p className="text-destructive text-sm">{errors.username.message}</p>}
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="nu-role">Role</Label>
            <NativeSelect id="nu-role" {...form.register('role')}>
              {ROLES.map((r) => (
                <option key={r} value={r}>
                  {r}
                </option>
              ))}
            </NativeSelect>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="nu-display">Display name</Label>
            <Input id="nu-display" {...form.register('display_name')} />
            {errors.display_name && <p className="text-destructive text-sm">{errors.display_name.message}</p>}
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="nu-email">Email</Label>
            <Input id="nu-email" type="email" {...form.register('email')} />
            {errors.email && <p className="text-destructive text-sm">{errors.email.message}</p>}
          </div>
          {formError != null && <ProblemNotice error={formError} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" disabled={create.isPending}>
              Create user
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
