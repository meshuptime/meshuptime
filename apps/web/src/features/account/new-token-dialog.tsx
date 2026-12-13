import { zodResolver } from '@hookform/resolvers/zod'
import { useState } from 'react'
import { Controller, useForm } from 'react-hook-form'
import { z } from 'zod'
import { ApiError } from '@/api/errors'
import { ShowOnceDialog } from '@/components/show-once-dialog'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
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
import type { Scope } from '@/auth/session'
import { applyFieldErrors } from '@/lib/forms'
import { AccountProblem } from './account-problem'
import type { NewTokenRequest, TokenCreated } from './queries'
import { SCOPES } from './scopes'

const schema = z.object({
  name: z.string().trim().min(1, 'Enter a name').max(64, 'Use at most 64 characters'),
  scopes: z.array(z.enum(SCOPES as [string, ...string[]])).min(1, 'Choose at least one scope'),
  expires_in_days: z
    .string()
    .trim()
    .refine((v) => v === '' || (/^\d+$/.test(v) && +v >= 1 && +v <= 3650), 'Enter 1 to 3650 days, or leave empty'),
})
type Values = z.infer<typeof schema>

/**
 * `mutation` must hand the secret over without keeping it: the caller resets its mutation state once the
 * promise resolves (see `mintOnce`), so the token only ever lives in this dialog.
 */
export function NewTokenDialog({
  open,
  onOpenChange,
  title,
  description,
  secretTitle = 'API token',
  scopes,
  mutation,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description: string
  secretTitle?: string
  scopes: Scope[]
  mutation: (req: NewTokenRequest) => Promise<TokenCreated>
}) {
  const [pending, setPending] = useState(false)
  const allowed = SCOPES.filter((s) => scopes.includes(s))
  const form = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { name: '', scopes: [], expires_in_days: '' },
  })
  const [formError, setFormError] = useState<unknown>(null)
  const [secret, setSecret] = useState<{ token: string; name: string } | null>(null)

  function close() {
    form.reset()
    setFormError(null)
    setSecret(null)
    onOpenChange(false)
  }

  async function submit(v: Values) {
    setFormError(null)
    const body: NewTokenRequest = { name: v.name, scopes: v.scopes as NewTokenRequest['scopes'] }
    if (v.expires_in_days) body.expires_in_days = Number(v.expires_in_days)
    setPending(true)
    try {
      const res = await mutation(body)
      setSecret({ token: res.token, name: res.name })
    } catch (err) {
      const allOnFields = err instanceof ApiError && applyFieldErrors(form, err).length === 0 && err.fieldErrors.length > 0
      if (!allOnFields) setFormError(err)
    } finally {
      setPending(false)
    }
  }

  if (secret) {
    return (
      <ShowOnceDialog
        title={secretTitle}
        secret={secret.token}
        description={`Shown once. Copy the token for "${secret.name}" now; it can't be shown again.`}
        onDone={close}
      />
    )
  }

  const errors = form.formState.errors
  return (
    <Dialog open={open} onOpenChange={(o) => (o ? onOpenChange(true) : close())}>
      <DialogContent className="sm:max-w-md">
        <form onSubmit={form.handleSubmit(submit)} className="space-y-4" noValidate>
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription>{description}</DialogDescription>
          </DialogHeader>
          <div className="space-y-1.5">
            <Label htmlFor="nt-name">Name</Label>
            <Input id="nt-name" autoFocus aria-invalid={!!errors.name} {...form.register('name')} />
            {errors.name && <p className="text-destructive text-sm">{errors.name.message}</p>}
          </div>
          <fieldset className="min-w-0 space-y-2">
            <legend className="text-sm font-medium">Scopes</legend>
            <Controller
              control={form.control}
              name="scopes"
              render={({ field }) => (
                <div className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,12rem),1fr))] gap-x-4 gap-y-1">
                  {allowed.map((s) => (
                    <div key={s} className="flex min-h-8 min-w-0 items-center gap-2">
                      <Checkbox
                        id={`nt-scope-${s}`}
                        checked={field.value.includes(s)}
                        onCheckedChange={(on) =>
                          field.onChange(on === true ? [...field.value, s] : field.value.filter((x) => x !== s))
                        }
                      />
                      <Label htmlFor={`nt-scope-${s}`} className="min-h-8 min-w-0 flex-1 cursor-pointer font-mono text-xs">
                        {s}
                      </Label>
                    </div>
                  ))}
                </div>
              )}
            />
            {errors.scopes && <p className="text-destructive text-sm">{errors.scopes.message}</p>}
          </fieldset>
          <div className="space-y-1.5">
            <Label htmlFor="nt-expiry">Expires in (days)</Label>
            <Input
              id="nt-expiry"
              inputMode="numeric"
              placeholder="Never"
              aria-invalid={!!errors.expires_in_days}
              {...form.register('expires_in_days')}
            />
            {errors.expires_in_days && <p className="text-destructive text-sm">{errors.expires_in_days.message}</p>}
          </div>
          {formError != null && <AccountProblem error={formError} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" disabled={pending}>
              Create token
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
