import { zodResolver } from '@hookform/resolvers/zod'
import { useNavigate } from '@tanstack/react-router'
import { useState } from 'react'
import { Controller, useForm } from 'react-hook-form'
import { z } from 'zod'
import { ApiError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { applyFieldErrors } from '@/lib/forms'
import { MonitorPicker } from './monitor-picker'
import { useOpenIncident, type IncidentOpen } from './queries'
import type { IncidentSearch } from './search'
import { hasControl } from '@/lib/validation'


const messageSchema = z.string().max(1500, 'At most 1500 characters')

const schema = z.object({
  title: z
    .string()
    .trim()
    .min(1, 'A title is required')
    .max(200, 'At most 200 characters')
    .refine((t) => !hasControl(t), 'No control characters'),
  impact: z.enum(['minor', 'major', 'critical']),
  monitors: z.array(z.string()).min(1, 'Pick at least one monitor').max(20, 'At most 20 monitors'),
  message: messageSchema,
})
type Values = z.infer<typeof schema>

export function OpenIncidentDialog({ open, onOpenChange, listSearch }: { open: boolean; onOpenChange: (open: boolean) => void; listSearch?: IncidentSearch }) {
  const create = useOpenIncident()
  const navigate = useNavigate()
  const form = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { title: '', impact: 'major', monitors: [], message: '' },
  })
  const [formError, setFormError] = useState<unknown>(null)

  function close() {
    form.reset()
    setFormError(null)
    onOpenChange(false)
  }

  async function submit(v: Values) {
    setFormError(null)
    const body: IncidentOpen = { title: v.title, impact: v.impact, monitors: v.monitors }
    if (v.message.trim()) body.message = v.message.trim()
    try {
      const created = await create.mutateAsync(body)
      close()
      await navigate({ to: '/incidents/$id', params: { id: created.id }, search: listSearch })
    } catch (err) {
      if (err instanceof ApiError && err.fieldErrors.length > 0) {
        const unmatched = applyFieldErrors(form, err)
        if (unmatched.length > 0) setFormError(err)
      } else {
        setFormError(err)
      }
    }
  }

  const errors = form.formState.errors
  return (
    <Dialog open={open} onOpenChange={(o) => (o ? onOpenChange(true) : close())}>
      <DialogContent>
        <form onSubmit={form.handleSubmit(submit)} className="space-y-4" noValidate>
          <DialogHeader>
            <DialogTitle>Open incident</DialogTitle>
            <DialogDescription>Declare a manual incident affecting one or more monitors.</DialogDescription>
          </DialogHeader>
          <div className="space-y-1.5">
            <Label htmlFor="oi-title">Title</Label>
            <Input id="oi-title" autoFocus aria-invalid={!!errors.title} {...form.register('title')} />
            {errors.title && <p className="text-destructive text-sm">{errors.title.message}</p>}
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="oi-impact">Impact</Label>
            <NativeSelect id="oi-impact" {...form.register('impact')}>
              <option value="minor">minor</option>
              <option value="major">major</option>
              <option value="critical">critical</option>
            </NativeSelect>
          </div>
          <div className="space-y-1.5">
            <Label>Affected monitors</Label>
            <Controller
              control={form.control}
              name="monitors"
              render={({ field }) => <MonitorPicker idPrefix="oi-mon" value={field.value} onChange={field.onChange} />}
            />
            {errors.monitors && <p className="text-destructive text-sm">{errors.monitors.message}</p>}
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="oi-message">Message (optional)</Label>
            <Textarea id="oi-message" rows={3} aria-invalid={!!errors.message} {...form.register('message')} />
            {errors.message && <p className="text-destructive text-sm">{errors.message.message}</p>}
          </div>
          {formError != null && <ProblemNotice error={formError} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" disabled={create.isPending}>
              Open incident
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
